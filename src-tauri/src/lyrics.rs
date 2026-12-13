//! Synced lyrics via LRCLIB (lrclib.net — free, no auth, please send a UA).
//! Strategy: an exact /api/get (artist+title+album+duration) and a raw-title
//! /api/search run CONCURRENTLY — Apple Music's exact call almost always 404s
//! on its album suffix, so the search is on the common path; overlapping them
//! turns a miss-then-hit from a SUM of two slow calls into a MAX. A
//! normalized-title search follows only when both miss. Search hits are
//! filtered by duration ±4s and prefer ORIGINAL-SCRIPT entries (hangul/CJK/
//! kana) over romanized uploads — LRCLIB's K-pop catalog is full of both, and
//! which one sorts first is luck (measured 2026-07-10: NMIXX "KNOW ABOUT ME"
//! led with 3 romanized entries ahead of 4 hangul ones). Successful lookups
//! cache to disk; misses cache in-memory per session so a track without
//! lyrics isn't re-fetched every poll but gets another chance next launch.
//! Only timed lyrics display, so a plain-only exact match never beats a timed
//! search hit, and a cached plain-only answer gets one fresh look per launch.
//! A song with a saved karaoke sync never goes back to LRCLIB: its sync
//! keeps the exact text its words were timed to (`karaoke::saved_source`).

use serde::{Deserialize, Serialize};
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;

use crate::settings::{json_capped, JSON_CAP};

const UA: &str = concat!(
    "Palette/",
    env!("CARGO_PKG_VERSION"),
    " (https://github.com/thientran01/palette)"
);
// LRCLIB normally answers in <1s but degrades to 7-9s first-byte under load
// (measured 2026-07-07) — a 5s timeout lost every race on a cold cache. The
// fetch runs off the main thread and the UI shows the big-art fallback while
// waiting, so a generous timeout costs nothing visible.
const TIMEOUT: Duration = Duration::from_secs(15);
/// How long a Latin-only exact hit waits for the racing search to offer an
/// original-script upgrade before serving what it has. The search launched
/// alongside the exact call, so it has had the exact call's whole latency as
/// a head start — under LRCLIB's normal <1s answers this window never
/// actually elapses; under degraded 7-9s first-bytes we'd rather show
/// romanized lyrics than stall the happy path toward the full timeout.
const UPGRADE_GRACE: Duration = Duration::from_secs(3);
const DURATION_TOLERANCE_S: f64 = 4.0;
/// About 5 KB a song, so the cap is ~25 MB on disk. It sits above the whole
/// library a heavy listener has played (2,848 songs on one PC, 2026-12), so a song
/// only ages out after thousands of newer ones; each eviction is a fresh
/// LRCLIB look that can land on a different upload than the one showing.
const CACHE_MAX_FILES: usize = 5000;

/// Transport-level failure (offline, DNS, timeout) — distinct from a served
/// 404. Callers bail early and must NOT record a miss: a Wi-Fi blip would
/// otherwise suppress lyrics for the track until relaunch.
struct Offline;

#[derive(Serialize, Deserialize, Clone, Default)]
pub struct Lyrics {
    pub synced: Option<String>,
    /// Disk-cache + picker only. The frontend never reads it; `LyricsOut`
    /// is what `media_lyrics` serializes.
    pub plain: Option<String>,
    /// True only when the fetch bailed on a transport failure (offline, DNS,
    /// timeout) rather than a served "no lyrics" answer — lets the caption
    /// distinguish "unavailable — offline" from "No synced lyrics". Defaults
    /// false (served miss / cache hit / success); cache files predating this
    /// field deserialize to false, which is correct — a cached record is
    /// never an offline result.
    #[serde(default)]
    pub offline: bool,
}

/// IPC payload for `media_lyrics`. Omits `plain` (unread in `src/`).
#[derive(Serialize, Clone, Default)]
pub struct LyricsOut {
    pub synced: Option<String>,
    #[serde(default)]
    pub offline: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub words: Vec<crate::align::Word>,
}

impl From<Lyrics> for LyricsOut {
    fn from(lyrics: Lyrics) -> Self {
        Self {
            synced: lyrics.synced,
            offline: lyrics.offline,
            words: Vec::new(),
        }
    }
}

impl Lyrics {
    fn is_empty(&self) -> bool {
        self.synced.is_none() && self.plain.is_none()
    }

    /// The transport-failure sentinel returned to the frontend (never cached).
    fn offline() -> Self {
        Self {
            offline: true,
            ..Self::default()
        }
    }
}

#[derive(Deserialize)]
struct LrclibRecord {
    #[serde(rename = "syncedLyrics")]
    synced_lyrics: Option<String>,
    #[serde(rename = "plainLyrics")]
    plain_lyrics: Option<String>,
    duration: Option<f64>,
}

impl LrclibRecord {
    fn into_lyrics(self) -> Lyrics {
        Lyrics {
            synced: self.synced_lyrics.filter(|s| !s.trim().is_empty()),
            plain: self.plain_lyrics.filter(|s| !s.trim().is_empty()),
            offline: false,
        }
    }

    /// True when the record carries no usable lyric text.
    fn is_empty_record(&self) -> bool {
        self.synced_lyrics
            .as_deref()
            .map(|s| s.trim().is_empty())
            .unwrap_or(true)
            && self
                .plain_lyrics
                .as_deref()
                .map(|s| s.trim().is_empty())
                .unwrap_or(true)
    }

