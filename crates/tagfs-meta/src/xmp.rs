use xmp_toolkit::XmpMeta;
use xmp_toolkit::xmp_ns::DC;

/// 本ソフトの名前空間
pub const NAMESPACE: &str = "https://github.com/Yoshiaki21/RustTagFS/ns/1.0/";

pub(crate) struct Fields {
    pub subjects: Vec<String>,
    pub managed: bool,
    pub image_date: Option<i64>,
}

/// XMP から必要な項目を読む。解析できなければ `Err`。
pub(crate) fn parse(packet: &[u8]) -> Result<Fields, ()> {
    let text = std::str::from_utf8(packet).map_err(|_| ())?;
    // xmp_toolkit は途中で切れた XML を空の XMP として受け入れるので、先に終わりを確かめる
    if !text.contains("</rdf:RDF>") {
        return Err(());
    }
    let meta: XmpMeta = text.trim_end_matches('\0').parse().map_err(|_| ())?;
    Ok(Fields {
        subjects: meta.property_array(DC, "subject").map(|v| v.value).collect(),
        managed: meta.property(NAMESPACE, "Managed").is_some_and(|v| v.value == "1"),
        image_date: meta.property_date(NAMESPACE, "ImageDate").and_then(|v| nanos(&v.value)),
    })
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
