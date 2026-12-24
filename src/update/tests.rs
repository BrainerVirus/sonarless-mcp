//! Upgrades from a fake GitHub.
use super::archive::{BUNDLE, CHECKSUMS, archive_name};
use super::fake::*;
use super::*;
use std::sync::Arc;

const ARCHIVE: &str = "sonarless-mcp_linux_amd64.tar.gz";

fn r(version: &'static str) -> FakeRelease {
    FakeRelease::new(version)
}

fn unsigned(version: &'static str) -> FakeRelease {
    FakeRelease {
        unsigned: true,
        ..r(version)
    }
}

/// Releases before signing, whose binary has no `version` command.
fn legacy() -> FakeRelease {
    FakeRelease {
        binary: Some("legacy sonarless-mcp version 0.8.1"),
        ..unsigned("0.8.1")
    }
}

/// Every release the checks have to refuse, and what the refusal says.
fn bad_releases() -> [(FakeRelease, &'static str); 4] {
    let bad = r("1.1.0");
    [
        (unsigned("1.1.0"), "must be signed"),
        (
            FakeRelease {
                sign_other: true,
                ..bad.clone()
            },
            "checksums.txt: signature verification failed",
        ),
        (
            FakeRelease {
                wrong_checksums: true,
                ..bad.clone()
            },
            "checksum mismatch",
        ),
        (
            FakeRelease {
                binary: Some("sonarless-mcp version 0.0.1"),
                ..bad
            },
            "does not name 1.1.0",
        ),
    ]
}

#[track_caller]
fn assert_refused(res: Result<Outcome, Error>, why: &str) {
    let e = res.unwrap_err();
    let text = e.to_string();
    assert!(matches!(e, Error::Refused(_) | Error::Unsigned(_)), "{e:?}");
    assert!(
        text.starts_with("refusing to upgrade: ") && text.contains(why),
        "{text}"
    );
    assert!(text.ends_with("sonarless-mcp was not changed"), "{text}");
}

#[track_caller]
fn assert_error(res: Result<Outcome, Error>, why: &str) {
    let text = res.unwrap_err().to_string();
    assert!(text.contains(why), "{text}");
}

fn installed(res: &Outcome, unsigned: bool) -> bool {
    matches!(&res.done, Done::Installed { unsigned: u, .. } if *u == unsigned)
}

#[test]
fn the_latest_signed_release_is_installed() {
    let fx = Fixture::new("1.0.0", &[r("1.0.0"), r("1.1.0")]);
    update_state(&state_path(&fx.up.cache_dir), |s| s.auto.failures = 3);
    let res = fx.up.upgrade(None, false).unwrap();
    assert_eq!(
        res.done,
        Done::Installed {
            path: fx.up.exe.clone(),
            unsigned: false
        }
    );
    assert!(res.newer);
    assert_eq!(fx.installed(), "sonarless-mcp version 1.1.0");
    assert_eq!(fx.state().auto.failures, 0);
    assert_eq!(
        *fx.logged.lock().unwrap(),
        "downloading sonarless-mcp 1.1.0 for linux/amd64\n"
    );
    let files: Vec<_> = std::fs::read_dir(fx.up.exe.parent().unwrap())
        .unwrap()
        .map(|f| f.unwrap().file_name())
        .collect();
    if cfg!(unix) {
        assert_eq!(files, ["sonarless-mcp"]);
    }
}

#[cfg(unix)]
#[test]
fn a_symlinked_install_keeps_its_link_and_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let mut fx = Fixture::new("1.0.0", &[r("1.1.0")]);
    let (target, link) = (fx.up.exe.clone(), fx.dir.path().join("link"));
    std::fs::set_permissions(&target, PermissionsExt::from_mode(0o750)).unwrap();
    std::os::unix::fs::symlink(&target, &link).unwrap();
    fx.up.exe = link.clone();
    fx.up.upgrade(None, false).unwrap();
    assert!(link.is_symlink());
    assert_eq!(std::fs::read(&target).unwrap(), b"sonarless-mcp version 1.1.0");
    assert_eq!(std::fs::metadata(&target).unwrap().permissions().mode() & 0o777, 0o750);
}