    fn has_synced(&self) -> bool {
        self.synced_lyrics
            .as_deref()
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false)
    }

    /// True when the synced text carries the song's original script rather
    /// than a romanization. Only scripts that romanized uploads actually
    /// transliterate away count (hangul, CJK ideographs, kana) — NOT all of
    /// non-ASCII, so accented Latin lyrics don't false-positive.
    fn has_original_script(&self) -> bool {
        const MIN_CHARS: usize = 10; // above stray-glyph noise; real entries have hundreds
        self.synced_lyrics
            .as_deref()
            .map(|s| {
                s.chars()
                    .filter(|&c| {
                        matches!(u32::from(c),
                            0xAC00..=0xD7A3 | 0x1100..=0x11FF | 0x3130..=0x318F // hangul
                            | 0x4E00..=0x9FFF | 0x3400..=0x4DBF // CJK ideographs
                            | 0x3040..=0x30FF // kana
                        )
                    })
                    .take(MIN_CHARS)
                    .count()
                    >= MIN_CHARS
            })
            .unwrap_or(false)
    }
}

fn session_misses() -> &'static Mutex<HashSet<String>> {
    static MISSES: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    MISSES.get_or_init(|| Mutex::new(HashSet::new()))
}

pub(crate) fn key_for(artist: &str, title: &str, album: &str, duration_s: i64) -> String {
    let mut h = DefaultHasher::new();
    // "v2" = the 2026-07-10 original-script preference: resalted so tracks
    // cached under the old picker (possibly romanized) refetch once; the
    // orphaned v1 files age out via the CACHE_MAX_FILES eviction.
    ("v2", artist, title, album, duration_s).hash(&mut h);
    format!("{:x}", h.finish())
}

pub(crate) fn key_for_ms(artist: &str, title: &str, album: &str, duration_ms: i64) -> String {
    key_for(artist, title, album, (duration_ms + 500) / 1000)
}

pub(crate) fn cached_synced(
    cache_dir: &Path,
    artist: &str,
    title: &str,
    album: &str,
    duration_ms: i64,
) -> Option<String> {
    let key = key_for_ms(artist, title, album, duration_ms);
    let raw = std::fs::read_to_string(cache_dir.join(format!("{key}.json"))).ok()?;
    let lyrics: Lyrics = serde_json::from_str(&raw).ok()?;
    lyrics.synced.filter(|s| !s.trim().is_empty())
}

/// Strip parentheticals and "feat." tails for the fallback search — Apple
/// Music styles titles differently from LRCLIB's catalog (support matrix).
/// A leading parenthetical is part of the name ("(G)I-DLE" tracks etc.) —
/// only trailing ones are stripped.
fn norm_title(title: &str) -> String {
    let mut s = title.to_string();
    if let Some(i) = s.find('(') {
        if i > 0 {
            s.truncate(i);
        }
    }
    // Searched in `s` itself, ASCII case only: an index into the lowercased
    // copy isn't an index into `s` when an earlier letter changes length
    // (İ lowercases to two characters), and truncate panics off a
    // character boundary.
    let feat = s
        .as_bytes()
        .windows(5)
        .position(|w| w.eq_ignore_ascii_case(b"feat."));
    if let Some(i) = feat {
        if i > 0 {
            s.truncate(i);
        }
    }
    s.trim().to_string()
}

fn classify(
    result: Result<ureq::Response, ureq::Error>,
) -> Result<Option<ureq::Response>, Offline> {
    match result {
        Ok(resp) => Ok(Some(resp)),
        // LRCLIB is struggling or throttling, not answering "no such
        // song": a served miss is remembered for the session, and an outage
        // remembered that way left every song played during it without
        // lyrics until a restart.
        Err(ureq::Error::Status(code, _)) if code == 408 || code == 429 || code >= 500 => {
            Err(Offline)
        }
        Err(ureq::Error::Status(_, _)) => Ok(None), // served error (404 etc) — try fallbacks
        Err(_) => Err(Offline),
    }
}

fn get_exact(
    artist: &str,
    title: &str,
    album: &str,
    duration_s: i64,
) -> Result<Option<LrclibRecord>, Offline> {
    let mut req = ureq::get("https://lrclib.net/api/get")
        .set("User-Agent", UA)
        .timeout(TIMEOUT)
        .query("artist_name", artist)
        .query("track_name", title)
        .query("duration", &duration_s.to_string());
    if !album.is_empty() {
        req = req.query("album_name", album);
    }
    Ok(classify(req.call())?.and_then(|r| json_capped::<LrclibRecord>(r, JSON_CAP).ok()))
}

fn search(artist: &str, title: &str, duration_s: i64) -> Result<Option<LrclibRecord>, Offline> {
    let resp = match classify(
        ureq::get("https://lrclib.net/api/search")
            .set("User-Agent", UA)
            .timeout(TIMEOUT)
            .query("artist_name", artist)
            .query("track_name", title)
            .call(),
    )? {
        Some(r) => r,
        None => return Ok(None),
    };
    let Ok(records) = json_capped::<Vec<LrclibRecord>>(resp, JSON_CAP) else {
        return Ok(None);
    };
    Ok(pick(records, duration_s))
}

