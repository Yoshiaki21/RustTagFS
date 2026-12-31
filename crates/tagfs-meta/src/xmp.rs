use xmp_toolkit::xmp_ns::{DC, EXIF, TIFF};
use xmp_toolkit::{IterOptions, ToStringOptions, XmpMeta, XmpValue};

use crate::TagUpdate;

/// 本ソフトの名前空間
pub const NAMESPACE: &str = "https://github.com/Yoshiaki21/RustTagFS/ns/1.0/";

pub(crate) struct Fields {
    pub subjects: Vec<String>,
    pub names: Vec<String>,
    pub managed: bool,
    pub image_date: Option<i64>,
}

/// XMP から必要な項目を読む。解析できなければ `Err`。
pub(crate) fn parse(packet: &[u8]) -> Result<Fields, ()> {
    let meta = read(packet)?;
    Ok(Fields {
        subjects: meta.property_array(DC, "subject").map(|v| v.value).collect(),
        names: meta.property_array(NAMESPACE, "Names").map(|v| v.value).collect(),
        managed: is_managed(&meta),
        image_date: meta.property_date(NAMESPACE, "ImageDate").and_then(|v| nanos(&v.value)),
    })
}

fn is_managed(meta: &XmpMeta) -> bool {
    meta.property(NAMESPACE, "Managed").is_some_and(|v| v.value == "1")
}

fn read(packet: &[u8]) -> Result<XmpMeta, ()> {
    let text = std::str::from_utf8(packet).map_err(|_| ())?;
    // xmp_toolkit は途中で切れた XML を空の XMP として受け入れるので、先に終わりを確かめる
    if !text.contains("</rdf:RDF>") {
        return Err(());
    }
    text.trim_end_matches('\0').parse().map_err(|_| ())
}

/// タグと印だけを書き換えた XMP を作る。ほかの項目が少しでも変わるなら `Err`。
pub(crate) fn update(current: Option<&[u8]>, to: &TagUpdate) -> Result<Vec<u8>, ()> {
    // 登録していない名前空間の項目は、読むことも消すこともできない
    XmpMeta::register_namespace(NAMESPACE, "rusttagfs").map_err(|_| ())?;
    let backup = to.backup.filter(|b| current != Some(*b));
    let current = current.map(read).transpose()?;
    // 印が消えていれば、編集で XMP が消されたとみなして控えから引き継ぐ
    let backup = match &current {
        Some(c) if is_managed(c) && !to.always_restore => None,
        _ => backup.and_then(|b| read(b).ok()),
    };
    let mut meta = match (current, backup) {
        (Some(c), Some(b)) => merge(b, &c)?,
        (None, Some(b)) => without_size(b)?,
        (Some(c), None) => c,
        (None, None) => XmpMeta::new().map_err(|_| ())?,
    };
    let before = others(&meta)?;
    let result = (|| {
        meta.delete_property(DC, "subject")?;
        let name = XmpValue::from("subject").set_is_array(true);
        for s in to.subjects {
            meta.append_array_item(DC, &name, &s.as_str().into())?;
        }
        meta.delete_property(NAMESPACE, "Names")?;
        let name = XmpValue::from("Names").set_is_array(true);
        for s in to.names {
            meta.append_array_item(NAMESPACE, &name, &s.as_str().into())?;
        }
        meta.set_property(NAMESPACE, "Managed", &"1".into())?;
        meta.set_property(NAMESPACE, "ImageDate", &date_text(to.image_date).as_str().into())?;
        meta.to_string_with_options(ToStringOptions::default().set_padding(0))
    })();
    let text = result.map_err(|_| ())?;
    // 書き出したものを読み直して、ほかの項目が変わっていないことを確かめる
    if others(&read(text.as_bytes())?)? != before {
        return Err(());
    }
    Ok(text.into_bytes())
}

/// タグと印を除いた項目の量。空白や書き方の違いには左右されない。
pub(crate) fn amount(packet: &[u8]) -> u64 {
    let all = read(packet).and_then(|m| others(&m));
    // 読めないものも、情報がないとはみなさない
    all.map_or(packet.trim_ascii().len() as u64, |all| {
        all.iter().map(|(_, n, v)| (n.len() + v.value.len()) as u64).sum()
    })
}

