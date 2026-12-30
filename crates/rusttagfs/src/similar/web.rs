//! 確認画面。127.0.0.1 だけで待ち受け、起動ごとのトークンがない要求は拒否する。

use std::collections::VecDeque;
use std::io::{Cursor, stderr, stdout};
use std::net::{Ipv4Addr, SocketAddr};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, body::Body};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
use signal_hook::iterator::Signals;
use tagfs_core::{ImageId, Library};
use tagfs_meta::metadata_amount;
use tagfs_similar::image::codecs::jpeg::JpegEncoder;
use tagfs_similar::image::codecs::png::{CompressionType, FilterType, PngEncoder};
use tagfs_similar::image::{self, DynamicImage, Rgba, RgbaImage};
use tagfs_similar::{Limits, Picture, compare, decode};
use tokio::sync::{Notify, Semaphore};
use tracing::{info, warn};

use super::{Pair, locked};
use crate::mount::say;

/// 1ページに出す組の数。「まとめて実行」は、このページに見えている組だけに効く
const PAGE: usize = 20;
/// 一覧に出す画像の大きさ
const THUMB: u32 = 900;
/// 展開したまま持っておく画像の数
const CACHE: usize = 12;

struct App {
    library: Arc<Library>,
    pairs: Mutex<Vec<Pair>>,
    limits: Limits,
    token: String,
    host: String,
    cache: Mutex<VecDeque<(ImageId, i64, Arc<Picture>)>>,
    /// 同時に展開する数。画面が一度に多くの画像を求めても、メモリを使い切らないようにする
    decoding: Semaphore,
    quit: Notify,
}

type Shared = State<Arc<App>>;
type Reply = Result<Response, (StatusCode, String)>;

pub fn serve(library: Arc<Library>, pairs: Vec<Pair>, limits: Limits, browser: bool) -> Result<(), String> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_io()
        .build()
        .map_err(|e| format!("確認画面を始められません: {e}"))?;
    runtime.block_on(async {
        let listener = tokio::net::TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .await
            .map_err(|e| format!("確認画面を始められません: {e}"))?;
        let address = listener.local_addr().map_err(|e| e.to_string())?;
        let token = format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple());
        let url = format!("http://{address}/{token}/");
        let app = Arc::new(App {
            library,
            pairs: Mutex::new(pairs),
            limits,
            token,
            host: address.to_string(),
            cache: Mutex::default(),
            decoding: Semaphore::new(8),
            quit: Notify::new(),
        });
        let mut signals = Signals::new([SIGINT, SIGTERM, SIGHUP]).map_err(|e| format!("合図を受け取れません: {e}"))?;
        let stopping = app.clone();
        std::thread::spawn(move || {
            if signals.forever().next().is_some() {
                stopping.quit.notify_one();
            }
        });
        let routes = Router::new()
            .route("/{token}/", get(page))
            .route("/{token}/app.js", get(script))
            .route("/{token}/style.css", get(style))
            .route("/{token}/pairs", get(list))
            .route("/{token}/image/{id}", get(picture))
            .route("/{token}/diff/{a}/{b}", get(difference))
            .route("/{token}/decide", post(decide))
            .route("/{token}/quit", post(quit))
            .layer(middleware::from_fn_with_state(app.clone(), guard))
            .with_state(app.clone());
        say(stdout(), &format!("確認画面: {url}"));
        say(stdout(), "終わるには、画面の「終了」か Ctrl+C を押してください");
        if browser {
            open_browser(&url);
        }
        let stop = async move { app.quit.notified().await };
        axum::serve(listener, routes)
            .with_graceful_shutdown(stop)
            .await
            .map_err(|e| format!("確認画面が異常終了しました: {e}"))
    })
}

fn open_browser(url: &str) {
    let started = Command::new("xdg-open")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    match started {
        // 終わりを待たないと、終了したプロセスが残り続ける
        Ok(mut child) => _ = std::thread::spawn(move || child.wait()),
        Err(e) => say(stderr(), &format!("ブラウザを開けません。上のURLを開いてください: {e}")),
    }
}