/// Choose the best record at matching duration: original-script synced, then
/// any synced, then anything. Script preference stays BELOW synced-ness — a
/// hangul plain-only record must never beat a romanized synced one, karaoke
/// is the point of the view.
fn pick(records: Vec<LrclibRecord>, duration_s: i64) -> Option<LrclibRecord> {
    let close = |r: &LrclibRecord| {
        r.duration
            .map(|d| (d - duration_s as f64).abs() <= DURATION_TOLERANCE_S)
            .unwrap_or(false)
    };
    let idx = records
        .iter()
        .position(|r| close(r) && r.has_synced() && r.has_original_script())
        .or_else(|| records.iter().position(|r| close(r) && r.has_synced()))
        .or_else(|| records.iter().position(close));
    idx.and_then(|i| records.into_iter().nth(i))
}

/// Keep the cache bounded: evict oldest files past CACHE_MAX_FILES.
fn evict_old(cache_dir: &Path) {
    let Ok(entries) = std::fs::read_dir(cache_dir) else {
        return;
    };
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = entries
        .filter_map(|e| {
            let e = e.ok()?;
            let meta = e.metadata().ok()?;
            Some((meta.modified().ok()?, e.path()))
        })
        .collect();
    if files.len() <= CACHE_MAX_FILES {
        return;
    }
    files.sort_by_key(|(t, _)| *t);
    let excess = files.len().saturating_sub(CACHE_MAX_FILES);
    for (_, path) in files.into_iter().take(excess) {
        let _ = std::fs::remove_file(path);
    }
}

/// Cap on concurrent LRCLIB HTTP fetches. Same-key callers join; a new key
/// at cap replaces the single not-yet-started waiter (newest wins). Running
/// ureq calls cannot be cancelled and still write the disk cache.
const NETWORK_CAP: usize = 2;

enum Phase {
    Waiting,
    Running,
    Done(Lyrics),
    Evicted,
}

struct Slot {
    phase: Mutex<Phase>,
    cv: Condvar,
}

enum Enter {
    Start(Arc<Slot>),
    Join(Arc<Slot>),
    Park(Arc<Slot>),
}

/// Process-wide in-flight network fetches, keyed by cache key.
///
/// Join waits on the slot condvar, not the registry mutex. `enter` /
/// `release` / `evict` take the registry lock, touch a slot, and drop the
/// registry lock before any wait or ureq call, so the owner can always
/// publish. Waiters therefore cannot deadlock.
struct FetchRegistry {
    inner: Mutex<Inner>,
    #[cfg(test)]
    joins: std::sync::atomic::AtomicUsize,
}

struct Inner {
    running: HashMap<String, Arc<Slot>>,
    /// At most one not-yet-started key. A newer key displaces it.
    waiting: Option<(String, Arc<Slot>)>,
}

impl Slot {
    fn new(phase: Phase) -> Arc<Self> {
        Arc::new(Self {
            phase: Mutex::new(phase),
            cv: Condvar::new(),
        })
    }

    fn lock_phase(&self) -> std::sync::MutexGuard<'_, Phase> {
        self.phase
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn publish(&self, lyrics: Lyrics) {
        let mut g = self.lock_phase();
        *g = Phase::Done(lyrics);
        self.cv.notify_all();
    }

    fn evict(&self) {
        let mut g = self.lock_phase();
        *g = Phase::Evicted;
        self.cv.notify_all();
    }

    fn promote(&self) {
        let mut g = self.lock_phase();
        if matches!(*g, Phase::Waiting) {
            *g = Phase::Running;
        }
        self.cv.notify_all();
    }

