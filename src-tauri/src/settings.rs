/*
 * app_data/settings.json — the shared key-value settings file, read-modify-
 * write. Grew out of lib.rs's companion-only helpers: save_companion used to
 * write `{"companion": on}` WHOLESALE, which was fine while companion was the
 * only key and a silent clobber the moment a second one existed (the Last.fm
 * key is the second). All writers go through set_value now.
 *
 * Writes are serialized by a module mutex — two tray toggles can't interleave
 * their read-modify-write. The parsed root lives behind that same mutex:
 * first read populates the cache, later get_value calls serve it, set_value
 * merges then write_atomic's the file. A hand-edit to settings.json while
 * the app is running is not picked up by later reads. It never was reliable
 * (a live set_value already clobbered the file wholesale). Writers are rare
 * (tray clicks, hand edits while the app is closed), and a hand-edit during
 * a live write still loses politely (last writer wins whole-file).
 *
 * A file that is there but can't be read is never taken for an empty one
 * (2026-12-09). The first read used to cache `{}` on any failure, and the
 * next set_value then saved that over the file: one antivirus or backup
 * lock at startup would have cost every hotkey and API key. Now such a read
 * is retried on the next call, and a value set meanwhile waits in memory
 * until a read works. A file that reads but isn't a JSON object is copied
 * to settings.json.bad before the settings start over.
 */
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::Value;
use tauri::{AppHandle, Manager};

/// In-memory settings.json object. `from_disk` runs at most once per
/// instance — the test seam that proves a set/get round-trip is cache-only.
struct Cache {
    root: Option<Value>,
    /// Values set while the file couldn't be read. They join the root the
    /// first time a read works, and are written then.
    unsaved: Vec<(String, Value)>,
    /// The root holds values the file doesn't yet.
    dirty: bool,
}

impl Cache {
    const fn new() -> Self {
        Self {
            root: None,
            unsaved: Vec::new(),
            dirty: false,
        }
    }

    /// `from_disk` answers None when the file is there but can't be read
    /// just now. That must never stand in for "no settings": the root is
    /// what the next write saves over the file, so an empty one would wipe
    /// every other key (hotkeys, the Last.fm key).
    fn load(&mut self, from_disk: impl FnOnce() -> Option<Value>) -> Option<&mut Value> {
        if self.root.is_none() {
            let mut root = from_disk()?;
            let map = root.as_object_mut().expect("the root is always an object");
            for (key, value) in self.unsaved.drain(..) {
                map.insert(key, value);
                self.dirty = true;
            }
            self.root = Some(root);
        }
        self.root.as_mut()
    }

    fn get(&mut self, key: &str, from_disk: impl FnOnce() -> Option<Value>) -> Option<Value> {
        match self.load(from_disk) {
            Some(root) => root.get(key).cloned(),
            None => self
                .unsaved
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.clone()),
        }
    }

    fn set(&mut self, key: &str, value: Value, from_disk: impl FnOnce() -> Option<Value>) {
        match self.load(from_disk) {
            Some(root) => {
                root.as_object_mut()
                    .expect("the root is always an object")
                    .insert(key.to_string(), value);
                self.dirty = true;
            }
            None => {
                self.unsaved.retain(|(k, _)| k != key);
                self.unsaved.push((key.to_string(), value));
            }
        }
    }

    /// The file's next content, when the root holds something unwritten.
    fn take_unwritten(&mut self) -> Option<String> {
        let root = self.root.as_ref()?;
        std::mem::take(&mut self.dirty).then(|| root.to_string())
    }
}

static GATE: Mutex<Cache> = Mutex::new(Cache::new());

fn lock() -> std::sync::MutexGuard<'static, Cache> {
    GATE.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn path(app: &AppHandle) -> Option<PathBuf> {
    app.path()
        .app_data_dir()
        .ok()
        .map(|d| d.join("settings.json"))
}

fn empty() -> Value {
    Value::Object(Default::default())
}

/// The file's root. A missing file is no settings yet. A file that is
/// there but can't be read (another program holds it) is None: try again
/// later, never treat it as empty. A file that reads but isn't a JSON
/// object can't get better, so it is copied to settings.json.bad for a
/// hand rescue and the settings start over.
fn read_disk(app: &AppHandle) -> Option<Value> {
    let Some(p) = path(app) else {
        return Some(empty());
    };
    match std::fs::read_to_string(&p) {
        Ok(raw) => Some(parse(&raw).unwrap_or_else(|| {
            let bad = p.with_extension("json.bad");
            log::warn!(
                "settings: settings.json is not a JSON object; kept a copy at {} and started over",
                bad.display()
            );
            let _ = std::fs::copy(&p, &bad);
            empty()
        })),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(empty()),
        Err(e) => {
            log::warn!("settings: settings.json can't be read right now: {e}");
            None
        }
    }
}

fn parse(raw: &str) -> Option<Value> {
    serde_json::from_str::<Value>(raw)
        .ok()
        .filter(Value::is_object)
}

fn flush(app: &AppHandle, cache: &mut Cache, what: &str) {
    let Some(serialized) = cache.take_unwritten() else {
        return;
    };
    let Some(p) = path(app) else { return };
    if let Err(e) = write_atomic(&p, serialized.as_bytes()) {
        log::warn!("settings: {what} not persisted: {e}");
    }
}

