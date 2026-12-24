//! The order of sonarless-mcp versions (semver 2.0).

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Version {
    core: [i64; 3],
    /// A prerelease sorts before its release.
    release: bool,
    pre: Vec<Identifier>,
}

/// Numeric identifiers sort before alphanumeric ones.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Identifier {
    Number(i64),
    Text(String),
}

fn parse(s: &str) -> Option<Version> {
    let s = s.strip_prefix('v').unwrap_or(s);
    let s = s.split_once('+').map_or(s, |(version, _build)| version);
    let (core, pre) = match s.split_once('-') {
        Some((_, "")) => return None,
        Some((core, pre)) => (core, Some(pre)),
        None => (s, None),
    };
    let number = |p: &str| {
        let plain = p.bytes().all(|b| b.is_ascii_digit()) && (p.len() == 1 || !p.starts_with('0'));
        p.parse().ok().filter(|_| plain)
    };
    let core: Vec<i64> = core.split('.').map(number).collect::<Option<_>>()?;
    let identifier = |p: &str| {
        p.parse()
            .map_or_else(|_| Identifier::Text(p.into()), Identifier::Number)
    };
    Some(Version {
        core: core.try_into().ok()?,
        release: pre.is_none(),
        pre: pre.map(|p| p.split('.').map(identifier).collect()).unwrap_or_default(),
    })
}

/// Whether `s` is a semantic version (with or without "v"). Development builds
/// ("dev", "test", a git describe string) are not.
pub fn is_release(s: &str) -> bool {
    parse(s).is_some()
}

/// Whether version `a` is newer than `b`; false when either is not a semantic version.
pub fn newer(a: &str, b: &str) -> bool {
    matches!((parse(a), parse(b)), (Some(a), Some(b)) if a > b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_order_as_semver_says() {
        let ordered = [
            "0.9.10",
            "1.0.0-alpha",
            "1.0.0-alpha.1",
            "1.0.0-alpha.beta",
            "1.0.0-beta.2",
            "1.0.0-beta.11",
            "1.0.0-rc.1",
            "1.0.0",
            "v1.0.1+build",
        ];
        for (i, a) in ordered.iter().enumerate() {
            for (j, b) in ordered.iter().enumerate() {
                assert_eq!(newer(a, b), i > j, "{a} {b}");
            }
        }
    }

    #[test]
    fn development_builds_are_not_releases() {
        for s in ["dev", "", "1.2", "1.2.3.4", "01.2.3", "1.2.3-", "1.-2.3"] {
            assert!(!is_release(s) && !newer("9.0.0", s), "{s}");
        }
    }
}