/// タグと印を除いた全項目。比較用。
fn others(meta: &XmpMeta) -> Result<Vec<(String, String, XmpValue<String>)>, ()> {
    let mut meta = meta.clone();
    let mut remove = |ns, name| meta.delete_property(ns, name).map_err(|_| ());
    remove(DC, "subject")?;
    remove(NAMESPACE, "Names")?;
    remove(NAMESPACE, "Managed")?;
    remove(NAMESPACE, "ImageDate")?;
    let mut all: Vec<_> = meta
        .iter(IterOptions::default())
        .map(|p| (p.schema_ns, p.name, p.value))
        .collect();
    // 項目の並び順に意味はない。配列の中の順番は、名前に番号が入るので区別される
    all.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
    Ok(all)
}

/// 画像の寸法や見え方を表す項目を除く。編集で変わった後の画像には当てはまらないため。
fn without_size(mut meta: XmpMeta) -> Result<XmpMeta, ()> {
    let names = [
        (
            TIFF,
            &[
                "ImageWidth",
                "ImageLength",
                "Orientation",
                "XResolution",
                "YResolution",
                "ResolutionUnit",
            ][..],
        ),
        (EXIF, &["PixelXDimension", "PixelYDimension"]),
    ];
    for (ns, names) in names {
        for name in names {
            meta.delete_property(ns, name).map_err(|_| ())?;
        }
    }
    Ok(meta)
}

/// 控えに、今の XMP の項目を重ねる。同じ項目があれば今の方を優先する。
fn merge(backup: XmpMeta, current: &XmpMeta) -> Result<XmpMeta, ()> {
    let mut out = without_size(backup)?;
    let nodes: Vec<_> = current
        .iter(IterOptions::default())
        .filter(|p| !p.name.is_empty())
        .collect();
    let top = |name: &str| !name.contains(['/', '[']);
    for p in nodes.iter().filter(|p| top(&p.name)) {
        out.delete_property(&p.schema_ns, &p.name).map_err(|_| ())?;
    }
    for p in &nodes {
        out.set_property(&p.schema_ns, &p.name, &p.value).map_err(|_| ())?;
    }
    // 今の XMP の項目がすべて同じ内容で入ったことを確かめる
    let merged = others(&out)?;
    let all = others(current)?
        .iter()
        .filter(|p| !p.1.is_empty())
        .all(|p| merged.contains(p));
    if all { Ok(out) } else { Err(()) }
}

/// 1970年からのナノ秒にする。日付か時刻が欠けていれば `None`。
fn nanos(d: &xmp_toolkit::XmpDateTime) -> Option<i64> {
    let (date, time) = (d.date.as_ref()?, d.time.as_ref()?);
    let days = days_from_civil(i64::from(date.year), i64::from(date.month), i64::from(date.day));
    let zone = time
        .time_zone
        .as_ref()
        .map_or(0, |z| i64::from(z.hour) * 3600 + i64::from(z.minute) * 60);
    let secs = days * 86400 + i64::from(time.hour) * 3600 + i64::from(time.minute) * 60 + i64::from(time.second) - zone;
    secs.checked_mul(1_000_000_000)?.checked_add(i64::from(time.nanosecond))
}

/// 1970-01-01 からの日数（グレゴリオ暦）。
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

/// `2026-01-02T03:04:05.123456789Z` の形にする。
pub(crate) fn date_text(nanos: i64) -> String {
    let secs = nanos.div_euclid(1_000_000_000);
    let (days, rest) = (secs.div_euclid(86400), secs.rem_euclid(86400));
    // days_from_civil の逆
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    let (h, min, s) = (rest / 3600, rest / 60 % 60, rest % 60);
    format!(
        "{y:04}-{m:02}-{d:02}T{h:02}:{min:02}:{s:02}.{:09}Z",
        nanos.rem_euclid(1_000_000_000)
    )
}
