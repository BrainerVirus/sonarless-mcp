//! Reads and writes values the way Go does: files, labels and messages of the Go
//! versions of sonarless-mcp use these forms, and both have to understand them.
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Parses "30m", "1h30m", "1.5s" (time.ParseDuration, without a sign).
pub fn parse_duration(s: &str) -> Option<Duration> {
    if s == "0" {
        return Some(Duration::ZERO);
    }
    let mut rest = s.strip_prefix('+').unwrap_or(s);
    let mut nanos = 0f64;
    if rest.is_empty() {
        return None;
    }
    while !rest.is_empty() {
        let digits = rest.find(|c: char| !c.is_ascii_digit() && c != '.')?;
        let n: f64 = rest[..digits].parse().ok()?;
        rest = &rest[digits..];
        let unit = rest
            .find(|c: char| c.is_ascii_digit() || c == '.')
            .unwrap_or(rest.len());
        nanos += n * match &rest[..unit] {
            "ns" => 1.0,
            "us" | "µs" | "μs" => 1e3,
            "ms" => 1e6,
            "s" => 1e9,
            "m" => 60e9,
            "h" => 3600e9,
            _ => return None,
        };
        rest = &rest[unit..];
    }
    (nanos < i64::MAX as f64).then(|| Duration::from_nanos(nanos as u64))
}

/// "30m0s", "1h0m0s", "1.5s", "10ms" (time.Duration.String).
pub fn duration(d: Duration) -> String {
    let fraction = |whole: u64, part: u32, digits: usize| {
        let text = format!("{whole}.{part:0digits$}");
        text.trim_end_matches('0').trim_end_matches('.').to_owned()
    };
    let (secs, nanos) = (d.as_secs(), d.subsec_nanos());
    match (secs, nanos) {
        (0, 0) => return "0s".into(),
        (0, 1..1_000) => return format!("{nanos}ns"),
        (0, 1_000..1_000_000) => return fraction((nanos / 1000).into(), nanos % 1000, 3) + "µs",
        (0, _) => return fraction((nanos / 1_000_000).into(), nanos % 1_000_000, 6) + "ms",
        _ => {}
    }
    let tail = fraction(secs % 60, nanos, 9) + "s";
    match (secs / 3600, secs / 60 % 60) {
        (0, 0) => tail,
        (0, m) => format!("{m}m{tail}"),
        (h, m) => format!("{h}h{m}m{tail}"),
    }
}

/// Days since 1970-01-01 as (year, month, day).
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (
        yoe + era * 400 + i64::from(month <= 2),
        month as u32,
        (doy - (153 * mp + 2) / 5 + 1) as u32,
    )
}

fn days(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

/// `t` in UTC as RFC 3339, with nanoseconds only when there are any
/// (time.RFC3339Nano, how Go writes times in JSON).
pub fn rfc3339_nano(t: SystemTime) -> String {
    let d = t.duration_since(UNIX_EPOCH).unwrap_or_default();
    let whole = rfc3339(t);
    match d.subsec_nanos() {
        0 => whole,
        n => format!(
            "{}.{}Z",
            whole.trim_end_matches('Z'),
            format!("{n:09}").trim_end_matches('0')
        ),
    }
}

/// `t` in UTC as RFC 3339, to the second.
pub fn rfc3339(t: SystemTime) -> String {
    let secs = t.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() as i64;
    let (y, m, d) = civil(secs.div_euclid(86_400));
    let s = secs.rem_euclid(86_400);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", s / 3600, s / 60 % 60, s % 60)
}

/// Parses an RFC 3339 time with any offset. Go's zero time is none.
pub fn parse_rfc3339(s: &str) -> Option<SystemTime> {
    let num = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (year, rest) = (num(0..4)?, s.get(19..)?);
    let (fraction, zone) = match rest.strip_prefix('.') {
        Some(f) => f.split_at(f.find(|c: char| !c.is_ascii_digit())?),
        None => ("", rest),
    };
    let nanos: u32 = format!("{fraction:0<9}").get(..9)?.parse().ok()?;
    let offset = match zone.as_bytes() {
        b"Z" | b"z" => 0,
        [sign @ (b'+' | b'-'), _, _, b':', _, _] => {
            let secs = zone.get(1..3)?.parse::<i64>().ok()? * 3600 + zone.get(4..6)?.parse::<i64>().ok()? * 60;
            if *sign == b'-' { -secs } else { secs }
        }
        _ => return None,
    };
    let secs = days(year, num(5..7)?, num(8..10)?) * 86_400 + num(11..13)? * 3600 + num(14..16)? * 60 + num(17..19)?;
    let secs = u64::try_from(secs - offset).ok()?;
    Some(UNIX_EPOCH + Duration::new(secs, nanos))
}

/// Serde for a time as Go's encoding/json writes it; the zero time is `None`.
pub mod json_time {
    use super::*;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(t: &Option<SystemTime>, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&t.map_or_else(|| "0001-01-01T00:00:00Z".into(), rfc3339_nano))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<SystemTime>, D::Error> {
        Ok(Option::<String>::deserialize(d)?.as_deref().and_then(parse_rfc3339))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_read_and_print_like_go() {
        for (text, secs, printed) in [
            ("30m", 1800.0, "30m0s"),
            ("1h30m", 5400.0, "1h30m0s"),
            ("24h", 86400.0, "24h0m0s"),
            ("1.5s", 1.5, "1.5s"),
            ("10ms", 0.01, "10ms"),
            ("0", 0.0, "0s"),
        ] {
            let d = parse_duration(text).unwrap();
            assert_eq!((d.as_secs_f64(), duration(d).as_str()), (secs, printed), "{text}");
        }
        for bad in ["", "m", "5", "5x", "-5m"] {
            assert_eq!(parse_duration(bad), None, "{bad}");
        }
    }

    #[test]
    fn times_survive_a_round_trip_in_gos_form() {
        let t = parse_rfc3339("2026-12-24T00:10:28.123456789-03:00").unwrap();
        assert_eq!(rfc3339_nano(t), "2026-12-24T03:10:28.123456789Z");
        assert_eq!(rfc3339(t), "2026-12-24T03:10:28Z");
        assert_eq!(
            rfc3339(parse_rfc3339("2024-02-29T23:59:59Z").unwrap()),
            "2024-02-29T23:59:59Z"
        );
        assert_eq!(parse_rfc3339("0001-01-01T00:00:00Z"), None);
    }
}
