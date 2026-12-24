//! What a scan shows and saves: the scanner's log and the summary's metrics.
use crate::config::Config;
use crate::files;
use crate::sonar::Client;
use serde::Deserialize;
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// How much of the scanner log a failed scan shows.
pub const TAIL_LINES: usize = 40;
/// How much of the log is read to find those lines.
const TAIL_BYTES: u64 = 1 << 20;

/// Where the full output of the last scan of `key` is saved.
pub fn log_path(cfg: &Config, key: &str) -> PathBuf {
    let safe = |c: char| {
        if c.is_ascii_alphanumeric() || ".-_".contains(c) {
            c
        } else {
            '_'
        }
    };
    let name: String = key.chars().map(safe).collect();
    cfg.cache_dir.join("scans").join(name + ".log")
}

/// Truncates and opens a scan log. It names the workspace and the build's output,
/// so it is readable by the user only.
pub fn open_log(path: &Path) -> io::Result<File> {
    if let Some(dir) = path.parent() {
        files::create_private_dir(dir)?;
    }
    let mut o = OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    o.open(path)
}

/// The last `n` lines of a file, indented.
pub fn log_tail(path: &Path, n: usize) -> String {
    let text = last_bytes(path).unwrap_or_default();
    let text = String::from_utf8_lossy(&text).replace("\r\n", "\n");
    let text = text.trim_end_matches('\n');
    if text.is_empty() {
        return "  (the log is empty)".into();
    }
    let lines: Vec<_> = text.split('\n').collect();
    format!("  {}", lines[lines.len().saturating_sub(n)..].join("\n  "))
}

fn last_bytes(path: &Path) -> io::Result<Vec<u8>> {
    let mut f = File::open(path)?;
    let skipped = f.metadata()?.len().saturating_sub(TAIL_BYTES);
    f.seek(SeekFrom::Start(skipped))?;
    let mut out = vec![];
    f.take(TAIL_BYTES).read_to_end(&mut out)?;
    Ok(out)
}

/// The measures the scan summary shows, in order, with their labels and units.
const SUMMARY_METRICS: [(&str, &str, &str); 8] = [
    ("new_violations", "new issues", ""),
    ("violations", "issues", ""),
    ("bugs", "bugs", ""),
    ("vulnerabilities", "vulnerabilities", ""),
    ("code_smells", "code smells", ""),
    ("security_hotspots", "hotspots", ""),
    ("coverage", "coverage", "%"),
    ("duplicated_lines_density", "duplications", "%"),
];

/// One line of the project's key metrics, or none when the server would not say.
pub fn summarize_measures(admin: &Client, key: &str) -> Option<String> {
    #[derive(Deserialize)]
    struct Answer {
        #[serde(default)]
        component: Component,
    }
    #[derive(Default, Deserialize)]
    struct Component {
        #[serde(default)]
        measures: Vec<Measure>,
    }
    #[derive(Deserialize)]
    struct Measure {
        metric: String,
        #[serde(flatten)]
        whole: Value,
        /// New-code metrics carry their value here.
        period: Option<Value>,
    }
    #[derive(Deserialize)]
    struct Value {
        #[serde(default)]
        value: String,
    }
    let raw = admin.measures(key, &SUMMARY_METRICS.map(|(metric, ..)| metric)).ok()?;
    let answer: Answer = serde_json::from_str(raw.get()).ok()?;
    let mut values = HashMap::new();
    for m in answer.component.measures {
        let value = Some(m.whole).filter(|v| !v.value.is_empty()).or(m.period);
        values.extend(value.map(|v| (m.metric, v.value)).filter(|(_, v)| !v.is_empty()));
    }
    let shown = SUMMARY_METRICS.iter().filter_map(|(metric, label, unit)| {
        let value = values.get(*metric)?;
        Some(format!("{label} {value}{unit}"))
    });
    let shown: Vec<_> = shown.collect();
    (!shown.is_empty()).then(|| format!("metrics:   {}", shown.join(", ")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_log_name_holds_only_safe_characters() {
        let cfg = Config::for_test("/c");
        assert_eq!(
            log_path(&cfg, "com.acme:web/ü-1_x"),
            Path::new("/c/cache/scans/com.acme_web__-1_x.log")
        );
    }

    #[test]
    fn the_tail_is_the_last_lines_even_of_a_huge_log() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log");
        assert_eq!(log_tail(&path, 2), "  (the log is empty)");
        std::fs::write(&path, "one\r\ntwo\r\nthree\r\n\n").unwrap();
        assert_eq!(log_tail(&path, 2), "  two\n  three");
        let huge = "x".repeat(TAIL_BYTES as usize) + "\nlast\n";
        std::fs::write(&path, huge).unwrap();
        assert_eq!(log_tail(&path, 1), "  last");
    }
}
