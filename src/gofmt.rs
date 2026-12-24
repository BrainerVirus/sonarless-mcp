//! Reads and writes values the way Go does: files, labels and messages of the Go
//! versions of sonarless-mcp use these forms, and both have to understand them.
use jiff::{
    Timestamp,
    tz::{Offset, TimeZone},
};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// How Go writes a time that was never set.
const ZERO_TIME: &str = "0001-01-01T00:00:00Z";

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

/// `t` in local time as RFC 3339, with a fraction only when there is one
/// (time.RFC3339Nano, how Go writes times in JSON).
pub fn rfc3339_nano(t: SystemTime) -> String {
    let Ok(t) = Timestamp::try_from(t) else {
        return ZERO_TIME.into();
    };
    let zone = TimeZone::system();
    match zone.to_offset(t) {
        Offset::UTC => t.to_string(), // "Z", like Go, not "+00:00"
        offset => t.display_with_offset(offset).to_string(),
    }
}

/// `t` in local time as RFC 3339, to the second.
pub fn rfc3339(t: SystemTime) -> String {
    rfc3339_nano(
        t.duration_since(UNIX_EPOCH)
            .map_or(t, |d| UNIX_EPOCH + Duration::from_secs(d.as_secs())),
    )
}

/// Parses an RFC 3339 time with any offset. Go's zero time is none.
pub fn parse_rfc3339(s: &str) -> Option<SystemTime> {
    s.parse::<Timestamp>()
        .ok()
        .filter(|t| t.as_second() > 0)
        .and_then(|t| SystemTime::try_from(t).ok())
}

/// Serde for a time as Go's encoding/json writes it; the zero time is `None`.
pub mod json_time {
    use super::*;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(t: &Option<SystemTime>, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&t.map_or_else(|| ZERO_TIME.into(), rfc3339_nano))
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
        assert_eq!(t, parse_rfc3339("2026-12-24T03:10:28.123456789Z").unwrap());
        assert_eq!(parse_rfc3339(&rfc3339_nano(t)), Some(t));
        assert!(!rfc3339(t).contains('.') && !rfc3339(t).ends_with("+00:00"));
        assert_eq!(parse_rfc3339("0001-01-01T00:00:00Z"), None);
    }
}
