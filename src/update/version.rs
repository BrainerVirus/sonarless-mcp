//! Semantic versions, as far as comparing releases needs them.
use std::cmp::Ordering;

/// A parsed MAJOR.MINOR.PATCH[-PRERELEASE][+BUILD] (semver 2.0).
struct Version<'a> {
    core: [u64; 3],
    pre: Vec<&'a str>,
}

fn parse(s: &str) -> Option<Version<'_>> {
    let s = s.strip_prefix('v').unwrap_or(s);
    let s = s.split('+').next()?;
    let (core, pre) = match s.split_once('-') {
        Some((_, "")) => return None,
        Some((core, pre)) => (core, pre.split('.').collect()),
        None => (s, vec![]),
    };
    let number = |p: &str| {
        let plain = p.bytes().all(|b| b.is_ascii_digit()) && (p.len() == 1 || !p.starts_with('0'));
        plain.then(|| p.parse().ok()).flatten()
    };
    let core: Vec<u64> = core.split('.').map(number).collect::<Option<_>>()?;
    Some(Version {
        core: core.try_into().ok()?,
        pre,
    })
}

/// Whether `s` is a semantic version (with or without "v"). Development builds
/// ("dev", a git describe string) are not.
pub fn is_release(s: &str) -> bool {
    parse(s).is_some()
}

/// Whether version `a` is newer than `b`. False when either is not a semantic
/// version.
pub fn newer(a: &str, b: &str) -> bool {
    match (parse(a), parse(b)) {
        (Some(a), Some(b)) => compare(&a, &b).is_gt(),
        _ => false,
    }
}

fn compare(a: &Version, b: &Version) -> Ordering {
    a.core
        .cmp(&b.core)
        .then_with(|| match (a.pre.is_empty(), b.pre.is_empty()) {
            // A prerelease sorts before its release.
            (true, _) | (_, true) => a.pre.is_empty().cmp(&b.pre.is_empty()),
            _ => a
                .pre
                .iter()
                .zip(&b.pre)
                .map(|(a, b)| compare_pre(a, b))
                .find(|o| o.is_ne())
                .unwrap_or_else(|| a.pre.len().cmp(&b.pre.len())),
        })
}

fn compare_pre(a: &str, b: &str) -> Ordering {
    match (a.parse::<u64>(), b.parse::<u64>()) {
        (Ok(a), Ok(b)) => a.cmp(&b),
        // Numeric identifiers sort before alphanumeric ones.
        (Ok(_), Err(_)) => Ordering::Less,
        (Err(_), Ok(_)) => Ordering::Greater,
        _ => a.cmp(b),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newer_follows_semver() {
        for (a, b, want) in [
            ("v0.2.0", "0.1.9", true),
            ("v1.10.0", "1.9.0", true),
            ("v0.1.0", "0.1.0", false),
            ("v0.1.0", "0.2.0", false),
            ("1.2.0", "1.2.0-rc.1", true),
            ("1.2.0-rc.1", "1.2.0", false),
            ("1.2.0-rc.10", "1.2.0-rc.9", true),
            ("1.2.0-rc.1.1", "1.2.0-rc.1", true),
            ("1.2.0-rc", "1.2.0-7", true),
            ("v1.0.0", "dev", false),
            ("1.2", "1.1.0", false),
            ("1.02.0", "1.1.0", false),
        ] {
            assert_eq!(newer(a, b), want, "newer({a}, {b})");
        }
    }

    #[test]
    fn development_builds_are_no_release() {
        for (s, want) in [
            ("1.2.3", true),
            ("v1.2.3+build", true),
            ("dev", false),
            ("1.2.3-", false),
            ("", false),
        ] {
            assert_eq!(is_release(s), want, "{s}");
        }
    }
}