pub fn get_value(app: &AppHandle, key: &str) -> Option<Value> {
    let mut cache = lock();
    let value = cache.get(key, || read_disk(app));
    // A read that just worked may have brought in values set while the
    // file was unreadable.
    flush(app, &mut cache, "earlier changes");
    value
}

pub fn get_string(app: &AppHandle, key: &str) -> Option<String> {
    get_value(app, key)?.as_str().map(str::to_string)
}

pub fn get_bool(app: &AppHandle, key: &str, default: bool) -> bool {
    get_value(app, key)
        .and_then(|v| v.as_bool())
        .unwrap_or(default)
}

pub fn set_value(app: &AppHandle, key: &str, value: Value) {
    let mut cache = lock();
    cache.set(key, value, || read_disk(app));
    if cache.root.is_none() {
        log::warn!("settings: {key} is held in memory until settings.json can be read");
    }
    flush(app, &mut cache, key);
}

pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let dir = path.parent().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "target path has no parent dir",
        )
    })?;
    std::fs::create_dir_all(dir)?;
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("pulse");
    let tmp = dir.join(format!(".{name}.tmp"));
    // fsync the temp BEFORE the rename. `fs::write` only lands the bytes in the
    // page cache; the rename is metadata-ordered but the DATA is not, so a power
    // loss after the rename can still commit a torn/empty file (the exact
    // failure this atomic-replace exists to prevent, just moved one step later).
    // sync_all() forces the bytes durable first, so the rename only ever exposes
    // a fully-written temp. The handle is dropped (closed) before the rename —
    // Windows won't MoveFileExW over/from an open handle.
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        // Don't leak the temp if the swap failed.
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

/// Shared hard cap for reading a JSON HTTP response body. ureq's `into_json`
/// has NO size limit, so a hostile or compromised endpoint could stream a
/// multi-GB body and OOM the parse; every JSON payload the app reads (lyrics,
/// Last.fm similars, Spotify player/token state) is a small document, so 2 MiB
/// clears them all with headroom.
pub(crate) const JSON_CAP: u64 = 2 * 1024 * 1024;

/// Capped replacement for `ureq::Response::into_json`: parse the body reading
/// at most `cap` bytes. A body that would exceed the cap fails to parse, which
/// every caller already treats as offline/None — the safe read for a payload
/// that large. Lives here beside `write_atomic` as the crate's shared
/// robust-I/O helpers.
pub(crate) fn json_capped<T: serde::de::DeserializeOwned>(
    resp: ureq::Response,
    cap: u64,
) -> serde_json::Result<T> {
    serde_json::from_reader(resp.into_reader().take(cap))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::cell::Cell;

    #[test]
    fn set_then_get_does_not_reload() {
        let mut cache = Cache::new();
        let loads = Cell::new(0);
        cache.set("a", json!(1), || {
            loads.set(loads.get() + 1);
            Some(json!({}))
        });
        assert_eq!(loads.get(), 1);
        let got = cache.get("a", || {
            loads.set(loads.get() + 1);
            panic!("disk re-read");
        });
        assert_eq!(got, Some(json!(1)));
        assert_eq!(loads.get(), 1);
    }

    #[test]
    fn merge_keeps_both_keys() {
        let mut cache = Cache::new();
        let loads = Cell::new(0);
        cache.set("a", json!(1), || {
            loads.set(loads.get() + 1);
            Some(json!({}))
        });
        cache.set("b", json!(2), || {
            loads.set(loads.get() + 1);
            Some(json!({"a": 0}))
        });
        assert_eq!(
            loads.get(),
            1,
            "second set must merge the cache, not reload"
        );
        assert_eq!(cache.get("a", || panic!("disk re-read")), Some(json!(1)));
        assert_eq!(cache.get("b", || panic!("disk re-read")), Some(json!(2)));
    }

    #[test]
    fn an_unreadable_file_is_never_taken_for_no_settings() {
        let mut cache = Cache::new();
        // The file is there but locked: the change waits in memory, and
        // nothing is ready to write over the file.
        cache.set("companion", json!(false), || None);
        assert_eq!(cache.take_unwritten(), None);
        assert_eq!(cache.get("companion", || None), Some(json!(false)));
        assert_eq!(cache.get("lastfm_api_key", || None), None);
        // The next read works: the file's other keys survive, the waiting
        // change joins them, and now there is something to write.
        let on_disk = json!({"lastfm_api_key": "k", "companion": true});
        assert_eq!(
            cache.get("lastfm_api_key", || Some(on_disk.clone())),
            Some(json!("k"))
        );
        let written: Value = serde_json::from_str(&cache.take_unwritten().unwrap()).unwrap();
        assert_eq!(written, json!({"lastfm_api_key": "k", "companion": false}));
        assert_eq!(cache.take_unwritten(), None, "written once");
    }

    #[test]
    fn a_plain_read_writes_nothing() {
        let mut cache = Cache::new();
        assert_eq!(cache.get("a", || Some(json!({"a": 1}))), Some(json!(1)));
        assert_eq!(cache.take_unwritten(), None);
    }

    #[test]
    fn only_a_json_object_parses_as_settings() {
        assert_eq!(parse(r#"{"a":1}"#), Some(json!({"a": 1})));
        assert_eq!(parse(""), None);
        assert_eq!(parse("[1]"), None);
        assert_eq!(parse(r#"{"a":"#), None);
    }
}
