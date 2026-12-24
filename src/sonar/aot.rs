//! JDK AOT caches (JEP 483, 514, 515) for SonarQube's web server and compute
//! engine, measured in docs/performance.md. Each JVM of a start without a cache
//! runs in training mode (-XX:AOTCacheOutput) and writes its cache when it exits,
//! that is when the server stops (an idle stop, `stop`); the next start maps it
//! (-XX:AOTCache). The choice is made inside the container at every start by a
//! wrapper around the image's entrypoint (aot_start.sh), so a cache never needs a
//! recreated container and a start never waits for one. Elasticsearch gets none:
//! it patches java.base, which turns class-data sharing off.
//!
//! The caches live in the server's data volume, named by a key of the image and
//! the JVM options; the wrapper removes any other. The JVM checks a cache against
//! itself (JDK, options, class path, jar times) and, with
//! -XX:+VerifySharedSpaces, its checksum, and runs without it when it does not
//! fit. After each start sonarless-mcp checks that the web server mapped the cache
//! it was offered; a rejected cache is removed so the next stop trains again, and
//! a second rejection in a row turns the caches off for a day.
use super::Server;
use super::server::LABEL_SPEC;
use crate::config::SERVER_AOT;
use crate::{docker, files};

/// Holds the caches, in the data volume (per SonarQube version).
const DIR: &str = "/opt/sonarqube/data/sonarless-aot";
/// Carries the cache key into the container.
const KEY_ENV: &str = "SQ_AOT_KEY";
/// The container's docker stop grace period. A training JVM writes its cache as
/// it exits (about 5 s for the compute engine and 13 s for the web server, one
/// after the other); Docker's default 10 s would kill the dump, and SonarQube's
/// own graceful stop as well.
const STOP_TIMEOUT: &str = "120";
/// Wraps the image's entrypoint. Its hash is part of the container's spec:
/// changing a byte recreates every user's container.
const START: &str = include_str!("aot_start.sh");
/// Prints the state of the web server's cache in the started container.
const PROBE: &str = include_str!("aot_probe.sh");

/// Names the caches of one image and one set of web and compute engine options:
/// a cache only fits the JVM and jars it was written by.
fn key(image_id: &str, opts: &[String]) -> String {
    let id = image_id.strip_prefix("sha256:").unwrap_or(image_id);
    let id = id.get(..12).unwrap_or(id);
    files::sha256_hex(format!("{id}\0{}", opts.join("\0")).as_bytes(), 6)
}

impl Server {
    fn aot_on(&self) -> bool {
        self.cfg.bool(SERVER_AOT)
    }

    /// The docker run arguments before the image (key, stop grace period,
    /// entrypoint) and after it (the wrapper script).
    pub(super) fn aot_run_args(&self) -> (Vec<String>, Vec<String>) {
        if !self.aot_on() {
            return Default::default();
        }
        // Not pulled yet: the run pulls it, and the tag stands for it.
        let id = docker::image_id(&self.cfg.server_image()).unwrap_or_else(|| self.cfg.server_image());
        let key = format!("{KEY_ENV}={}", key(&id, &self.cfg.server_java_opts()));
        let before = ["--stop-timeout", STOP_TIMEOUT, "-e", &key, "--entrypoint", "bash"];
        (before.map(Into::into).into(), ["-c", START].map(Into::into).into())
    }

    /// Joins the container spec: turning the caches on or off, or a new wrapper,
    /// recreates the container (data kept).
    pub(super) fn aot_spec(&self) -> Option<String> {
        self.aot_on()
            .then(|| format!("aot-{}", files::sha256_hex(START.as_bytes(), 4)))
    }

    /// The running server's cache state, as the probe prints it.
    fn aot_state(&self) -> String {
        match docker::exec(&self.name(), &["sh", "-c", PROBE]) {
            Ok((out, 0)) => out.trim().into(),
            _ => "unknown".into(),
        }
    }

    /// Runs after the server is UP. A cache on disk that the web server did not
    /// map was rejected by its JVM: it is removed, so the next stop trains again,
    /// and a second rejection in a row turns the caches off for a day. A mapped
    /// cache clears the rejection mark.
    pub(super) fn check_aot(&self) {
        if !self.aot_on() {
            return;
        }
        let script = match self.aot_state().as_str() {
            "used" => format!("rm -f \"{DIR}/${KEY_ENV}.rejected\""),
            "rejected" => {
                (self.log)(&format!(
                    "SonarQube's web server did not use its AOT cache; it is written again when the server stops ({SERVER_AOT})"
                ));
                format!(
                    "d={DIR} k=${KEY_ENV}\nrm -f \"$d/$k-web.aot\" \"$d/$k-ce.aot\"\n\
                     if [ -e \"$d/$k.rejected\" ]; then touch \"$d/$k.off\"; else touch \"$d/$k.rejected\"; fi"
                )
            }
            _ => return,
        };
        let _ = docker::exec(&self.name(), &["sh", "-c", &script]);
    }

    /// Describes the running server's AOT caches for `status`.
    pub fn aot_status(&self) -> String {
        if !self.aot_on() {
            return format!("disabled: {SERVER_AOT}=false");
        }
        let Some(c) = docker::inspect(&self.name()).ok().filter(|c| c.running()) else {
            return "unknown: the server is not running".into();
        };
        if c.label(LABEL_SPEC) != self.spec() {
            return "unknown: the server runs with other settings; the next start recreates it".into();
        }
        match self.aot_state().as_str() {
            "used" => "used",
            "training" => {
                "training: the web server and compute engine write their caches when the server stops; used from the next start"
            }
            "off" => "off: the JVM rejected the cache twice in a row; tried again after 24h0m0s",
            "rejected" => "rejected: the web server did not map its cache; written again at the next stop",
            _ => "unknown",
        }
        .into()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_cache_written_under_go_keeps_its_key() {
        let golden: serde_json::Value = serde_json::from_str(include_str!("testdata/aot_key.json")).unwrap();
        assert_eq!(
            super::key("sha256:0123456789abcdef", &["a=1".into(), "b=2".into()]),
            golden["key"]
        );
    }
}