/// トークンと宛先を確かめる。宛先も見るのは、別のサイトがこの番地に別名を付けて呼ぶのを防ぐため。
async fn guard(State(app): Shared, request: Request, next: Next) -> Response {
    let given = request.uri().path().split('/').nth(1).unwrap_or_default();
    // 一致した長さが時間から分からないように、ハッシュで比べる（blake3 の比較は時間が一定）
    let right = blake3::hash(given.as_bytes()) == blake3::hash(app.token.as_bytes());
    let host = request
        .headers()
        .get(header::HOST)
        .is_some_and(|h| h.as_bytes() == app.host.as_bytes());
    if !right || !host {
        return StatusCode::FORBIDDEN.into_response();
    }
    let mut response = next.run(request).await;
    for (name, value) in [
        (header::CACHE_CONTROL, "no-store"),
        (header::REFERRER_POLICY, "no-referrer"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (
            header::CONTENT_SECURITY_POLICY,
            "default-src 'none'; img-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; \
             connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'",
        ),
    ] {
        response.headers_mut().insert(name, HeaderValue::from_static(value));
    }
    response
}

fn text(kind: &'static str, body: &'static str) -> Response {
    ([(header::CONTENT_TYPE, kind)], body).into_response()
}

async fn page() -> Response {
    text("text/html; charset=utf-8", include_str!("page.html"))
}

async fn script() -> Response {
    text("text/javascript; charset=utf-8", include_str!("app.js"))
}

async fn style() -> Response {
    text("text/css; charset=utf-8", include_str!("style.css"))
}

async fn quit(State(app): Shared) -> StatusCode {
    app.quit.notify_one();
    StatusCode::NO_CONTENT
}

/// ファイルやDBを触る処理を、応答用のスレッドを止めないように別のスレッドで行う。
async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, (StatusCode, String)> + Send + 'static,
) -> Result<T, (StatusCode, String)> {
    tokio::task::spawn_blocking(f).await.unwrap_or_else(|e| {
        Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("処理が異常終了しました: {e}"),
        ))
    })
}

#[derive(Deserialize)]
struct ListQuery {
    same: bool,
    page: usize,
}

#[derive(Serialize)]
struct List {
    same: usize,
    check: usize,
    page: usize,
    pages: usize,
    pairs: Vec<Item>,
}

#[derive(Serialize)]
struct Item {
    a: Side,
    b: Side,
    distance: u32,
    max: f32,
    shift: f32,
    /// 残す候補
    keep: ImageId,
}

#[derive(Serialize)]
struct Side {
    id: ImageId,
    name: String,
    path: String,
    format: String,
    lossless: bool,
    width: u32,
    height: u32,
    size: u64,
    date: String,
    tags: Vec<String>,
    /// タグ以外の情報の量（バイト）
    metadata: u64,
}

async fn list(State(app): Shared, Query(q): Query<ListQuery>) -> Reply {
    blocking(move || {
        let known = app.library.similar_known().map_err(internal)?;
        let (shown, same, check) = {
            let mut pairs = locked(&app.pairs);
            // 片方が整理された組や、外部で変更された画像の組は、もう出さない
            pairs.retain(|p| known.pairs.contains_key(&(p.a, p.b)));
            let same = pairs.iter().filter(|p| p.same).count();
            let shown: Vec<Pair> = pairs.iter().filter(|p| p.same == q.same).copied().collect();
            (shown, same, pairs.len() - same)
        };
        let pages = shown.len().div_ceil(PAGE).max(1);
        let page = q.page.min(pages - 1);
        let visible: Vec<Pair> = shown.into_iter().skip(page * PAGE).take(PAGE).collect();
        let pairs = visible
            .par_iter()
            .filter_map(|p| {
                let side = |id| side(&app.library, id, known.looks.get(&id).copied().flatten()?);
                let (a, b) = (side(p.a)?, side(p.b)?);
                let keep = if better(&b, &a) { p.b } else { p.a };
                Some(Item {
                    a,
                    b,
                    distance: p.distance,
                    max: p.compared.max,
                    shift: p.compared.shift,
                    keep,
                })
            })
            .collect();
        Ok(Json(List {
            same,
            check,
            page,
            pages,
            pairs,
        })
        .into_response())
    })
    .await
}