#[test]
fn the_latest_release_installed_changes_nothing() {
    let fx = Fixture::new("1.1.0", &[r("1.1.0")]);
    for tag in [None, Some("v1.1.0")] {
        let res = fx.up.upgrade(tag, false).unwrap();
        assert_eq!((res.done, res.newer), (Done::Nothing, false));
        assert_eq!(fx.asked().len(), 1, "only the release check");
    }
    fx.assert_unchanged();
}

#[test]
fn a_bad_release_is_refused_and_leaves_the_binary() {
    for (rel, why) in bad_releases() {
        let fx = Fixture::new("1.0.0", &[rel]);
        assert_refused(fx.up.upgrade(None, false), why);
        fx.assert_unchanged();
    }
}

#[test]
fn an_unsigned_release_is_refused_before_any_download() {
    let fx = Fixture::new("1.0.0", &[unsigned("1.1.0")]);
    assert!(matches!(fx.up.upgrade(None, false), Err(Error::Unsigned(_))));
    assert_eq!(fx.asked().len(), 1);
}

#[test]
fn a_development_build_only_installs_a_named_release() {
    let fx = Fixture::new("dev", &[r("1.1.0")]);
    assert_error(fx.up.upgrade(None, false), "reinstall it with the installer");
    assert!(fx.asked().is_empty());
    assert!(installed(&fx.up.upgrade(Some("v1.1.0"), false).unwrap(), false));
}

#[test]
fn unsigned_releases_install_only_when_they_predate_signing() {
    let forged = FakeRelease {
        sign_other: true,
        ..r("0.8.0")
    };
    let releases = [forged, legacy(), unsigned("0.9.5"), r("1.0.0"), unsigned("1.1.0")];
    let fx = Fixture::new("1.0.0", &releases);
    assert_refused(
        fx.up.upgrade(Some("v0.8.1"), false),
        "--version v0.8.1 --allow-unsigned`",
    );
    assert_refused(fx.up.upgrade(Some("v0.8.0"), true), "signature verification failed");
    assert_error(
        fx.up.upgrade(Some("v0.9.5"), true),
        "from before signing (0.8.1 or older)",
    );
    assert_error(
        fx.up.upgrade(Some("v1.1.0"), true),
        "only installs a release older than the running 1.0.0",
    );
    fx.asked();
    assert_error(fx.up.upgrade(None, true), "needs --version");
    assert!(fx.asked().is_empty());
    fx.assert_unchanged();

    assert!(installed(&fx.up.upgrade(Some("v0.8.1"), true).unwrap(), true));
    assert!(fx.installed().contains("0.8.1"));
}

#[test]
fn a_named_release_is_installed_with_or_without_its_v() {
    for tag in ["1.0.0", "v1.0.0"] {
        let fx = Fixture::new("1.1.0", &[r("1.0.0"), r("1.1.0")]);
        let res = fx.up.upgrade(Some(tag), false).unwrap();
        assert!(installed(&res, false) && !res.newer);
        assert_eq!(
            fx.up.upgrade(Some("v9.0.0"), false).unwrap_err().to_string(),
            "release v9.0.0 not found"
        );
    }
}

#[test]
fn a_check_changes_nothing() {
    let fx = Fixture::new("1.0.0", &[r("1.1.0")]);
    let res = fx.up.check(None).unwrap();
    assert!(res.newer && res.done == Done::Nothing);
    assert_eq!((res.current.as_str(), res.latest.as_str()), ("1.0.0", "1.1.0"));
    assert_eq!(fx.asked().len(), 1);
    assert!(!fx.up.cache_dir.exists());
    fx.assert_unchanged();
}

#[test]
fn a_platform_without_a_build_says_so() {
    let mut fx = Fixture::new("1.0.0", &[r("1.1.0")]);
    fx.up.os = "plan9";
    assert_error(
        fx.up.upgrade(None, false),
        "release v1.1.0 has no build for plan9/amd64 (sonarless-mcp_plan9_amd64.tar.gz)",
    );
}