    fn wait_done(&self) -> Lyrics {
        let mut g = self.lock_phase();
        loop {
            let done = match &*g {
                Phase::Done(lyrics) => Some(lyrics.clone()),
                Phase::Evicted => Some(Lyrics::default()),
                Phase::Waiting | Phase::Running => None,
            };
            if let Some(lyrics) = done {
                return lyrics;
            }
            g = self
                .cv
                .wait(g)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }

    fn wait_run_or_evict(&self) -> bool {
        let mut g = self.lock_phase();
        loop {
            let resume = match &*g {
                Phase::Waiting => None,
                Phase::Evicted => Some(false),
                Phase::Running | Phase::Done(_) => Some(true),
            };
            if let Some(run) = resume {
                return run;
            }
            g = self
                .cv
                .wait(g)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }
}

impl FetchRegistry {
    fn new() -> Self {
        Self {
            inner: Mutex::new(Inner {
                running: HashMap::new(),
                waiting: None,
            }),
            #[cfg(test)]
            joins: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn run(&self, key: String, work: impl FnOnce() -> Lyrics) -> Lyrics {
        match self.enter(key.clone()) {
            Enter::Start(slot) => self.drive(key, slot, work),
            Enter::Join(slot) => slot.wait_done(),
            Enter::Park(slot) => {
                if !slot.wait_run_or_evict() {
                    return Lyrics::default();
                }
                {
                    let g = slot.lock_phase();
                    match &*g {
                        Phase::Done(lyrics) => return lyrics.clone(),
                        Phase::Evicted | Phase::Waiting => return Lyrics::default(),
                        Phase::Running => {}
                    }
                }
                self.drive(key, slot, work)
            }
        }
    }

    fn enter(&self, key: String) -> Enter {
        let mut inner = self.lock();
        if let Some(slot) = inner.running.get(&key) {
            let slot = Arc::clone(slot);
            drop(inner);
            #[cfg(test)]
            self.joins.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            return Enter::Join(slot);
        }
        if let Some((wait_key, slot)) = inner.waiting.as_ref() {
            if wait_key == &key {
                let slot = Arc::clone(slot);
                drop(inner);
                #[cfg(test)]
                self.joins.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                return Enter::Join(slot);
            }
        }
        if inner.running.len() < NETWORK_CAP {
            let slot = Slot::new(Phase::Running);
            inner.running.insert(key, Arc::clone(&slot));
            log::info!("lyrics network start ({} in flight)", inner.running.len());
            return Enter::Start(slot);
        }
        if let Some((wait_key, slot)) = inner.waiting.take() {
            log::info!("lyrics drop waiter {wait_key}, newest wins");
            slot.evict();
        }
        let slot = Slot::new(Phase::Waiting);
        inner.waiting = Some((key, Arc::clone(&slot)));
        Enter::Park(slot)
    }

    fn drive(&self, key: String, slot: Arc<Slot>, work: impl FnOnce() -> Lyrics) -> Lyrics {
        let guard = DriveGuard {
            reg: self,
            key,
            slot,
            done: false,
        };
        let lyrics = work();
        guard.finish(lyrics.clone());
        lyrics
    }

    fn release(&self, key: &str, slot: &Arc<Slot>) {
        let mut inner = self.lock();
        if inner
            .running
            .get(key)
            .is_some_and(|held| Arc::ptr_eq(held, slot))
        {
            inner.running.remove(key);
        }
        if let Some((wait_key, wait_slot)) = inner.waiting.take() {
            wait_slot.promote();
            inner.running.insert(wait_key, Arc::clone(&wait_slot));
            log::info!("lyrics network start ({} in flight)", inner.running.len());
        }
    }

    #[cfg(test)]
    fn running_len(&self) -> usize {
        self.lock().running.len()
    }

    #[cfg(test)]
    fn waiter_key(&self) -> Option<String> {
        self.lock().waiting.as_ref().map(|(k, _)| k.clone())
    }

    #[cfg(test)]
    fn is_empty(&self) -> bool {
        let inner = self.lock();
        inner.running.is_empty() && inner.waiting.is_none()
    }

    #[cfg(test)]
    fn join_count(&self) -> usize {
        self.joins.load(std::sync::atomic::Ordering::SeqCst)
    }
}

struct DriveGuard<'a> {
    reg: &'a FetchRegistry,
    key: String,
    slot: Arc<Slot>,
    done: bool,
}

impl DriveGuard<'_> {
    fn finish(mut self, lyrics: Lyrics) {
        self.slot.publish(lyrics);
        self.reg.release(&self.key, &self.slot);
        self.done = true;
    }
}

impl Drop for DriveGuard<'_> {
    fn drop(&mut self) {
        if !self.done {
            self.slot.publish(Lyrics::default());
            self.reg.release(&self.key, &self.slot);
        }
    }
}

/// The lookup order over LRCLIB's three answers. Hit precedence: exact >
/// raw-title search > normalized-title search, with two carve-outs:
///
/// - A Latin-only TIMED exact hit gives the search `UPGRADE_GRACE` to offer an
///   original-script candidate. The search has had the exact call's whole
///   latency as a head start (it runs concurrently), so under LRCLIB's normal
///   <1s answers the window never actually elapses. Apple Music's exact call
///   almost always 404s on its "- Single"/"- EP" album suffix, so the search
///   is on the common path and overlapping them turns a miss-then-hit from a
///   SUM of two slow calls into a MAX.
/// - An UNTIMED exact hit (plain lyrics only) never wins over a timed search
///   hit. Palette only shows timed lyrics, so a plain-only exact match is as
///   good as a miss on screen. LRCLIB often holds a newer plain-only upload
///   under the player's exact album name next to an older timed one under a
///   slightly different album ("Unspecial - The 4th Album" vs "Unspecial"),
///   and the exact one used to win, hiding the timed lyrics for good.
///
/// `raw(Some(t))` waits up to `t` for the raw search (None = still running);
/// `raw(None)` waits in full. `norm` is the normalized-title search, when it
/// differs from the raw title; it runs only when nothing timed turned up and
/// both earlier calls were SERVED (an Offline one caps the degraded-network
/// bail at one timeout window instead of chaining a third 15s attempt).
///
/// A transport failure on any attempt, with nothing timed found, means we
/// can't conclude the track has no timed lyrics: Offline, so nothing is cached
/// or remembered as a miss. Only all-served answers settle on plain or none.
fn lookup(
    exact: impl FnOnce() -> Result<Option<LrclibRecord>, Offline>,
    raw: impl FnOnce(Option<Duration>) -> Option<Result<Option<LrclibRecord>, Offline>>,
    norm: Option<impl FnOnce() -> Result<Option<LrclibRecord>, Offline>>,
) -> Result<Option<LrclibRecord>, Offline> {
    let exact = exact();
    let exact_offline = exact.is_err();
    let mut untimed = None;
    match exact {
        Ok(Some(r)) if r.has_synced() => {
            if r.has_original_script() {
                return Ok(Some(r)); // the search worker detaches, its result unused
            }
            if let Some(Ok(Some(s))) = raw(Some(UPGRADE_GRACE)) {
                if s.has_synced() && s.has_original_script() {
                    return Ok(Some(s));
                }
            }
            return Ok(Some(r));
        }
        Ok(Some(r)) if !r.is_empty_record() => untimed = Some(r),
        _ => {}
    }

    // No timed exact hit; the search result now matters. Wait for it in full
    // (it has been running alongside the exact call the whole time).
    let raw = raw(None).unwrap_or(Err(Offline));
    let raw_offline = raw.is_err();
    if let Ok(Some(r)) = raw {
        if r.has_synced() {
            return Ok(Some(r));
        }
        if !r.is_empty_record() {
            untimed.get_or_insert(r);
        }
    }

    let mut norm_offline = false;
    if let (false, false, Some(norm)) = (exact_offline, raw_offline, norm) {
        match norm() {
            Ok(Some(r)) if r.has_synced() => return Ok(Some(r)),
            Ok(Some(r)) if !r.is_empty_record() => {
                untimed.get_or_insert(r);
            }
            Ok(_) => {}
            Err(Offline) => norm_offline = true,
        }
    }

    if exact_offline || raw_offline || norm_offline {
        Err(Offline)
    } else {
        Ok(untimed)
    }
}

fn network_registry() -> &'static FetchRegistry {
    static REG: OnceLock<FetchRegistry> = OnceLock::new();
    REG.get_or_init(FetchRegistry::new)
}

