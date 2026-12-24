//! The last initialize and tools/list results. They answer a client during a cold
//! start, and tools/list tells the bridge the tools' schemas.
use super::lock;
use super::message::Raw;
use crate::config::Config;
use crate::files;
use anyhow::Result;
use serde_json::value::RawValue;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use std::{fs, io, thread};

type Results<T> = BTreeMap<String, T>;

/// Per cache file, the results this process has stored or read. A gateway runs
/// many shims, and all of them share the one file. In-process readers answer from
/// here, so a call never loses its tool schemas because the file was being
/// replaced (on Windows a reader and a rename lock each other out; macOS readers
/// can fail transiently too). The file is only how the next process starts warm.
static MEMORY: Mutex<BTreeMap<PathBuf, Results<Arc<RawValue>>>> = Mutex::new(BTreeMap::new());

/// Bounds the retries of a read or replace that failed because another reader or
/// writer had the file at that moment.
const TRIES: usize = 5;
const RETRY_WAIT: Duration = Duration::from_millis(10);

fn file(cfg: &Config) -> PathBuf {
    cfg.cache_dir.join("mcp-cache.json")
}

fn retry<T, E>(mut f: impl FnMut() -> Result<T, E>) -> Result<T, E> {
    for _ in 1..TRIES {
        if let Ok(v) = f() {
            return Ok(v);
        }
        thread::sleep(RETRY_WAIT);
    }
    f()
}

pub fn get(cfg: &Config, method: &str) -> Option<Arc<RawValue>> {
    let path = file(cfg);
    if let Some(r) = lock(&MEMORY).get(&path).and_then(|c| c.get(method)) {
        return Some(r.clone());
    }
    // Unreadable is unknown for now; the next call reads the file again.
    let found = read(&path).ok()?.remove(method)?;
    let mut memory = lock(&MEMORY);
    let known = memory.entry(path).or_default();
    // One stored meanwhile wins.
    Some(known.entry(method.into()).or_insert_with(|| found.into()).clone())
}

/// The file's results. A missing file is an empty cache; any other failure is
/// returned, so callers treat the cache as unknown rather than empty.
fn read(path: &Path) -> Result<Results<Raw>> {
    retry(|| match fs::read(path) {
        Ok(text) => Ok(serde_json::from_slice(&text)?),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Results::new()),
        Err(e) => Err(e.into()),
    })
}

/// Records a result in memory and in the file. The read-modify-write runs under a
/// lock so concurrent stores of different methods don't drop each other; if the
/// file can't be read, the entries this process knows are written rather than an
/// otherwise empty cache.
pub fn put(cfg: &Config, method: &str, result: Raw) {
    let path = file(cfg);
    let result: Arc<RawValue> = result.into();
    let known = {
        let mut memory = lock(&MEMORY);
        let known = memory.entry(path.clone()).or_default();
        known.insert(method.into(), result.clone());
        known.clone()
    };
    let _lock = files::lock(&cfg.cache_dir, "mcp-cache.lock");
    let disk = read(&path).unwrap_or_default();
    if disk.get(method).is_some_and(|r| r.get() == result.get()) {
        return;
    }
    let mut all: BTreeMap<&str, &RawValue> = known.iter().map(|(m, r)| (&**m, &**r)).collect();
    all.extend(disk.iter().map(|(m, r)| (&**m, &**r)));
    all.insert(method, &result);
    if let Ok(text) = serde_json::to_vec(&all) {
        let _ = retry(|| files::replace(&path, &text, 0o600));
    }
}

/// Forgets what this process knows, as a new one would.
#[cfg(test)]
pub fn forget(cfg: &Config) {
    lock(&MEMORY).remove(&file(cfg));
}

#[cfg(test)]
mod tests {
    use super::super::message::raw;
    use super::*;
    use serde_json::json;

    #[test]
    fn concurrent_stores_keep_the_file_whole() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = &Config::for_test(dir.path());
        put(cfg, "tools/list", raw(&json!({"tools": [0]})));
        thread::scope(|s| {
            for method in ["tools/list", "initialize"] {
                for writer in 0..2 {
                    s.spawn(move || (0..50).for_each(|i| put(cfg, method, raw(&json!([writer, i])))));
                }
            }
            for _ in 0..200 {
                assert!(get(cfg, "tools/list").is_some());
                assert!(read(&file(cfg)).unwrap().contains_key("tools/list"));
            }
        });
        forget(cfg);
        assert!(get(cfg, "initialize").is_some() && get(cfg, "tools/list").is_some());
    }

    #[test]
    fn an_unreadable_file_is_unknown_not_empty() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = &Config::for_test(dir.path());
        put(cfg, "tools/list", raw(&1));
        put(cfg, "initialize", raw(&1));
        fs::write(file(cfg), r#"{"tools/list":"#).unwrap();
        assert!(read(&file(cfg)).is_err());
        put(cfg, "initialize", raw(&2));
        forget(cfg);
        assert_eq!(get(cfg, "tools/list").unwrap().get(), "1");
        assert_eq!(get(cfg, "initialize").unwrap().get(), "2");
    }
}
