//! A GitHub with fake releases for tests, answering in process, and an installed
//! binary to upgrade from them.
use super::archive::{BUNDLE, CHECKSUMS, archive_name};
use super::*;
use crate::gofmt::{parse_rfc3339, rfc3339};
use serde_json::json;
use std::fs;
use std::io::Write;
use std::sync::{Arc, Mutex};
use ureq::Body;
use ureq::http::{Request, Response};

pub const API: &str = "https://api.test";
pub const WEB: &str = "https://web.test";
/// Where release download URLs point.
pub const DOWNLOADS: &str = "https://downloads.test";
/// Where the API redirects asset downloads, as GitHub's to its object storage.
pub const OBJECTS: &str = "https://objects.test";

/// An invented token; no real one appears in the tests.
pub const TOKEN: &str = "gho_FAKEtokenFORtests0000000000000000";

const PLATFORMS: [(&str, &str); 3] = [("linux", "amd64"), ("darwin", "arm64"), ("windows", "amd64")];

pub fn now() -> SystemTime {
    parse_rfc3339("2026-11-21T12:00:00Z").unwrap()
}

pub fn hours(n: u64) -> Duration {
    Duration::from_secs(n * 3600)
}

#[derive(Clone, Default)]
pub struct FakeRelease {
    pub version: &'static str,
    pub prerelease: bool,
    /// None: long past any soak period.
    pub published_at: Option<SystemTime>,
    /// None: a marker text naming the version, which `run_marker` echoes.
    pub binary: Option<&'static str>,
    /// Lists a wrong digest for every archive.
    pub wrong_checksums: bool,
    /// The bundle signs other bytes than the checksums file.
    pub sign_other: bool,
    pub unsigned: bool,
}

impl FakeRelease {
    pub fn new(version: &'static str) -> Self {
        Self {
            version,
            ..Self::default()
        }
    }

    fn tag(&self) -> String {
        format!("v{}", self.version)
    }

    fn files(&self) -> Files {
        let marker = format!("sonarless-mcp version {}", self.version);
        let binary = self.binary.unwrap_or(&marker);
        let mut sums = String::new();
        let mut files = vec![];
        for (os, arch) in PLATFORMS {
            let name = archive_name(os, arch);
            let data = archive(&name, binary.as_bytes());
            let listed = if self.wrong_checksums { b"other" } else { &data[..] };
            sums += &format!("{}  {name}\n", crate::files::sha256_hex(listed, 32));
            files.push((name, data));
        }
        if !self.unsigned {
            let signed = if self.sign_other { "other" } else { &sums };
            files.push((BUNDLE.into(), signature(signed.as_bytes())));
        }
        files.push((CHECKSUMS.into(), sums.into_bytes()));
        files
    }
}

fn signature(artifact: &[u8]) -> Vec<u8> {
    format!("signed {}", crate::files::sha256_hex(artifact, 32)).into_bytes()
}

fn verify(bundle: &[u8], artifact: &[u8]) -> Result<(), String> {
    (bundle == signature(artifact))
        .then_some(())
        .ok_or_else(|| "made by someone else".into())
}

/// A release archive as .github/scripts/build-archive.sh packs it.
pub fn archive(name: &str, binary: &[u8]) -> Vec<u8> {
    let zipped = name.ends_with(".zip");
    let bin = if zipped { "sonarless-mcp.exe" } else { "sonarless-mcp" };
    let files = [
        ("LICENSE", &b"MIT\n"[..]),
        ("NOTICE", b"option-ext\n"),
        ("README.md", b"# sonarless-mcp\n"),
        (bin, binary),
    ];
    if zipped {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(vec![]));
        for (name, data) in files {
            zip.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(data).unwrap();
        }
        return zip.finish().unwrap().into_inner();
    }
    let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(vec![], flate2::Compression::fast()));
    for (name, data) in files {
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o755);
        tar.append_data(&mut header, name, data).unwrap();
    }
    tar.into_inner().unwrap().finish().unwrap()
}

pub fn respond(status: u16, headers: &[(&str, &str)], body: impl Into<Vec<u8>>) -> Response<Body> {
    let mut r = Response::builder().status(status);
    for (name, value) in headers {
        r = r.header(*name, *value);
    }
    r.body(Body::builder().data(body)).unwrap()
}

/// As GitHub answers the REST API once the unauthenticated budget is spent.
pub fn rate_limited(url: &str) -> Option<Response<Body>> {
    let reset = parse_rfc3339("2026-11-21T12:47:00Z").unwrap();
    let reset = reset
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        .to_string();
    url.starts_with(API).then(|| {
        respond(
            403,
            &[("X-RateLimit-Remaining", "0"), ("X-RateLimit-Reset", &reset)],
            r#"{"message":"API rate limit exceeded for 192.0.2.1."}"#,
        )
    })
}

/// Names and contents.
type Files = Vec<(String, Vec<u8>)>;
type Hook = Box<dyn Fn(&str) -> Option<Response<Body>> + Send>;

pub struct Asked {
    pub method: String,
    pub url: String,
    pub authorization: Option<String>,
}

#[derive(Default)]
struct Served {
    releases: Vec<(FakeRelease, Files)>,
    asked: Mutex<Vec<Asked>>,
    hook: Mutex<Option<Hook>>,
}

impl Served {
    fn serve(&self, req: &Request<()>) -> Response<Body> {
        let url = req.uri().to_string();
        let authorization = req.headers().get("Authorization").map(|v| v.to_str().unwrap().into());
        self.asked.lock().unwrap().push(Asked {
            method: req.method().to_string(),
            url: url.clone(),
            authorization,
        });
        if let Some(resp) = self.hook.lock().unwrap().as_ref().and_then(|h| h(&url)) {
            return resp;
        }
        self.answer(&url, req).unwrap_or_else(|| respond(404, &[], "not found"))
    }