pub fn fetch(cache_dir: &Path, artist: &str, title: &str, album: &str, duration_ms: i64) -> Lyrics {
    if artist.is_empty() && title.is_empty() {
        return Lyrics::default();
    }
    // Round (not truncate) — players report ms jitter around second boundaries.
    let duration_s = (duration_ms + 500) / 1000;
    let key = key_for(artist, title, album, duration_s);

    let cache_file: PathBuf = cache_dir.join(format!("{key}.json"));
    // A cached plain-only answer shows nothing (only timed lyrics display),
    // and LRCLIB keeps gaining timed uploads, so it gets one fresh look per
    // launch before being served again. Older builds also cached a plain
    // exact match over a timed search hit; this heals those.
    let mut untimed_cache = None;
    if let Ok(raw) = std::fs::read_to_string(&cache_file) {
        if let Ok(cached) = serde_json::from_str::<Lyrics>(&raw) {
            if cached.synced.is_some() || !first_recheck(&key) {
                touch(&cache_file);
                return cached;
            }
            untimed_cache = Some(cached);
        }
    }
    let key_owned = key.clone();
    let lyrics = fetch_uncached(
        cache_dir,
        &cache_file,
        key,
        (artist, title, album),
        duration_s,
    );
    match untimed_cache {
        // The fresh look found nothing timed: keep serving the plain answer
        // (a different plain upload may have replaced the file; neither
        // displays). No verdict at all (LRCLIB unreachable, or the look gave
        // way to a newer song's under NETWORK_CAP) hands the look back, so a
        // later play this launch tries again.
        Some(cached) if lyrics.synced.is_none() => {
            let no_verdict =
                lyrics.offline || (lyrics.is_empty() && !session_misses_contains(&key_owned));
            if no_verdict {
                rechecked().remove(&key_owned);
            }
            cached
        }
        _ => lyrics,
    }
}

fn session_misses_contains(key: &str) -> bool {
    session_misses()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .contains(key)
}