/// 残す候補として `x` の方がよいか。解像度、可逆圧縮、メタデータの量の順に比べる。
fn better(x: &Side, y: &Side) -> bool {
    let key = |s: &Side| (u64::from(s.width) * u64::from(s.height), s.lossless, s.metadata);
    key(x) > key(y)
}

fn side(library: &Library, id: ImageId, looks: tagfs_core::Looks) -> Option<Side> {
    let (image, tags) = {
        let index = library.index();
        let image = index.image(id)?.clone();
        let tags = image.tags.iter().filter_map(|t| index.tag_name(*t));
        let tags = tags.map(|t| t.to_string()).collect();
        (image, tags)
    };
    let info = library.with_db(|db| db.info(id)).ok().flatten()?;
    let date = jiff::Timestamp::from_nanosecond(image.shown_time().into()).ok()?;
    let date = date
        .to_zoned(jiff::tz::TimeZone::system())
        .strftime("%Y-%m-%d %H:%M")
        .to_string();
    Some(Side {
        id,
        name: image.name.to_string(),
        path: image.path.display().to_string(),
        format: info.format.as_str().to_uppercase(),
        lossless: looks.lossless,
        width: looks.width,
        height: looks.height,
        size: image.size,
        date,
        tags,
        metadata: metadata_amount(&library.root().join(&image.path)).unwrap_or(0),
    })
}

fn internal(e: impl ToString) -> (StatusCode, String) {
    (StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}

fn missing() -> (StatusCode, String) {
    (StatusCode::NOT_FOUND, "画像が見つかりません".into())
}

impl App {
    /// 展開した画像。直前に使ったものは覚えておく。
    fn picture(&self, id: ImageId) -> Result<Arc<Picture>, (StatusCode, String)> {
        let image = self.library.index().image(id).cloned().ok_or_else(missing)?;
        {
            let mut cache = locked(&self.cache);
            if let Some(at) = cache.iter().position(|(i, m, _)| (*i, *m) == (id, image.mtime))
                && let Some(hit) = cache.remove(at)
            {
                let picture = hit.2.clone();
                cache.push_back(hit);
                return Ok(picture);
            }
        }
        let picture = Arc::new(decode(&self.library.root().join(&image.path)).map_err(internal)?);
        let mut cache = locked(&self.cache);
        cache.push_back((id, image.mtime, picture.clone()));
        if cache.len() > CACHE {
            cache.pop_front();
        }
        Ok(picture)
    }

    async fn draw<T: Send + 'static>(
        self: &Arc<Self>,
        f: impl FnOnce(&Self) -> Result<T, (StatusCode, String)> + Send + 'static,
    ) -> Result<T, (StatusCode, String)> {
        let _permit = self.decoding.acquire().await.map_err(internal)?;
        let app = self.clone();
        blocking(move || f(&app)).await
    }
}

#[derive(Deserialize)]
struct PictureQuery {
    #[serde(default)]
    full: bool,
}

/// JXL を表示できないブラウザでも見えるように、展開してから送る。
async fn picture(State(app): Shared, Path((_, id)): Path<(String, ImageId)>, Query(q): Query<PictureQuery>) -> Reply {
    app.draw(move |app| {
        let picture = app.picture(id)?;
        let (width, height) = picture.size();
        let mut image = Picture::clone(&picture).into_image();
        if !q.full && width.max(height) > THUMB {
            image = image.thumbnail(THUMB, THUMB);
        }
        // 拡大して見比べるときに、劣化を足さない
        if q.full || image.color().has_alpha() {
            return png(&image);
        }
        let mut out = Vec::new();
        JpegEncoder::new_with_quality(&mut out, 90)
            .encode_image(&image)
            .map_err(internal)?;
        Ok(sent("image/jpeg", out))
    })
    .await
}

fn png(image: &DynamicImage) -> Reply {
    let mut out = Cursor::new(Vec::new());
    let encoder = PngEncoder::new_with_quality(&mut out, CompressionType::Fast, FilterType::Adaptive);
    image.write_with_encoder(encoder).map_err(internal)?;
    Ok(sent("image/png", out.into_inner()))
}