    fn answer(&self, url: &str, req: &Request<()>) -> Option<Response<Body>> {
        let tagged = |tag: &str| self.releases.iter().find(|r| r.0.tag() == tag);
        let latest = self.releases.iter().rfind(|r| !r.0.prerelease);
        let file = |path: &str| {
            let (tag, name) = path.split_once('/')?;
            let data = &tagged(tag)?.1.iter().find(|f| f.0 == name)?.1;
            Some(respond(200, &[], data.clone()))
        };
        let redirect = |to: String| Some(respond(302, &[("Location", &to)], ""));
        if let Some(path) = url.strip_prefix(&format!("{API}/repos/{REPO}/releases/")) {
            if let Some(path) = path.strip_prefix("assets/") {
                assert_eq!(req.headers()["Accept"], "application/octet-stream");
                return redirect(format!("{OBJECTS}/{path}"));
            }
            return api_release(match path.strip_prefix("tags/") {
                Some(tag) => tagged(tag)?,
                None => latest?,
            });
        }
        if let Some(path) = url.strip_prefix(&format!("{WEB}/{REPO}/releases/")) {
            if let Some(path) = path.strip_prefix("download/") {
                return file(path);
            }
            if let Some(tag) = path.strip_prefix("tag/") {
                return tagged(tag).map(|_| respond(200, &[], "<html>"));
            }
            let page = latest.map(|r| format!("/tag/{}", r.0.tag())).unwrap_or_default();
            return redirect(format!("{WEB}/{REPO}/releases{page}"));
        }
        file(
            url.strip_prefix(DOWNLOADS)
                .or(url.strip_prefix(OBJECTS))?
                .strip_prefix('/')?,
        )
    }
}

fn api_release((rel, files): &(FakeRelease, Files)) -> Option<Response<Body>> {
    let tag = rel.tag();
    let assets: Vec<_> = files
        .iter()
        .map(|(name, _)| {
            json!({
                "name": name,
                "url": format!("{API}/repos/{REPO}/releases/assets/{tag}/{name}"),
                "browser_download_url": format!("{DOWNLOADS}/{tag}/{name}"),
            })
        })
        .collect();
    let published = rel.published_at.map_or("2020-01-01T00:00:00Z".into(), rfc3339);
    let body = json!({
        "tag_name": tag,
        "html_url": format!("https://github.com/{REPO}/releases/tag/{tag}"),
        "prerelease": rel.prerelease,
        "draft": false,
        "published_at": published,
        "assets": assets,
    });
    Some(respond(200, &[], body.to_string()))
}

/// Runs the marker binaries: `version` prints the file, which names its version.
/// One that starts with "legacy " answers only `--version`, as releases before
/// the `version` command did.
fn run_marker(exe: &Path, args: &[&str]) -> Ran {
    let content = fs::read_to_string(exe).unwrap();
    let (output, fails) = match (content.strip_prefix("legacy "), args) {
        (Some(version), ["--version"]) => (version, false),
        (None, ["version"]) => (&content[..], false),
        _ => ("Error: unknown command", true),
    };
    Ran {
        output: output.into(),
        error: fails.then(|| "exit status 1".into()),
    }
}

/// An installed binary, a GitHub with releases, and an upgrader wired to both.
pub struct Fixture {
    /// Deleted when dropped.
    #[cfg_attr(windows, allow(dead_code))]
    pub dir: tempfile::TempDir,
    pub up: Upgrader,
    pub logged: Arc<Mutex<String>>,
    served: Arc<Served>,
}

impl Fixture {
    pub fn new(current: &str, releases: &[FakeRelease]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let bin = crate::files::real_path(dir.path()).unwrap().join("bin");
        fs::create_dir(&bin).unwrap();
        let exe = bin.join("sonarless-mcp");
        fs::write(&exe, format!("installed {current}")).unwrap();
        let served = Arc::new(Served {
            releases: releases.iter().map(|r| (r.clone(), r.files())).collect(),
            ..Served::default()
        });
        let logged = Arc::new(Mutex::new(String::new()));
        let (server, log) = (served.clone(), logged.clone());
        let up = Upgrader {
            current: current.into(),
            client: Client {
                http: Http::fake(move |req| server.serve(&req)),
                api_url: API.into(),
                web_url: WEB.into(),
                token: Arc::new(|| None),
            },
            verifier: Verifier::fake(verify),
            exe,
            os: "linux",
            arch: "amd64",
            run: run_marker,
            now: now(),
            cache_dir: dir.path().join("cache"),
            log: Arc::new(move |line| *log.lock().unwrap() += &format!("{line}\n")),
        };
        Self {
            dir,
            up,
            logged,
            served,
        }
    }

    /// Lets `hook` answer a URL before the server does.
    pub fn hook(&self, hook: impl Fn(&str) -> Option<Response<Body>> + Send + 'static) {
        *self.served.hook.lock().unwrap() = Some(Box::new(hook));
    }

    /// The requests made since the last call.
    pub fn asked(&self) -> Vec<Asked> {
        std::mem::take(&mut self.served.asked.lock().unwrap())
    }

    pub fn state(&self) -> state::State {
        read_state(&state_path(&self.up.cache_dir))
    }

    pub fn installed(&self) -> String {
        fs::read_to_string(&self.up.exe).unwrap()
    }

    #[track_caller]
    pub fn assert_unchanged(&self) {
        assert_eq!(self.installed(), format!("installed {}", self.up.current));
        let files = fs::read_dir(self.up.exe.parent().unwrap()).unwrap().count();
        assert_eq!(files, 1, "leftover files next to the binary");
    }
}