#[test]
fn a_background_run_waits_for_a_release_to_soak() {
    let published = |ago| FakeRelease {
        published_at: Some(now() - hours(ago)),
        ..r("1.1.0")
    };
    let fx = Fixture::new("1.0.0", &[published(23)]);
    assert_eq!(fx.up.background().unwrap().done, Done::Waiting);
    assert_eq!(fx.asked().len(), 1);
    let s = fx.state();
    assert_eq!((s.latest_version.as_str(), s.checked_at), ("1.1.0", Some(now())));
    fx.assert_unchanged();

    let fx = Fixture::new("1.0.0", &[published(25)]);
    assert!(installed(&fx.up.background().unwrap(), false));
    let auto = fx.state().auto;
    assert_eq!(
        (auto.from.as_str(), auto.to.as_str(), auto.announced),
        ("1.0.0", "1.1.0", false)
    );
}

#[test]
fn a_failed_background_run_backs_off() {
    let fx = Fixture::new("1.0.0", &[unsigned("1.1.0")]);
    assert_refused(fx.up.background(), "must be signed");
    let auto = fx.state().auto;
    assert_eq!((auto.failures, auto.failed_version.as_str()), (1, "1.1.0"));
    assert_eq!(auto.retry_at, Some(now() + hours(24)));
    fx.asked();
    assert_eq!(
        fx.up.background().unwrap().done,
        Done::BackingOff(Some(now() + hours(24)))
    );
    assert_eq!(fx.asked().len(), 1, "only the release check");
    fx.assert_unchanged();
}

#[test]
fn a_background_run_ignores_prereleases() {
    let rc = FakeRelease {
        prerelease: true,
        ..r("1.1.0-rc.1")
    };
    let fx = Fixture::new("1.0.0", &[r("1.0.0"), rc]);
    let res = fx.up.background().unwrap();
    assert!(!res.newer && res.done == Done::Nothing);
}

#[test]
fn a_download_redirected_off_https_is_refused() {
    let fx = Fixture::new("1.0.0", &[r("1.1.0")]);
    fx.hook(|url| {
        assert!(url.starts_with("https://"), "followed to {url}");
        url.ends_with(CHECKSUMS)
            .then(|| respond(302, &[("Location", "http://example.invalid/checksums.txt")], ""))
    });
    assert_refused(fx.up.upgrade(None, false), "checksums.txt was redirected off https");
    fx.assert_unchanged();
}

#[test]
fn a_failing_download_is_retried_then_fetched_through_the_api() {
    let fx = Fixture::new("1.0.0", &[r("1.1.0")]);
    let direct = format!("{DOWNLOADS}/v1.1.0/{ARCHIVE}");
    let broken = direct.clone();
    fx.hook(move |url| (url == broken).then(|| respond(502, &[], "")));
    assert!(installed(&fx.up.upgrade(None, false).unwrap(), false));
    assert_eq!(fx.asked().iter().filter(|a| a.url == direct).count(), 3);
    let log = fx.logged.lock().unwrap();
    let want = format!(
        "downloading {ARCHIVE} from {direct}: HTTP 502 (3 attempts); downloaded {ARCHIVE} through the GitHub API instead"
    );
    assert!(log.contains(&want), "{log}");
}

#[test]
fn endless_redirects_end() {
    let fx = Fixture::new("1.0.0", &[r("1.1.0")]);
    fx.hook(|url| {
        url.starts_with(API)
            .then(|| respond(302, &[("Location", "/again")], ""))
    });
    assert_error(fx.up.check(None), "stopped after 10 redirects");
    assert_eq!(fx.asked().len(), 11);
}

#[test]
fn an_oversized_answer_is_not_read_whole() {
    let fx = Fixture::new("1.0.0", &[r("1.1.0")]);
    fx.hook(|url| url.ends_with(CHECKSUMS).then(|| respond(200, &[], vec![b'x'; 2 << 20])));
    assert_error(
        fx.up.upgrade(None, false),
        "downloading checksums.txt: larger than 1048576 bytes",
    );
    fx.assert_unchanged();
}