fn rechecked() -> std::sync::MutexGuard<'static, HashSet<String>> {
    static SEEN: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    SEEN.get_or_init(|| Mutex::new(HashSet::new()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// True the first time this launch asks about `key`.
fn first_recheck(key: &str) -> bool {
    rechecked().insert(key.to_string())
}

/// Mark a cache file as used, so the oldest-first eviction drops the songs
/// that stopped being played rather than the ones played most. Eviction used
/// to go by when a file was WRITTEN, so a favourite was dropped and looked up
/// again every CACHE_MAX_FILES new songs, and each fresh look could land on a
/// different LRCLIB upload than the one that had been showing. At most once
/// a day per file: the sync library's memo watches this file's modified time
/// (sync_library.rs `Stamp`) and re-reads a song whose time moved.
fn touch(path: &Path) {
    const EVERY: Duration = Duration::from_secs(24 * 3600);
    let now = std::time::SystemTime::now();
    let fresh = std::fs::metadata(path)
        .and_then(|m| m.modified())
        .is_ok_and(|t| now.duration_since(t).is_ok_and(|age| age < EVERY));
    if fresh {
        return;
    }
    if let Ok(f) = std::fs::File::options().write(true).open(path) {
        let _ = f.set_modified(now);
    }
}

fn fetch_uncached(
    cache_dir: &Path,
    cache_file: &Path,
    key: String,
    (artist, title, album): (&str, &str, &str),
    duration_s: i64,
) -> Lyrics {
    // Aged out of this cache, but a saved karaoke sync was learned on it:
    // the same text again, not a fresh LRCLIB pick that could differ.
    if let Some(synced) = cache_dir
        .parent()
        .and_then(|root| crate::karaoke::saved_source(root, &key))
    {
        let lyrics = Lyrics {
            synced: Some(synced),
            ..Lyrics::default()
        };
        if let Ok(json) = serde_json::to_string(&lyrics) {
            if std::fs::create_dir_all(cache_dir).is_ok() {
                let _ = std::fs::write(cache_file, json);
                evict_old(cache_dir);
            }
        }
        return lyrics;
    }
    {
        let misses = session_misses()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if misses.contains(&key) {
            return Lyrics::default();
        }
    }

    network_registry().run(key.clone(), || {
        // Start the raw-title /api/search CONCURRENTLY with the exact lookup
        // (see `lookup` for why). The result travels over a channel so the
        // grace wait can time out; a panicked worker drops its sender and
        // reads as Offline, never a false miss.
        let (tx, rx) = std::sync::mpsc::channel();
        let (artist_owned, title_owned) = (artist.to_string(), title.to_string());
        std::thread::spawn(move || {
            let _ = tx.send(search(&artist_owned, &title_owned, duration_s));
        });
        let norm = norm_title(title);
        let record = lookup(
            || get_exact(artist, title, album, duration_s),
            |grace| match grace {
                Some(wait) => rx.recv_timeout(wait).ok(),
                None => Some(rx.recv().unwrap_or(Err(Offline))),
            },
            (!norm.is_empty() && norm != title).then_some(|| search(artist, &norm, duration_s)),
        );
        let record = match record {
            Ok(r) => r,
            // A transport failure is NOT a "no lyrics" verdict — flag it so the
            // caption can say "unavailable — offline" instead of "No synced
            // lyrics", and (as before) don't record a session miss.
            Err(Offline) => return Lyrics::offline(),
        };

        let lyrics = record.map(LrclibRecord::into_lyrics).unwrap_or_default();
        if lyrics.is_empty() {
            session_misses()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(key);
        } else {
            match std::fs::create_dir_all(cache_dir) {
                Ok(()) => {
                    if let Ok(json) = serde_json::to_string(&lyrics) {
                        let _ = std::fs::write(cache_file, json);
                    }
                    evict_old(cache_dir);
                }
                Err(e) => log::warn!("lyrics cache dir unavailable ({e}) — running uncached"),
            }
        }
        lyrics
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(synced: Option<&str>, plain: Option<&str>, duration: f64) -> LrclibRecord {
        LrclibRecord {
            synced_lyrics: synced.map(str::to_string),
            plain_lyrics: plain.map(str::to_string),
            duration: Some(duration),
        }
    }

    const HANGUL: &str = "[00:12.00] 제대로 건드린 호기심의 끈\n[00:15.00] 깟다킨";
    const ROMAJI: &str = "[00:12.00] jedaero geondeun hogisimui kkeun\n[00:15.00] kkattakin";

    #[test]
    fn original_script_detection() {
        assert!(rec(Some(HANGUL), None, 166.0).has_original_script());
        assert!(!rec(Some(ROMAJI), None, 166.0).has_original_script());
        // Accented Latin is NOT "original script" — no false positive.
        assert!(
            !rec(Some("[00:01.00] Soñar más allá, corazón"), None, 166.0).has_original_script()
        );
        // Plain-only hangul doesn't count: the preference rides synced text.
        assert!(!rec(None, Some(HANGUL), 166.0).has_original_script());
    }

    #[test]
    fn pick_prefers_original_script_within_duration() {
        // The measured KNOW ABOUT ME shape: romanized entries sort first,
        // hangul entries exist further down at close-enough durations.
        let records = vec![
            rec(Some(ROMAJI), None, 166.0),
            rec(Some(ROMAJI), None, 166.0),
            rec(Some(HANGUL), None, 174.0), // hangul but outside ±4s — must NOT win
            rec(Some(HANGUL), None, 165.76),
        ];
        let got = pick(records, 165).unwrap();
        assert_eq!(got.duration, Some(165.76));
        assert!(got.has_original_script());
    }

    #[test]
    fn pick_falls_back_to_synced_then_any() {
        // No original-script candidate: first duration-close synced wins,
        // exactly the old behavior.
        let records = vec![
            rec(None, Some("plain only"), 166.0),
            rec(Some(ROMAJI), None, 166.0),
        ];
        assert!(pick(records, 166).unwrap().has_synced());
        // No synced at all: any duration-close record.
        let records = vec![rec(None, Some("plain only"), 166.0)];
        assert!(pick(records, 166).is_some());
        // Nothing within tolerance: miss.
        let records = vec![rec(Some(HANGUL), None, 200.0)];
        assert!(pick(records, 166).is_none());
    }

    #[test]
    fn norm_title_strips_trailing_parenthetical_only() {
        assert_eq!(norm_title("Dive (feat. someone)"), "Dive");
        assert_eq!(norm_title("(G)I-DLE song"), "(G)I-DLE song");
    }

    #[test]
    fn norm_title_cuts_feat_after_letters_that_lowercase_longer() {
        // İ is two bytes and lowercases to three: an index found in the
        // lowercased copy landed inside "ı" here and truncate panicked.
        assert_eq!(norm_title("İİİ ı FEAT. someone"), "İİİ ı");
        assert_eq!(norm_title("Song Feat. someone"), "Song");
        assert_eq!(
            norm_title("feat. is the whole title"),
            "feat. is the whole title"
        );
    }

    #[test]
    fn a_struggling_server_is_not_a_miss() {
        let status = |code| ureq::Error::Status(code, ureq::Response::new(code, "", "").unwrap());
        for code in [408, 429, 500, 502, 503] {
            assert!(classify(Err(status(code))).is_err(), "{code}");
        }
        for code in [400, 404] {
            assert!(matches!(classify(Err(status(code))), Ok(None)), "{code}");
        }
    }

    /// Live-network check against the track that motivated the script
    /// preference (LRCLIB leads with romanized entries for it). Run with
    /// `cargo test lyrics -- --ignored`.
    #[test]
    #[ignore]
    fn live_know_about_me_returns_hangul() {
        let dir = std::env::temp_dir().join("pulse-lyrics-test");
        let _ = std::fs::remove_dir_all(&dir);
        let got = fetch(&dir, "NMIXX", "KNOW ABOUT ME", "", 165_000);
        let synced = got.synced.expect("expected synced lyrics");
        let hangul = synced
            .chars()
            .filter(|&c| matches!(u32::from(c), 0xAC00..=0xD7A3))
            .count();
        assert!(
            hangul > 100,
            "expected hangul lyrics, got: {}",
            &synced[..synced.len().min(200)]
        );
    }

    #[test]
    fn ipc_payload_omits_plain() {
        let json = serde_json::to_string(&LyricsOut::from(Lyrics {
            synced: Some("s".into()),
            plain: Some("p".into()),
            offline: false,
        }))
        .unwrap();
        assert!(!json.contains("plain"));
        assert!(json.contains("synced"));
    }

    #[test]
    fn disk_cache_still_writes_plain() {
        let json = serde_json::to_string(&Lyrics {
            synced: Some("s".into()),
            plain: Some("p".into()),
            offline: false,
        })
        .unwrap();
        assert!(json.contains("\"plain\""));
    }

    fn tag(s: &str) -> Lyrics {
        Lyrics {
            synced: Some(s.to_string()),
            plain: None,
            offline: false,
        }
    }

    fn wait_until(pred: impl Fn() -> bool) {
        let start = std::time::Instant::now();
        while !pred() {
            assert!(
                start.elapsed() < Duration::from_secs(2),
                "timed out waiting for registry state"
            );
            std::thread::yield_now();
        }
    }

    #[test]
    fn same_key_joins_one_network_fetch() {
        let reg = FetchRegistry::new();
        let hits = std::sync::atomic::AtomicUsize::new(0);
        let hold = std::sync::Barrier::new(2);
        std::thread::scope(|s| {
            let first = s.spawn(|| {
                reg.run("k".into(), || {
                    hits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    hold.wait();
                    tag("a")
                })
            });
            wait_until(|| hits.load(std::sync::atomic::Ordering::SeqCst) == 1);
            let second = s.spawn(|| {
                reg.run("k".into(), || {
                    hits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    tag("b")
                })
            });
            wait_until(|| reg.join_count() == 1);
            hold.wait();
            let a = first.join().unwrap();
            let b = second.join().unwrap();
            assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1);
            assert_eq!(a.synced.as_deref(), Some("a"));
            assert_eq!(b.synced.as_deref(), Some("a"));
        });
        assert!(reg.is_empty());
    }

    #[test]
    fn cap_displaces_oldest_waiter_newest_runs() {
        let reg = FetchRegistry::new();
        let started: Mutex<Vec<String>> = Mutex::new(Vec::new());
        let in_work = std::sync::atomic::AtomicUsize::new(0);
        let max = std::sync::atomic::AtomicUsize::new(0);
        let hold = std::sync::Barrier::new(3);

        let mark = |key: &str| {
            started
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(key.to_string());
            let n = in_work.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            max.fetch_max(n, std::sync::atomic::Ordering::SeqCst);
        };
        let unmark = || {
            in_work.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        };

        std::thread::scope(|s| {
            s.spawn(|| {
                reg.run("1".into(), || {
                    mark("1");
                    hold.wait();
                    unmark();
                    tag("1")
                })
            });
            s.spawn(|| {
                reg.run("2".into(), || {
                    mark("2");
                    hold.wait();
                    unmark();
                    tag("2")
                })
            });
            wait_until(|| in_work.load(std::sync::atomic::Ordering::SeqCst) == 2);
            let t3 = s.spawn(|| {
                reg.run("3".into(), || {
                    mark("3");
                    unmark();
                    tag("3")
                })
            });
            wait_until(|| reg.waiter_key().as_deref() == Some("3"));
            let t4 = s.spawn(|| {
                reg.run("4".into(), || {
                    mark("4");
                    unmark();
                    tag("4")
                })
            });
            wait_until(|| reg.waiter_key().as_deref() == Some("4"));
            let t5 = s.spawn(|| {
                reg.run("5".into(), || {
                    mark("5");
                    unmark();
                    tag("5")
                })
            });
            wait_until(|| reg.waiter_key().as_deref() == Some("5"));
            hold.wait();
            assert!(t3.join().unwrap().is_empty());
            assert!(t4.join().unwrap().is_empty());
            assert_eq!(t5.join().unwrap().synced.as_deref(), Some("5"));
        });
        let got = started
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        assert!(got.contains(&"1".into()));
        assert!(got.contains(&"2".into()));
        assert!(got.contains(&"5".into()));
        assert!(!got.contains(&"3".into()));
        assert!(!got.contains(&"4".into()));
        assert!(max.load(std::sync::atomic::Ordering::SeqCst) <= 2);
        assert!(reg.is_empty());
    }

    #[test]
    fn completed_fetch_clears_registry_slot() {
        let reg = FetchRegistry::new();
        assert_eq!(
            reg.run("k".into(), || tag("x")).synced.as_deref(),
            Some("x")
        );
        assert!(reg.is_empty());
        assert_eq!(reg.running_len(), 0);
        assert_eq!(reg.waiter_key(), None);
        assert_eq!(
            reg.run("k".into(), || tag("y")).synced.as_deref(),
            Some("y")
        );
        assert!(reg.is_empty());
    }

    // Aged out of the cache with a sync saved: no LRCLIB lookup (the test
    // has no network to give), the sync's own text comes back and is cached.
    #[test]
    fn cache_miss_restores_a_saved_sync_source() {
        let root = std::env::temp_dir().join(format!("pulse-lyrics-pin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let key = key_for_ms("a", "b", "c", 180_000);
        let source = "[00:01.00]one";
        std::fs::create_dir_all(root.join("karaoke")).unwrap();
        std::fs::write(
            root.join("karaoke").join(format!("{key}.json")),
            format!(r#"{{"v":5,"synced":"{source}","words":[{{"t":900,"text":"one"}}]}}"#),
        )
        .unwrap();
        let cache = root.join("lyrics");
        let got = fetch(&cache, "a", "b", "c", 180_000);
        assert_eq!(got.synced.as_deref(), Some(source));
        assert!(!got.offline);
        assert_eq!(
            cached_synced(&cache, "a", "b", "c", 180_000).as_deref(),
            Some(source)
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    type Answer = Result<Option<LrclibRecord>, Offline>;

    /// Runs `lookup` over canned answers: (exact, raw search, norm search).
    fn look(exact: Answer, raw: Answer, norm: Option<Answer>) -> Answer {
        lookup(|| exact, |_| Some(raw), norm.map(|n| move || n))
    }

    fn synced_of(r: Answer) -> Option<String> {
        match r {
            Ok(Some(r)) => r.synced_lyrics,
            _ => None,
        }
    }

    // TAEYEON "Cheers" on Spotify (2026-12-12): the exact album name holds a
    // plain-only upload, the timed one sits under "Unspecial".
    #[test]
    fn plain_exact_match_never_beats_a_timed_search_hit() {
        let got = look(
            Ok(Some(rec(None, Some("plain"), 194.0))),
            Ok(Some(rec(Some("[00:01.00]timed"), None, 194.0))),
            None,
        );
        assert_eq!(synced_of(got).as_deref(), Some("[00:01.00]timed"));
    }

    #[test]
    fn plain_exact_match_still_kept_when_nothing_is_timed() {
        let got = look(
            Ok(Some(rec(None, Some("exact plain"), 148.0))),
            Ok(Some(rec(None, Some("search plain"), 148.0))),
            Some(Ok(None)),
        );
        match got {
            Ok(Some(r)) => assert_eq!(r.plain_lyrics.as_deref(), Some("exact plain")),
            _ => panic!("the plain exact match should be kept"),
        }
    }

    #[test]
    fn normalized_search_can_rescue_a_plain_exact_match() {
        let got = look(
            Ok(Some(rec(None, Some("plain"), 282.0))),
            Ok(None),
            Some(Ok(Some(rec(Some("[00:01.00]norm"), None, 282.0)))),
        );
        assert_eq!(synced_of(got).as_deref(), Some("[00:01.00]norm"));
    }

    // A plain answer with a search that never came back isn't a verdict: it
    // would be cached as plain-only and hide timed lyrics found next time.
    #[test]
    fn plain_exact_match_with_an_unreachable_search_is_offline() {
        let got = look(
            Ok(Some(rec(None, Some("plain"), 148.0))),
            Err(Offline),
            None,
        );
        assert!(got.is_err());
    }

    #[test]
    fn timed_exact_match_keeps_precedence_unless_search_has_original_script() {
        let latin = look(
            Ok(Some(rec(Some(ROMAJI), None, 180.0))),
            Ok(Some(rec(Some("[00:01.00]other latin"), None, 180.0))),
            None,
        );
        assert_eq!(synced_of(latin).as_deref(), Some(ROMAJI));
        let upgraded = look(
            Ok(Some(rec(Some(ROMAJI), None, 180.0))),
            Ok(Some(rec(Some(HANGUL), None, 180.0))),
            None,
        );
        assert_eq!(synced_of(upgraded).as_deref(), Some(HANGUL));
    }

    #[test]
    fn all_served_misses_are_a_miss() {
        assert!(matches!(look(Ok(None), Ok(None), Some(Ok(None))), Ok(None)));
        assert!(look(Ok(None), Ok(None), Some(Err(Offline))).is_err());
    }

    // A plain-only cache entry gets its one fresh look per launch; with a
    // saved sync on the key (no network needed) that look heals it.
    #[test]
    fn cached_plain_answer_is_looked_at_again() {
        let root =
            std::env::temp_dir().join(format!("pulse-lyrics-recheck-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let key = key_for_ms("ra", "rb", "rc", 150_000);
        let cache = root.join("lyrics");
        std::fs::create_dir_all(&cache).unwrap();
        std::fs::write(
            cache.join(format!("{key}.json")),
            r#"{"synced":null,"plain":"p"}"#,
        )
        .unwrap();
        let source = "[00:01.00]one";
        std::fs::create_dir_all(root.join("karaoke")).unwrap();
        std::fs::write(
            root.join("karaoke").join(format!("{key}.json")),
            format!(r#"{{"v":5,"synced":"{source}","words":[{{"t":900,"text":"one"}}]}}"#),
        )
        .unwrap();
        let got = fetch(&cache, "ra", "rb", "rc", 150_000);
        assert_eq!(got.synced.as_deref(), Some(source));
        assert_eq!(
            cached_synced(&cache, "ra", "rb", "rc", 150_000).as_deref(),
            Some(source)
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_cache_hit_counts_as_use_for_eviction() {
        let root = std::env::temp_dir().join(format!("pulse-lyrics-touch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let key = key_for_ms("ta", "tb", "tc", 120_000);
        let file = root.join(format!("{key}.json"));
        std::fs::write(&file, r#"{"synced":"[00:01.00]x","plain":null}"#).unwrap();
        let old = std::time::SystemTime::now() - Duration::from_secs(30 * 24 * 3600);
        std::fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(old)
            .unwrap();
        let got = fetch(&root, "ta", "tb", "tc", 120_000);
        assert_eq!(got.synced.as_deref(), Some("[00:01.00]x"));
        let now = std::fs::metadata(&file).unwrap().modified().unwrap();
        assert!(now > old + Duration::from_secs(24 * 3600));
        let _ = std::fs::remove_dir_all(&root);
    }
}