fn sent(kind: &'static str, data: Vec<u8>) -> Response {
    ([(header::CONTENT_TYPE, kind)], Body::from(data)).into_response()
}

/// 差がある場所だけを赤く塗った、画像に重ねる絵。
async fn difference(State(app): Shared, Path((_, a, b)): Path<(String, ImageId, ImageId)>) -> Reply {
    app.draw(move |app| {
        let (a, b) = (app.picture(a)?, app.picture(b)?);
        let d = compare(&a, &b);
        let (x, y) = (a.size(), b.size());
        let small = if u64::from(x.0) * u64::from(x.1) < u64::from(y.0) * u64::from(y.1) {
            x
        } else {
            y
        };
        // 最後の区画は16画素より大きいことがある。4画素を1点にして、位置のずれを目立たなくする
        const STEP: u32 = 4;
        let (columns, rows) = (d.columns, d.blocks.len() as u32 / d.columns);
        let limits = app.limits;
        let map = RgbaImage::from_fn(small.0.div_ceil(STEP), small.1.div_ceil(STEP), |x, y| {
            let block = |v: u32, count: u32| (v * STEP / 16).min(count - 1);
            let (max, shift) = d.blocks[(block(y, rows) * columns + block(x, columns)) as usize];
            let over = (max / limits.max).max(shift / limits.shift);
            let alpha = if over > 1.0 {
                90.0 + (over * 20.0).min(110.0)
            } else {
                0.0
            };
            Rgba([255, 0, 40, alpha as u8])
        });
        png(&image::DynamicImage::from(map))
    })
    .await
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Action {
    /// 選んだ1枚を残す
    One,
    /// 両方残す
    Both,
    /// タグを引き継いで、両方残す
    Share,
}

#[derive(Deserialize)]
struct Decision {
    a: ImageId,
    b: ImageId,
    action: Action,
    #[serde(default)]
    keep: Option<ImageId>,
}

#[derive(Serialize)]
struct Outcome {
    a: ImageId,
    b: ImageId,
    error: Option<String>,
}

/// 決めたことを、順に1組ずつ行う。
async fn decide(State(app): Shared, Json(all): Json<Vec<Decision>>) -> Reply {
    blocking(move || {
        let mut gone: Vec<ImageId> = Vec::new();
        let mut out = Vec::new();
        for d in all {
            // 3枚以上が同じとき、前の組で片方が既に整理されていることがある
            if gone.contains(&d.a) || gone.contains(&d.b) {
                continue;
            }
            let result = app.decide(&d, &mut gone);
            if let Err(e) = &result {
                warn!("組 {}・{} を整理できません: {e}", d.a, d.b);
            }
            out.push(Outcome {
                a: d.a,
                b: d.b,
                error: result.err(),
            });
        }
        Ok(Json(out).into_response())
    })
    .await
}

impl App {
    fn decide(&self, d: &Decision, gone: &mut Vec<ImageId>) -> Result<(), String> {
        let (a, b) = tagfs_core::pair(d.a, d.b);
        // 画面に出していない組は受け付けない
        if !locked(&self.pairs).iter().any(|p| (p.a, p.b) == (a, b)) {
            return Err("この組は、もうありません".into());
        }
        match (d.action, d.keep) {
            (Action::One, Some(keep)) if keep == a || keep == b => {
                let remove = if keep == a { b } else { a };
                let to = self.library.keep_one(keep, remove).map_err(|e| e.to_string())?;
                info!(
                    "似た画像を整理しました: 画像 {keep} を残し、{} へ移しました",
                    to.display()
                );
                gone.push(remove);
            }
            (Action::One, _) => return Err("残す画像が選ばれていません".into()),
            (Action::Both | Action::Share, _) => {
                let share = matches!(d.action, Action::Share);
                self.library.keep_both(a, b, share).map_err(|e| e.to_string())?;
            }
        }
        locked(&self.pairs).retain(|p| (p.a, p.b) != (a, b) && !gone.contains(&p.a) && !gone.contains(&p.b));
        Ok(())
    }
}