#[test]
fn the_token_goes_only_to_the_api() {
    let mut fx = Fixture::new("1.0.0", &[r("1.1.0")]);
    fx.up.client.token = Arc::new(|| Some(TOKEN.into()));
    // Forces the asset API, which redirects to the object storage.
    fx.hook(|url| url.starts_with(DOWNLOADS).then(|| respond(502, &[], "")));
    fx.up.upgrade(None, false).unwrap();
    let asked = fx.asked();
    for a in &asked {
        let want = a.url.starts_with(API).then(|| format!("Bearer {TOKEN}"));
        assert_eq!(a.authorization, want, "{}", a.url);
    }
    for host in [API, DOWNLOADS, OBJECTS] {
        assert!(asked.iter().any(|a| a.url.starts_with(host)), "{host} not asked");
    }
}

#[test]
fn an_asset_url_on_another_host_gets_no_token() {
    let mut fx = Fixture::new("1.0.0", &[r("1.1.0")]);
    fx.up.client.token = Arc::new(|| Some(TOKEN.into()));
    fx.hook(|url| {
        if !url.starts_with(&format!("{API}/")) {
            return Some(respond(404, &[], ""));
        }
        let asset = |name: &str| {
            format!(
                r#"{{"name":"{name}","browser_download_url":"{DOWNLOADS}/{name}","url":"https://api.test.evil/{name}"}}"#
            )
        };
        let assets = [ARCHIVE, CHECKSUMS, BUNDLE].map(asset).join(",");
        Some(respond(
            200,
            &[],
            format!(r#"{{"tag_name":"v1.1.0","assets":[{assets}]}}"#),
        ))
    });
    assert_error(fx.up.upgrade(None, false), "GitHub API fallback: ");
    let evil: Vec<_> = fx.asked().into_iter().filter(|a| a.url.contains("evil")).collect();
    assert!(!evil.is_empty() && evil.iter().all(|a| a.authorization.is_none()));
}

#[test]
fn a_release_check_redirected_off_https_is_refused() {
    let mut fx = Fixture::new("1.0.0", &[]);
    fx.up.client.token = Arc::new(|| Some(TOKEN.into()));
    // The host stays the same, so only refusing the hop keeps the token out of
    // the clear.
    fx.hook(|_| Some(respond(302, &[("Location", "http://api.test/x")], "")));
    let e = fx.up.check(Some("v1.1.0")).unwrap_err();
    assert!(matches!(e, Error::Refused(_)), "{e}");
    assert_eq!(fx.asked().len(), 1);
}

#[test]
fn a_rate_limited_upgrade_uses_the_releases_page() {
    let mut fx = Fixture::new("1.0.0", &[r("1.0.0"), r("1.1.0")]);
    fx.up.client.token = Arc::new(|| Some(TOKEN.into()));
    fx.hook(rate_limited);
    assert!(installed(&fx.up.upgrade(None, false).unwrap(), false));
    assert_eq!(fx.installed(), "sonarless-mcp version 1.1.0");
    let asked = fx.asked();
    let page = format!("{WEB}/{REPO}/releases");
    let urls: Vec<_> = asked.iter().skip(1).map(|a| a.url.clone()).collect();
    let want = [
        format!("{page}/latest"),
        format!("{page}/download/v1.1.0/{CHECKSUMS}"),
        format!("{page}/download/v1.1.0/{BUNDLE}"),
        format!("{page}/download/v1.1.0/{ARCHIVE}"),
    ];
    assert_eq!(urls, want, "no HTML page, no API fallback");
    assert!(asked.iter().skip(1).all(|a| a.authorization.is_none()));
}

#[test]
fn the_releases_page_fallback_refuses_the_same_releases() {
    for (rel, why) in bad_releases() {
        let fx = Fixture::new("1.0.0", &[rel]);
        fx.hook(rate_limited);
        assert_refused(fx.up.upgrade(None, false), why);
        fx.assert_unchanged();
    }
}

#[test]
fn a_rate_limited_named_release_is_confirmed_without_its_page() {
    let fx = Fixture::new("1.1.0", &[legacy(), r("1.0.0"), r("1.1.0")]);
    fx.hook(rate_limited);
    assert_eq!(
        fx.up.upgrade(Some("v9.0.0"), false).unwrap_err().to_string(),
        "release v9.0.0 not found"
    );
    assert_eq!(fx.asked()[1].method, "HEAD");
    assert!(installed(&fx.up.upgrade(Some("v1.0.0"), false).unwrap(), false));
    assert!(installed(&fx.up.upgrade(Some("v0.8.1"), true).unwrap(), true));
}

#[test]
fn only_a_rate_limit_falls_back() {
    for (status, header, body, falls_back) in [
        (429, ("X-RateLimit-Remaining", "0"), "", true),
        (403, ("Retry-After", "60"), "", true),
        (
            403,
            ("X-RateLimit-Remaining", "42"),
            "You have exceeded a secondary rate limit.",
            true,
        ),
        (403, ("X-RateLimit-Remaining", "42"), "Forbidden", false),
    ] {
        let fx = Fixture::new("1.0.0", &[r("1.1.0")]);
        fx.hook(move |url| url.starts_with(API).then(|| respond(status, &[header], body)));
        let res = fx.up.check(None);
        if falls_back {
            assert_eq!(res.unwrap().latest, "1.1.0");
        } else {
            assert_error(res, "checking releases: GitHub answered HTTP 403");
            assert_eq!(fx.asked().len(), 1);
        }
    }
}

/// Rate-limits the API and breaks the releases page.
fn down_everywhere(url: &str) -> Option<ureq::http::Response<ureq::Body>> {
    rate_limited(url).or_else(|| Some(respond(503, &[], "")))
}

#[test]
fn rate_limited_everywhere_says_when_to_retry() {
    let mut fx = Fixture::new("1.0.0", &[r("1.1.0")]);
    fx.up.client.token = Arc::new(|| Some(TOKEN.into()));
    fx.hook(down_everywhere);
    let text = fx.up.upgrade(None, false).unwrap_err().to_string();
    let reset = local_time(crate::gofmt::parse_rfc3339("2026-11-21T12:47:00Z").unwrap(), "%H:%M");
    let want = format!(
        "checking releases: GitHub's API is rate-limited until {reset}; set GH_TOKEN (or log in with gh) and retry"
    );
    assert!(text.starts_with(&want) && text.contains("HTTP 503"), "{text}");
    assert!(!text.contains(TOKEN));
    fx.assert_unchanged();
}

#[test]
fn a_rate_limited_background_run_waits_as_the_publication_time_is_unknown() {
    let fx = Fixture::new("1.0.0", &[r("1.1.0")]);
    fx.hook(rate_limited);
    assert_eq!(fx.up.background().unwrap().done, Done::Waiting);
    let s = fx.state();
    assert_eq!((s.latest_version.as_str(), s.checked_at), ("1.1.0", Some(now())));

    fx.hook(down_everywhere);
    fx.up.background().unwrap_err();
    assert_eq!(fx.state().latest_version, "1.1.0", "the cached release stays");
    fx.assert_unchanged();
}

#[test]
fn a_refresh_records_the_attempt_even_when_it_fails() {
    let fx = Fixture::new("1.0.0", &[r("1.1.0")]);
    let path = state_path(&fx.up.cache_dir);
    fx.hook(down_everywhere);
    refresh(&fx.up.client, &path, now()).unwrap_err();
    assert_eq!(fx.state().checked_at, Some(now()));
    assert!(!fx.state().check_due(now() + hours(23)) && fx.state().check_due(now() + hours(24)));
    fx.hook(|_| None);
    refresh(&fx.up.client, &path, now()).unwrap();
    assert_eq!(fx.state().latest_version, "1.1.0");
}

#[test]
fn this_platform_has_a_build_name() {
    assert!(["linux", "darwin", "windows"].contains(&OS), "{OS}");
    assert!(["amd64", "arm64"].contains(&ARCH), "{ARCH}");
    assert!(archive_name(OS, ARCH).starts_with("sonarless-mcp_"));
}

#[cfg(unix)]
#[test]
fn a_binary_runs_without_the_background_upgrade_and_notice() {
    let script = "echo $SONARLESS_AUTO_UPDATE $SONARLESS_UPDATE_NOTICE; echo err >&2; exit 3";
    let ran = run_binary(Path::new("/bin/sh"), &["-c", script]);
    assert_eq!(String::from_utf8(ran.output).unwrap(), "false false\nerr\n");
    assert_eq!(ran.error.as_deref(), Some("exit status 3"));
}
