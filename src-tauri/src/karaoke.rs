//! Local word-karaoke store, capture, and align.

pub(crate) mod fixes;
mod redecode;
pub(crate) mod research;

use crate::acoustic;
use crate::align::{self, TimeMap, Word};
use crate::lyrics;
use crate::media::NowPlaying;
use crate::separation::Stereo;
use crate::settings::{self, write_atomic};
use crate::spotify;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter, Manager};

#[derive(Clone, Serialize)]
pub struct SyncStatus {
    phase: &'static str,
    detail: &'static str,
}
static SYNC_STATES: OnceLock<Mutex<VecDeque<(String, SyncStatus)>>> = OnceLock::new();
fn sync_states() -> std::sync::MutexGuard<'static, VecDeque<(String, SyncStatus)>> {
    SYNC_STATES
        .get_or_init(|| Mutex::new(VecDeque::new()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}
fn sync_state(key: &str, phase: &'static str, detail: &'static str) {
    update_sync_state(key, phase, detail, true);
}
fn finish_sync_state(key: &str, phase: &'static str, detail: &'static str) {
    update_sync_state(key, phase, detail, false);
}
fn update_sync_state(key: &str, phase: &'static str, detail: &'static str, preserve_worker: bool) {
    let mut states = sync_states();
    // An interrupted replay must not hide a worker already finishing this song.
    if preserve_worker
        && phase == "waiting"
        && states
            .iter()
            .any(|(k, s)| k == key && s.phase == "processing")
    {
        return;
    }
    states.retain(|(k, _)| k != key);
    states.push_back((key.to_string(), SyncStatus { phase, detail }));
    while states.len() > 64 {
        states.pop_front();
    }
}

#[tauri::command]
pub async fn vocal_preview_enabled() -> bool {
    crate::vocal_preview::enabled()
}

pub(crate) fn library_action_applied(key: &str) {
    lock_misses().retain(|(song, _)| song != key);
    declined().take();
    sync_state(
        key,
        "waiting",
        "Saved timing updated. Refreshes learn on the next full listen.",
    );
}

/// Snapshot covers mounts after an event and track switches during alignment.
/// In-memory only; no model, cache I/O, or settings work on this command.
#[tauri::command]
pub async fn karaoke_status(
    artist: String,
    title: String,
    album: String,
    duration_ms: i64,
) -> SyncStatus {
    let key = lyrics::key_for_ms(&artist, &title, &album, duration_ms);
    let recording = lock_rec().as_ref().is_some_and(|r| r.key == key);
    let stored = sync_states()
        .iter()
        .find(|(k, _)| k == &key)
        .map(|(_, s)| s.clone());
    if stored
        .as_ref()
        .is_some_and(|s| matches!(s.phase, "saved" | "processing"))
    {
        return stored.unwrap();
    }
    if recording {
        return SyncStatus {
            phase: "learning",
            detail: "Keep Palette visible and listen through the end.",
        };
    }
    stored.unwrap_or(SyncStatus {
        phase: "waiting",
        detail: "Play from the beginning with Palette visible to learn word timing.",
    })
}

/// Visible-library snapshot; no disk reads or audio copies.
#[derive(Clone, Serialize)]
pub struct ActiveSync {
    key: String,
    title: String,
    artist: String,
    phase: &'static str,
    progress: Option<u8>,
}
static ACTIVE_JOB: Mutex<Option<ActiveSync>> = Mutex::new(None);
fn active_job() -> std::sync::MutexGuard<'static, Option<ActiveSync>> {
    ACTIVE_JOB
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}
fn recording_progress(samples: usize, duration_ms: i64, origin_ms: i64) -> u8 {
    if duration_ms <= origin_ms {
        return 0;
    }
    let total_ms = (duration_ms - origin_ms) as f64;
    ((samples as f64 / TARGET_HZ as f64 * 1000.0 / total_ms * 100.0).clamp(0.0, 100.0)) as u8
}
#[tauri::command]
pub async fn active_syncs() -> Vec<ActiveSync> {
    let mut rows: Vec<_> = active_job().clone().into_iter().collect();
    if let Some(rec) = lock_rec().as_ref() {
        if !rows.iter().any(|row| row.key == rec.key) {
            rows.push(ActiveSync {
                key: rec.key.clone(),
                title: rec.title.clone(),
                artist: rec.artist.clone(),
                phase: "learning",
                progress: Some(recording_progress(
                    rec.samples.len(),
                    rec.duration_ms,
                    rec.origin_ms,
                )),
            });
        }
    }
    for rec in lock_queue().iter() {
        if !rows.iter().any(|row| row.key == rec.key) {
            rows.push(ActiveSync {
                key: rec.key.clone(),
                title: rec.title.clone(),
                artist: rec.artist.clone(),
                phase: "processing",
                progress: None,
            });
        }
    }
    rows
}

/// Saved syncs kept before the oldest written goes. Each is a few listens'
/// work, so this is far above any library in sight: at 500, Thien's PC
/// filled up two weeks after a restore (2026-12-01) and every new sync
/// deleted the one written longest ago, which is the song settled longest
/// ago, the one heard most. 54 of the 436 restored syncs went that way,
/// among them his most-played songs.
/// At about 75 KB a sync this is a few hundred MB at most.
const CACHE_MAX_FILES: usize = 5_000;
/// Word syncs, beside the app's other data (the vocal trial keeps its own).
const KARAOKE_DIR: &str = "karaoke";
pub(crate) const TARGET_HZ: u32 = 16_000;
const MAX_SAMPLES: usize = 16_000 * 60 * 8;
const ARM_NEAR_START_MS: i64 = 8_000;
const PEAK_ABORT: f32 = 1e-3;
const MIN_LINE_COVERAGE: u32 = 30;
/// A partial listen's time map needs this many pairs (10 to 15s of
/// Spotify's), so it is fitted, never projected from one origin.
const PARTIAL_MIN_ANCHORS: usize = 3;
/// A listen that never heard the vocals still decodes. With no voice in
/// the emissions, CTC gives every letter its minimum one or two 20ms
/// frames, so a whole line's highlight races past in well under a second
/// with no rhythm. On 2026-11-04 Spotify's process capture never
/// delivered, the device-mix fallback heard near silence that still
/// cleared PEAK_ABORT, and 21 songs saved timing like that. Across 279
/// saved syncs on Thien's PC, a collapsed song's median line ran 57–87ms
/// per word and every real one ran at least 183ms, fast rap included.
const COLLAPSED_MS_PER_WORD: i64 = 120;
/// Lines with this many spoken words or more are judged...
const COLLAPSE_MIN_WORDS: usize = 3;
/// ...and a song needs this many of them before it is judged at all.
const COLLAPSE_MIN_LINES: usize = 8;
/// v5 binds word times to the exact synced LRC as well as the aligner recipe.
/// Older files lack source identity and must be recorded again.
const STORE_V: u32 = 5;
/// What a v5 file carries beyond its words: 1 per-letter spelling points,
/// 2 digits spelled as said, 3 the review's support per word (the Lyric
/// syncs panel's estimate), 4 that plus the second ear on doubted lines
/// (and, until it was dropped on 2026-12-09, the singer's pitch on held
/// notes, which nothing displayed after 2026-11-10), 5 that plus a second listen on every doubted line (no pass
/// cap, 2026-11-10), 6 that plus windows moved for a song whose stamps run
/// late (`acoustic::late_stamps`), 7 that plus doubted or jammed lines
/// looked for again between their sure neighbours (`acoustic`'s relook).
/// A file below what this install writes
/// (`detail_v`) still displays, and the next full listen relearns it,
/// except a 4 whose doubted lines were all re-heard anyway and a 4 or 5
/// whose stamps don't run late (`detail_settled`) and a 4 to 6 with no
/// line jammed against its window (`jammed_save`).
const SUPPORT_DETAIL_V: u32 = 3;
const VOICE_DETAIL_V: u32 = 4;
const FULL_EAR_DETAIL_V: u32 = 5;
const RECENTRE_DETAIL_V: u32 = 6;
const RELOOK_DETAIL_V: u32 = 7;
fn recipe() -> &'static str {
    if acoustic::assets().is_some() {
        acoustic::RECIPE
    } else {
        align::Stages::RECIPE
    }
}

/// A delivery deficit cannot distinguish buffered audio from missing audio.
/// Above normal packet jitter, discard rather than invent silence.
const GAP_ABORT_MS: u64 = 400;
/// Staleness projection cap: a position stamped longer ago than this is
/// not extrapolated further (the pair is the player's, not the clock's).
const STALE_CAP_MS: i64 = 5_000;
/// Pairs inside the last stretch of a track are not evidence: GSMTC clamps
/// the position at the duration while captured audio keeps flowing, so
/// every completed dump's final anchor sat +86..+471ms off an otherwise
/// ±10ms fit, and on "Who Knows" that pair crossed the seek band and
/// dropped a clean recording (2026-09-04).
const END_GUARD_MS: i64 = 1_500;
/// A seek is called only after this many CONSECUTIVE pairs disagree with
/// the fit — one glitched pair is a glitch; a real scrub keeps reporting
/// the new offset every ~4.5s.
const SEEK_CONFIRM: u8 = 2;
/// settings.json switch for the evidence dump (docs/specs/2026-09-04).
const DUMP_SETTING: &str = "karaokeDump";
const DUMP_DIR: &str = "karaoke-dumps";
/// ~8MB of i16 PCM per four-minute dump; keep the last few only.
const DUMP_MAX: usize = 5;

#[derive(Serialize, Deserialize)]
struct StoreFile {
    v: u32,
    #[serde(default)]
    recipe: String,
    #[serde(default)]
    synced: Option<String>,
    words: Vec<Word>,
    #[serde(default)]
    detail_v: u32,
    /// Listens merged into these words (`merge_listens`); 0 in files saved
    /// before listens added up, which counts as one.
    #[serde(default, skip_serializing_if = "is_zero")]
    listens: u32,
    /// Stamps of lyric lines no listen has heard whole yet: a partial
    /// listen's sync (late start, skip, seek, pause) until later listens
    /// fill them in. Empty in every file a whole listen made.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    unheard: Vec<i64>,
    /// Echora only: its lines that came out rough (`echora::Aligned`).
    /// Such a sync learns again on its next whole listens.
    #[serde(default, skip_serializing_if = "is_zero")]
    rough: u32,
}

/// Unheard lines stamped before this don't keep a song learning: a play
/// from the top starts recording up to 834ms in (95% of 392 plays on
/// Thien's PC, 2026-11-10), so a line stamped in the first second may never
/// be heard whole, and the song would relearn on every play.
const REACHABLE_FROM_MS: i64 = 1_500;

/// Lines no listen has heard, other than ones no play can reach.
fn missing_lines(unheard: &[i64]) -> bool {
    unheard.iter().any(|&t| t >= REACHABLE_FROM_MS)
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// A song with an unsure line is learned again on its next full listens,
/// up to this many in all, and each listen's surer lines are kept. It stops
/// sooner once a listen improves no line. Most listens of the same track
/// decode alike; the ones that don't (a noisy or glitched capture, a time
/// map off by a few frames, a second ear that heard a stretch differently)
/// are what this recovers.
const MAX_LISTENS: u32 = 3;
/// How much surer, in mean log support, a new listen's line must be to
/// replace the saved one: about a fifth more support. Support is saved to
/// two decimals, so two listens that heard a faint word the same can save
/// 0.05 and 0.06 (0.18 apart in log); a smaller margin traded lines, and
/// counted a listen as an improvement, on that rounding alone.
const MERGE_MARGIN: f32 = 0.2;
/// Saved support below this is all the same "barely heard": 0.00 and 0.01
/// are one rounding step and 2.3 apart in log.
const SUPPORT_FLOOR: f32 = 0.05;
/// Words this sure in both listens (under 1% of them are more than 300ms
/// off) measure how far apart the two listens' timelines sit, and a saved
/// line whose words are all this sure is never traded for another listen's...
const REGISTER_SURE: f32 = 0.9;
/// ...and it takes this many to trust the median.
const REGISTER_MIN_WORDS: usize = 12;

#[derive(Serialize, Clone)]
pub struct KaraokeReady {
    pub artist: String,
    pub title: String,
    pub album: String,
    pub duration_ms: i64,
    pub words: Vec<Word>,
}

struct Rec {
    research: Option<u64>,
    /// Echora times this listen (echora.rs), decided when it was armed, so
    /// flipping the Prefs switch mid-song applies from the next song.
    echora: bool,
    library_revision: u64,
    key: String,
    artist: String,
    title: String,
    album: String,
    duration_ms: i64,
    origin_ms: i64,
    rate_in: u32,
    phase: u32,
    acc: f32,
    n: u32,
    samples: Vec<f32>,
    /// Interleaved stereo at `rate_in`, kept only for the separator (the
    /// review's second ear, or the vocal trial). Dropped (not the
    /// recording) if a packet arrives without it.
    stereo: Option<Vec<i16>>,
    peak: f32,
    /// Wall clock at the first delivered block + input frames received
    /// since: the pair that detects a delivery gap (see GAP_ABORT_MS).
    started: Option<Instant>,
    received: u64,
    /// (output sample index, position_ms) from every fresh pair the media
    /// loop saw while recording — the TimeMap's evidence.
    anchors: Vec<(usize, i64)>,
    /// position_at_ms of the last pair consumed (the arming pair counts),
    /// so a beat that merely re-emits the same pair adds nothing.
    last_anchor_at: i64,
    /// Consecutive pairs that disagreed with the fit (see SEEK_CONFIRM).
    seek_strikes: u8,
    /// Some of it came from the whole device's mix (audio.rs), which can
    /// hold voice chat or notifications: its take is not kept (redecode.rs).
    device_mix: bool,
}

enum Anchor {
    Skip,
    Added,
    /// (residual ms, anchors so far, reported position) — logged so a
    /// false positive is diagnosable from the log alone.
    Seek(f64, usize, i64),
}

impl Rec {
    /// A lone unresolved seek strike is unsafe at stop/track change even
    /// though live detection waits for a second pair. Never count it as a miss.
    fn can_finalize(&self) -> bool {
        let pcm_ms = self.samples.len() as i64 * 1000 / TARGET_HZ as i64;
        self.seek_strikes == 0 && listen_enough(pcm_ms, self.origin_ms, self.duration_ms)
    }

    /// Drop everything after the last pair that agreed with the fit: a seek
    /// or a pause happened somewhere after it, and the audio past that
    /// point no longer matches the time map. What is left is a partial
    /// listen (`whole_listen`).
    fn cut_at_last_anchor(&mut self) {
        let keep = self
            .anchors
            .last()
            .map_or(0, |&(idx, _)| idx)
            .min(self.samples.len());
        self.samples.truncate(keep);
        if let Some(stereo) = self.stereo.as_mut() {
            let frames = keep as u64 * self.rate_in as u64 / TARGET_HZ as u64;
            stereo.truncate(frames as usize * 2);
        }
        self.seek_strikes = 0;
    }

    /// Turn a fresh pair into an anchor, or flag a seek. The pair's
    /// staleness (now − position_at_ms) says how many input frames ago the
    /// position was true; that input index maps onto the 16kHz grid.
    fn anchor(&mut self, np: &NowPlaying) -> Anchor {
        if np.position_at_ms <= 0 || np.position_at_ms == self.last_anchor_at || self.rate_in == 0 {
            return Anchor::Skip;
        }
        self.last_anchor_at = np.position_at_ms;
        if self.duration_ms > 0 && np.position_ms >= self.duration_ms - END_GUARD_MS {
            return Anchor::Skip;
        }
        let stale = (unix_ms() - np.position_at_ms).clamp(0, STALE_CAP_MS);
        let idx_in = (self.received as i64 - stale * self.rate_in as i64 / 1000).max(0) as u64;
        let idx = (idx_in * TARGET_HZ as u64 / self.rate_in as u64) as usize;
        if let Some(residual) = seek_residual(&self.anchors, idx, np.position_ms) {
            self.seek_strikes = self.seek_strikes.saturating_add(1);
            if self.seek_strikes >= SEEK_CONFIRM {
                return Anchor::Seek(residual, self.anchors.len(), np.position_ms);
            }
            log::info!(
                "karaoke: pair {}ms sits {:+.0}ms off the fit during {} — waiting for a second",
                np.position_ms,
                residual,
                self.title
            );
            return Anchor::Skip;
        }
        self.seek_strikes = 0;
        self.anchors.push((idx, np.position_ms));
        Anchor::Added
    }
    /// Box-decimate one input frame onto the TARGET_HZ grid.
    #[inline]
    fn push(&mut self, sample: f32) -> bool {
        let s = if sample.is_finite() { sample } else { 0.0 };
        self.peak = self.peak.max(s.abs());
        self.phase = self.phase.saturating_add(TARGET_HZ);
        self.acc += s;
        self.n += 1;
        if self.phase >= self.rate_in {
            self.phase -= self.rate_in;
            if self.samples.len() >= MAX_SAMPLES {
                return false;
            }
            self.samples.push(self.acc / self.n.max(1) as f32);
            self.acc = 0.0;
            self.n = 0;
        }
        true
    }
}

fn unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

static RECORDING: AtomicBool = AtomicBool::new(false);
/// One sync job at a time. Set and cleared only under `lock_queue`, so a
/// listen that finishes as a job ends is either queued for it or starts
/// its own job, never stranded.
static ALIGNING: AtomicBool = AtomicBool::new(false);
/// Listens that finished while another song's sync was running wait here
/// and are aligned in order after it, so a long job (every doubted line
/// re-heard) costs time, not songs. Each holds its recording (about 60 MB
/// for four minutes with stereo kept); past this many, a listen waits for
/// its next play.
const QUEUE_MAX: usize = 2;

fn queue() -> &'static Mutex<VecDeque<Rec>> {
    static S: OnceLock<Mutex<VecDeque<Rec>>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(VecDeque::new()))
}

fn lock_queue() -> std::sync::MutexGuard<'static, VecDeque<Rec>> {
    queue()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn rec_slot() -> &'static Mutex<Option<Rec>> {
    static S: OnceLock<Mutex<Option<Rec>>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(None))
}

fn misses() -> &'static Mutex<HashSet<(String, u64)>> {
    static S: OnceLock<Mutex<HashSet<(String, u64)>>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(HashSet::new()))
}

fn lock_rec() -> std::sync::MutexGuard<'static, Option<Rec>> {
    rec_slot()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn lock_misses() -> std::sync::MutexGuard<'static, HashSet<(String, u64)>> {
    misses()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn karaoke_dir_for(app: &AppHandle, echora: bool) -> Option<PathBuf> {
    app.path().app_data_dir().ok().map(|d| {
        d.join(if echora {
            crate::echora::CACHE_DIR
        } else if crate::vocal_preview::enabled() {
            crate::vocal_preview::CACHE_DIR
        } else {
            KARAOKE_DIR
        })
    })
}

fn lyrics_dir(app: &AppHandle) -> PathBuf {
    app.path()
        .app_data_dir()
        .map(|d| d.join("lyrics"))
        .unwrap_or_else(|_| std::env::temp_dir().join("pulse-lyrics"))
}

pub fn load(
    dir: &Path,
    artist: &str,
    title: &str,
    album: &str,
    duration_ms: i64,
    synced: Option<&str>,
) -> Vec<Word> {
    let key = lyrics::key_for_ms(artist, title, album, duration_ms);
    let words = load_cached(dir, &key, synced, crate::vocal_preview::enabled());
    match dir.parent() {
        Some(root) => fixes::apply(root, &key, synced, words),
        None => words,
    }
}

fn load_cached(dir: &Path, key: &str, synced: Option<&str>, preview_enabled: bool) -> Vec<Word> {
    if dir
        .parent()
        .is_some_and(|root| crate::sync_library::flags(root, key).0)
    {
        return Vec::new();
    }
    if crate::echora::enabled() {
        // Echora: its own sync when it has one, else MMS's.
        if let Some(parent) = dir.parent() {
            let echora = read_file_preserving(
                &parent
                    .join(crate::echora::CACHE_DIR)
                    .join(format!("{key}.json")),
                synced,
            );
            if !echora.is_empty() {
                sync_state(key, "saved", "Echora timing.");
                let mut echora = echora;
                // Mends syncs saved before whole bracketed lines were fitted.
                if let Some(synced) = synced {
                    crate::echora::fit_bracketed(&align::parse_lrc(synced), &mut echora);
                }
                echora.iter_mut().for_each(|w| w.echora = true);
                return echora;
            }
            return read_file_preserving(
                &parent.join(KARAOKE_DIR).join(format!("{key}.json")),
                synced,
            );
        }
    }
    if preview_enabled {
        if let Some(parent) = dir.parent() {
            let preview = read_file(
                &parent
                    .join(crate::vocal_preview::CACHE_DIR)
                    .join(format!("{key}.json")),
                synced,
            );
            if !preview.is_empty() {
                sync_state(key, "saved", "Experimental vocal timing is ready.");
                return preview;
            }
            for dir in crate::vocal_preview::EARLIER_CACHE_DIRS {
                let previous =
                    read_file_preserving(&parent.join(dir).join(format!("{key}.json")), synced);
                if !previous.is_empty() {
                    return previous;
                }
            }
        }
    }
    read_file(&dir.join(format!("{key}.json")), synced)
}

fn read_file(path: &Path, synced: Option<&str>) -> Vec<Word> {
    read_store(path, synced, true).map_or_else(Vec::new, |f| f.words)
}
pub(crate) fn read_file_preserving(path: &Path, synced: Option<&str>) -> Vec<Word> {
    read_store(path, synced, false).map_or_else(Vec::new, |f| f.words)
}

/// A saved sync as the Lyric syncs panel lists it.
pub(crate) struct SavedFile {
    pub words: Vec<Word>,
    /// The next full listen relearns it (an earlier recipe, saved before
    /// the review's support was kept, or an unsure line with listens to
    /// spare). Its words still display.
    pub relearns: bool,
}

/// `read_file_preserving`, plus whether the song will be relearned.
pub(crate) fn read_saved(path: &Path, synced: Option<&str>) -> Option<SavedFile> {
    let file = read_store(path, synced, false)?;
    let relearns = !settled(path, &file);
    Some(SavedFile {
        words: file.words,
        relearns,
    })
}

/// Saved under the current recipe and detail: nothing left to relearn.
fn settled(path: &Path, file: &StoreFile) -> bool {
    if crate::echora::is_cache(path) {
        return echora_settled(file);
    }
    !missing_lines(&file.unheard)
        && file.recipe == crate::vocal_preview::cache_recipe(path, recipe())
        && (crate::acoustic::assets().is_none()
            || (detail_settled(file.detail_v, &file.words, acoustic::second_ear_installed())
                && !(acoustic::second_ear_installed()
                    && jammed_save(file.detail_v, &file.words, file.synced.as_deref()))
                && !wants_another_listen(file.listens, &file.words)))
}

/// An Echora sync is final once it's under the current recipe and either
/// came out clean or has had its listens. Until then each whole listen
/// learns it again, and `commit_echora` keeps whichever is cleaner, so
/// replaying a song can only make it better (Thien, 2026-12-14).
fn echora_settled(file: &StoreFile) -> bool {
    file.recipe == crate::echora::RECIPE
        && (file.rough == 0 || file.listens.max(1) >= crate::echora::MAX_LISTENS)
}

/// An unsure line (a word under `REVIEW_BELOW`) and listens to spare.
fn wants_another_listen(listens: u32, words: &[Word]) -> bool {
    listens.max(1) < MAX_LISTENS
        && words
            .iter()
            .any(|w| w.support.is_some_and(|p| p < acoustic::REVIEW_BELOW))
}

/// How sure the review was of a line as saved: the mean log support of its
/// words (as `LineDecode::score`, but floored at SUPPORT_FLOOR, since the
/// saved figure is rounded), or None for a line it didn't check.
fn line_score(words: &[&Word]) -> Option<f32> {
    let logs: Vec<f32> = words
        .iter()
        .filter_map(|w| w.support)
        .map(|p| p.max(SUPPORT_FLOOR).ln())
        .collect();
    (!logs.is_empty()).then(|| logs.iter().sum::<f32>() / logs.len() as f32)
}

/// Every checked word of the line is sure: nothing a new listen could add
/// is worth moving it for.
fn settled_line(words: &[&Word]) -> bool {
    words
        .iter()
        .filter_map(|w| w.support)
        .all(|p| p >= REGISTER_SURE)
}

/// Words by the stamp of their line, in the order saved.
fn by_line(words: &[Word]) -> BTreeMap<i64, Vec<&Word>> {
    let mut lines: BTreeMap<i64, Vec<&Word>> = BTreeMap::new();
    for w in words {
        if let Some(line_t) = w.line_t {
            lines.entry(line_t).or_default().push(w);
        }
    }
    lines
}

/// How far a new listen's timeline sits from the saved sync's, in ms
/// (new − saved), and the words it was measured on. Each listen has its own
/// time map, fitted to that play's position reports, so two listens can
/// disagree by a constant even where both decodes are right. The median
/// onset difference over words both listens are sure of (same line, same
/// place in it, same text) is that constant. None with too few to tell.
fn listen_offset(saved: &[Word], new: &[Word]) -> Option<(i64, usize)> {
    let (old_lines, new_lines) = (by_line(saved), by_line(new));
    let sure = |w: &Word| w.support.is_some_and(|p| p >= REGISTER_SURE);
    let mut diffs: Vec<i64> = Vec::new();
    for (key, old) in &old_lines {
        let Some(fresh) = new_lines.get(key) else {
            continue;
        };
        if old.len() != fresh.len() {
            continue;
        }
        diffs.extend(
            old.iter()
                .zip(fresh)
                .filter(|(o, n)| o.text == n.text && sure(o) && sure(n))
                .map(|(o, n)| n.t - o.t),
        );
    }
    if diffs.len() < REGISTER_MIN_WORDS {
        return None;
    }
    let n = diffs.len();
    let mid = n / 2;
    Some((*diffs.select_nth_unstable(mid).1, n))
}

/// `words` moved by `by` ms.
fn shifted(words: &[Word], by: i64) -> Vec<Word> {
    words
        .iter()
        .map(|w| {
            let mut w = w.clone();
            w.t += by;
            w.end = w.end.map(|end| end + by);
            for point in &mut w.points {
                point.t += by;
            }
            w
        })
        .collect()
}

/// Two listens of the same lyrics, line by line: the saved line stays unless
/// it has a word short of sure (`settled_line`) and the new listen is surer
/// of the line by MERGE_MARGIN, a line only one listen
/// placed comes from that one, and an unchecked line yields to a checked
/// one. A new line is only taken where line starts stay in order, whichever
/// listen its neighbours come from. Returns the words and how many lines the
/// new listen improved. `new` must already be on `saved`'s timeline: call
/// `combine_listens`, not this.
fn merge_listens(saved: &[Word], new: &[Word]) -> (Vec<Word>, usize) {
    let (old_lines, new_lines) = (by_line(saved), by_line(new));
    let start = |line: &[&Word]| line.iter().map(|w| w.t).min();
    let keys: Vec<i64> = old_lines
        .keys()
        .chain(new_lines.keys())
        .copied()
        .collect::<BTreeSet<i64>>()
        .into_iter()
        .collect();
    let mut out = Vec::with_capacity(new.len());
    let mut improved = 0;
    let mut last_start: Option<i64> = None;
    for (i, key) in keys.iter().enumerate() {
        // (take the new listen's line, and it is an improvement)
        let (mut take_new, mut better) = match (old_lines.get(key), new_lines.get(key)) {
            (Some(old), Some(fresh)) => match (line_score(old), line_score(fresh)) {
                (Some(o), Some(n)) => {
                    let surer = !settled_line(old) && n > o + MERGE_MARGIN;
                    (surer, surer)
                }
                (None, n) => (true, n.is_some()),
                (Some(_), None) => (false, false),
            },
            (None, _) => (true, true),
            (Some(_), None) => (false, false),
        };
        if take_new && old_lines.contains_key(key) {
            // The next line's start in either listen: whichever is kept
            // there, this line still starts before it.
            let next = keys.get(i + 1).and_then(|next| {
                [old_lines.get(next), new_lines.get(next)]
                    .into_iter()
                    .flatten()
                    .filter_map(|line| start(line))
                    .min()
            });
            let begins = start(&new_lines[key]);
            let in_order = begins.is_some_and(|t| {
                last_start.is_none_or(|prev| t > prev) && next.is_none_or(|next| t < next)
            });
            if !in_order {
                (take_new, better) = (false, false);
            }
        }
        improved += usize::from(better);
        let side = if take_new { &new_lines } else { &old_lines };
        let line = &side[key];
        last_start = start(line).or(last_start);
        out.extend(line.iter().map(|w| (*w).clone()));
    }
    // A word without a line has nothing to compare; the new listen's stand.
    out.extend(new.iter().filter(|w| w.line_t.is_none()).cloned());
    (out, improved)
}

/// A new listen folded into the saved sync.
struct Combined {
    words: Vec<Word>,
    /// Lines the new listen improved.
    improved: usize,
    /// (new − saved in ms, sure words it was measured on) where the two
    /// could be lined up.
    offset: Option<(i64, usize)>,
}

/// The one way a listen joins a saved sync: onto the saved timeline first
/// (`listen_offset`), so a line taken from the new listen sits where the
/// lines kept beside it expect, then merged line by line (`merge_listens`).
fn combine_listens(saved: &[Word], new: &[Word]) -> Combined {
    let offset = listen_offset(saved, new);
    let (words, improved) = match offset {
        Some((by, _)) if by != 0 => merge_listens(saved, &shifted(new, -by)),
        _ => merge_listens(saved, new),
    };
    Combined {
        words,
        improved,
        offset,
    }
}

/// A listen as it will be saved.
struct Folded {
    words: Vec<Word>,
    listens: u32,
    /// Lines no listen so far has held whole.
    unheard: Vec<i64>,
    /// (lines improved, offset) when it merged into a saved sync.
    merged: Option<(usize, Option<(i64, usize)>)>,
}

/// Fold a new listen into the saved sync it merges into, if any. A whole
/// listen heard every line except any sung before it started (the end of
/// the song is as far as any listen gets); a partial one also misses lines
/// past where it stopped. A line stays unheard until some listen hears it.
/// A partial listen adds lines but judged only part of the song, so it
/// neither counts as one of the extra listens (`MAX_LISTENS`) nor ends them.
fn fold_listen(
    saved: Option<&StoreFile>,
    words: Vec<Word>,
    partial: bool,
    cut: &acoustic::EdgeCut,
) -> Folded {
    let mut unheard: Vec<i64> = if partial {
        cut.start.iter().chain(&cut.end).copied().collect()
    } else {
        cut.start.clone()
    };
    if let Some(saved) = saved {
        unheard.retain(|t| saved.unheard.contains(t));
    }
    unheard.sort_unstable();
    unheard.dedup();
    let Some(saved) = saved else {
        return Folded {
            words,
            listens: 1,
            unheard,
            merged: None,
        };
    };
    let Combined {
        words,
        improved,
        offset,
    } = combine_listens(&saved.words, &words);
    let before = saved.listens.max(1);
    let listens = if partial {
        before
    } else if improved == 0 {
        // One that improves nothing ends the extra listens.
        before.saturating_add(1).max(MAX_LISTENS)
    } else {
        before.saturating_add(1)
    };
    Folded {
        words,
        listens,
        unheard,
        merged: Some((improved, offset)),
    }
}

/// The saved sync a new listen of the same lyrics merges into: decoded under
/// the same recipe, with the review's support (and the second ear's
/// re-listen, when it is installed), and not deleted in the library.
fn mergeable(root: &Path, path: &Path, key: &str, synced: &str) -> Option<StoreFile> {
    let file = read_store(path, Some(synced), false)?;
    let detail = if acoustic::second_ear_installed() {
        VOICE_DETAIL_V
    } else {
        SUPPORT_DETAIL_V
    };
    (file.recipe == crate::vocal_preview::cache_recipe(path, recipe())
        && file.detail_v >= detail
        // Its lines sit sure at the edge of windows that started too late:
        // the new listen replaces it, or they would outvote the fix.
        && !(acoustic::second_ear_installed() && stuck_late(file.detail_v, &file.words))
        // A jammed line can be sure of its squeezed place, and a sure line
        // is never traded in a merge: the new listen replaces it.
        && !(acoustic::second_ear_installed()
            && jammed_save(file.detail_v, &file.words, file.synced.as_deref()))
        && !crate::sync_library::deleted_locked(root, key))
    .then_some(file)
}

/// Detail enough for this install. Under the old 14-pass cap a 4 could
/// leave doubted lines the second ear never reached; only those songs
/// relearn, not every saved sync.
fn detail_settled(detail_v: u32, words: &[Word], second_ear: bool) -> bool {
    if !second_ear {
        return detail_v >= SUPPORT_DETAIL_V;
    }
    (detail_v >= FULL_EAR_DETAIL_V || (detail_v >= VOICE_DETAIL_V && !unheard_doubt(words)))
        && !stuck_late(detail_v, words)
}

/// Saved before late stamps were handled, and its lines say the stamps
/// run late: learned in windows that began after the singer did.
fn stuck_late(detail_v: u32, words: &[Word]) -> bool {
    if detail_v >= RECENTRE_DETAIL_V {
        return false;
    }
    let mut seen = HashSet::new();
    let offsets = words
        .iter()
        .filter_map(|w| {
            let line_t = w.line_t?;
            // The line's first word, when the review didn't doubt it.
            (seen.insert(line_t) && w.support.is_none_or(|p| p >= acoustic::REVIEW_BELOW))
                .then_some(w.t - line_t)
        })
        .collect();
    acoustic::late_stamps(offsets, acoustic::RECENTRE_MS).is_some()
}

/// Saved before the relook, with a line whose words touch an edge of the
/// window it was decoded in (500 ms before its stamp, 500 ms after the next
/// stamp): squeezed in by a stamp that was off, often sure of it, so neither
/// the review nor the extra listens would ever move it. About 3% of the
/// lines in Thien's newest saves (2026-11-13), most songs one or two.
fn jammed_save(detail_v: u32, words: &[Word], synced: Option<&str>) -> bool {
    if detail_v >= RELOOK_DETAIL_V {
        return false;
    }
    let reach = 500 - acoustic::JAMMED_MS as i64;
    let stamps: Vec<i64> = synced.map_or_else(Vec::new, |lrc| {
        align::parse_lrc(lrc).iter().map(|l| l.t).collect()
    });
    by_line(words).iter().any(|(&line_t, line)| {
        let first = line.first().map(|w| w.t);
        let last = line.iter().filter_map(|w| w.end).max();
        let next = stamps.iter().copied().find(|&t| t > line_t);
        first.is_some_and(|t| t - line_t <= -reach)
            || last
                .zip(next)
                .is_some_and(|(end, next)| end >= next + reach)
    })
}

/// A line the review doubted (a word under `REVIEW_BELOW`) that the second
/// ear never re-heard.
fn unheard_doubt(words: &[Word]) -> bool {
    // line_t -> (doubted, reheard)
    let mut lines: HashMap<i64, (bool, bool)> = HashMap::new();
    for w in words {
        let Some(line_t) = w.line_t else {
            continue;
        };
        let line = lines.entry(line_t).or_default();
        line.0 |= w.support.is_some_and(|p| p < acoustic::REVIEW_BELOW);
        line.1 |= w.reheard;
    }
    lines
        .values()
        .any(|&(doubted, reheard)| doubted && !reheard)
}

fn read_store(path: &Path, synced: Option<&str>, prune: bool) -> Option<StoreFile> {
    // No current source means no usable word cache; keep the file for a
    // later successful lyrics fetch instead of deleting it on a transient miss.
    let synced = synced.filter(|s| !s.trim().is_empty())?;
    let raw = std::fs::read_to_string(path).ok()?;
    let file = serde_json::from_str::<StoreFile>(&raw).ok()?;
    // Only numeric caches need the revised pronunciation targets. Preserve
    // unrelated songs and their already accurate acoustic timings.
    let stale_digits = file.detail_v < 2
        && file
            .words
            .iter()
            .any(|w| w.text.chars().any(|c| c.is_ascii_digit()));
    // Saved in a shape this build can never read again: gone for good.
    if stale_digits || file.v != STORE_V || file.synced.is_none() {
        if prune {
            let _ = std::fs::remove_file(path);
            redecode::forget(path);
        }
        return None;
    }
    // Not usable right now, but kept: the next full listen relearns it in
    // place, and until then the reason may pass. The acoustic model can be
    // missing for a while (a new PC before it was copied over, 2026-11-17,
    // read every saved sync as the wrong recipe), and lyrics fetched again
    // can be a different LRCLIB upload of the same song (RESCENE "Runaway"
    // has three timed uploads, two the same length) or the original one
    // back again.
    let expected = crate::vocal_preview::cache_recipe(path, recipe());
    if (file.recipe != expected && !superseded(&file.recipe, expected))
        || file.synced.as_deref() != Some(synced)
    {
        return None;
    }
    // Saved before the guard in commit_recording existed. Line karaoke
    // beats a racing highlight, and has_file then relearns the song.
    if collapsed(&file.words) {
        if prune {
            let _ = std::fs::remove_file(path);
            redecode::forget(path);
        }
        return None;
    }
    // An empty file is no sync at all.
    (!file.words.is_empty()).then_some(file)
}

/// True when the median judged line spends under COLLAPSED_MS_PER_WORD per
/// spoken word: the aligner found no vocals and packed every word into its
/// minimum frames.
fn collapsed(words: &[Word]) -> bool {
    let mut per_word = judged_lines(words);
    if per_word.len() < COLLAPSE_MIN_LINES {
        return false;
    }
    let mid = per_word.len() / 2;
    *per_word.select_nth_unstable(mid).1 < COLLAPSED_MS_PER_WORD
}

/// Enough judged lines for `collapsed` to say anything. A partial listen
/// must have them: a short one that heard no vocals would slip past it.
fn collapse_judged(words: &[Word]) -> bool {
    judged_lines(words).len() >= COLLAPSE_MIN_LINES
}

/// Per judged line (COLLAPSE_MIN_WORDS spoken words or more), its ms per
/// spoken word.
fn judged_lines(words: &[Word]) -> Vec<i64> {
    // line_t -> (first onset, last end, spoken words)
    let mut lines: HashMap<i64, (i64, i64, usize)> = HashMap::new();
    for w in words {
        let Some(line_t) = w.line_t else {
            continue;
        };
        if !w.text.chars().any(char::is_alphanumeric) {
            continue;
        }
        let end = w.end.unwrap_or(w.t).max(w.t);
        let line = lines.entry(line_t).or_insert((w.t, end, 0));
        line.0 = line.0.min(w.t);
        line.1 = line.1.max(end);
        line.2 += 1;
    }
    lines
        .values()
        .filter(|(_, _, n)| *n >= COLLAPSE_MIN_WORDS)
        .map(|(first, last, n)| (last - first) / *n as i64)
        .collect()
}

/// A song saved under an acoustic recipe the current one replaced keeps its
/// words on screen; `has_file` still reports it missing so the next full
/// listen relearns it.
fn superseded(stored: &str, expected: &str) -> bool {
    (expected == acoustic::RECIPE && acoustic::EARLIER_RECIPES.contains(&stored))
        || (expected == crate::echora::RECIPE && crate::echora::EARLIER_RECIPES.contains(&stored))
}

/// The detail this install writes: a song saved without the second ear
/// says 3 and relearns once the separator arrives.
fn detail_v() -> u32 {
    if acoustic::second_ear_installed() {
        RELOOK_DETAIL_V
    } else {
        SUPPORT_DETAIL_V
    }
}

/// One listen's words, as tests write them.
#[cfg(test)]
fn write_file(dir: &Path, key: &str, synced: &str, words: &[Word]) -> std::io::Result<()> {
    write_listens(dir, key, synced, words, 1, &[])
}

fn write_listens(
    dir: &Path,
    key: &str,
    synced: &str,
    words: &[Word],
    listens: u32,
    unheard: &[i64],
) -> std::io::Result<()> {
    write_store(dir, key, synced, words, listens, unheard, detail_v())
}

/// `write_listens` with the detail its words carry: a re-decode keeps the
/// detail its listens were heard with.
fn write_store(
    dir: &Path,
    key: &str,
    synced: &str,
    words: &[Word],
    listens: u32,
    unheard: &[i64],
    detail_v: u32,
) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let json = serde_json::to_vec(&StoreFile {
        v: STORE_V,
        detail_v,
        recipe: crate::vocal_preview::cache_recipe(&dir.join(format!("{key}.json")), recipe())
            .to_string(),
        synced: Some(synced.to_string()),
        words: words.to_vec(),
        listens,
        unheard: unheard.to_vec(),
        rough: 0,
    })
    .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    write_atomic(&dir.join(format!("{key}.json")), &json)?;
    evict_old(dir);
    Ok(())
}

/// An Echora sync (`commit_echora`): one listen's words, how many listens
/// it has been learned from, and how many of its lines came out rough.
fn write_echora(
    dir: &Path,
    key: &str,
    synced: &str,
    words: &[Word],
    listens: u32,
    rough: u32,
) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let json = serde_json::to_vec(&StoreFile {
        v: STORE_V,
        detail_v: detail_v(),
        recipe: crate::echora::RECIPE.to_string(),
        synced: Some(synced.to_string()),
        words: words.to_vec(),
        listens,
        unheard: Vec::new(),
        rough,
    })
    .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    write_atomic(&dir.join(format!("{key}.json")), &json)?;
    evict_old(dir);
    Ok(())
}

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
        let _ = std::fs::remove_file(&path);
        redecode::forget(&path);
    }
}

/// The timed lyrics a saved sync was learned on, so a song whose lyrics
/// aged out of the lyrics cache gets the same text back instead of whatever
/// LRCLIB serves now: its words are timed to that text, and a different
/// upload would leave them unusable. None when the song has no sync, or the
/// listener deleted it or asked for it to be learned again.
pub(crate) fn saved_source(root: &Path, key: &str) -> Option<String> {
    #[derive(Deserialize)]
    struct Source {
        #[serde(default)]
        synced: Option<String>,
        #[serde(default)]
        words: Vec<serde::de::IgnoredAny>,
    }
    // Echora's syncs pin their lyrics too while it's on.
    let echora = crate::echora::enabled()
        .then(|| {
            root.join(crate::echora::CACHE_DIR)
                .join(format!("{key}.json"))
        })
        .filter(|p| p.is_file());
    let path = echora.unwrap_or_else(|| root.join(KARAOKE_DIR).join(format!("{key}.json")));
    if !path.is_file() {
        return None;
    }
    let (deleted, refresh) = crate::sync_library::flags(root, key);
    if deleted || refresh {
        return None;
    }
    let file: Source = serde_json::from_slice(&std::fs::read(&path).ok()?).ok()?;
    file.synced
        .filter(|s| !s.trim().is_empty() && !file.words.is_empty())
}

fn has_file(dir: &Path, key: &str, synced: Option<&str>) -> bool {
    if dir.parent().is_some_and(|root| {
        let (deleted, refresh) = crate::sync_library::flags(root, key);
        deleted || refresh
    }) {
        return false;
    }
    let path = dir.join(format!("{key}.json"));
    // Old accurate word caches remain readable while the next full listen
    // upgrades acoustic detail or relearns under a newer recipe. Mark the
    // attempt even for non-English songs.
    read_store(&path, synced, true).is_some_and(|file| settled(&path, &file))
}

/// Cache eligibility is stricter than the 55% diagnostic-dump threshold:
/// mapped PCM must reach within END_GUARD_MS of a known track end.
/// Incomplete listens remain retryable, regardless of alignment coverage.
fn cache_complete(pcm_end_ms: i64, duration_ms: i64) -> bool {
    duration_ms > 0 && pcm_end_ms >= duration_ms.saturating_sub(END_GUARD_MS)
}

/// A listen that heard the song from its first seconds to its end. Anything
/// else (a late start, a skip, a cut at a seek or a pause) is a partial
/// listen: it saves only the lines it held whole (`acoustic::EdgeCut`).
fn whole_listen(rec: &Rec, map: &TimeMap) -> bool {
    rec.origin_ms < ARM_NEAR_START_MS
        && cache_complete(map.pos_ms(rec.samples.len()), rec.duration_ms)
}

/// Lines a recording over `from_ms..to_ms` of the song would hold whole
/// with `COLLAPSE_MIN_WORDS` spoken words or more: the lines
/// `collapse_judged` counts, estimated from the lyrics before any audio is
/// decoded (the aligner's own windows can differ by a line at each end).
fn judgeable_lines(lines: &[align::TimedLine], from_ms: i64, to_ms: i64, song_end: i64) -> usize {
    lines
        .iter()
        .enumerate()
        .filter(|(i, line)| {
            let next = lines.get(i + 1).map_or(song_end, |l| l.t);
            let end = (next + 500).min(line.t + 20_000);
            line.t - 250 >= from_ms && end <= to_ms
        })
        .filter(|(_, line)| {
            align::tokenize(&line.text)
                .iter()
                .filter(|t| t.chars().any(char::is_alphanumeric))
                .count()
                >= COLLAPSE_MIN_WORDS
        })
        .count()
}

/// Worth a sync job as a partial listen: the acoustic aligner is installed,
/// the time map is fitted, and the recording holds enough whole lines to
/// prove it heard vocals. Short partial listens end here, before any audio
/// is decoded.
fn partial_worth(rec: &Rec, map: &TimeMap, synced: Option<&str>) -> bool {
    if acoustic::assets().is_none() || rec.anchors.len() < PARTIAL_MIN_ANCHORS {
        return false;
    }
    let Some(synced) = synced else {
        return false;
    };
    let lines = align::parse_lrc(synced);
    let to_ms = map.pos_ms(rec.samples.len());
    judgeable_lines(&lines, map.pos_ms(0), to_ms, rec.duration_ms) >= COLLAPSE_MIN_LINES
}

/// A song a mid-song play should record: no sync yet, or a sync a partial
/// listen can add to (`mergeable`) that still misses lines, and not deleted
/// or waiting on Relearn, which wants a whole listen. Takes the library's
/// lock: never call it holding `sync_library::lock()`.
fn wants_partial(root: &Path, dir: &Path, key: &str, synced: &str) -> bool {
    let (deleted, refresh) = crate::sync_library::flags(root, key);
    if deleted || refresh {
        return false;
    }
    let path = dir.join(format!("{key}.json"));
    match read_store(&path, Some(synced), false) {
        None => true,
        Some(file) => {
            missing_lines(&file.unheard) && {
                let _library = crate::sync_library::lock();
                mergeable(root, &path, key, synced).is_some()
            }
        }
    }
}

/// The track a mid-song play last found nothing to learn in, so later beats
/// of the same play skip the disk reads.
static DECLINED: Mutex<Option<String>> = Mutex::new(None);
fn declined() -> std::sync::MutexGuard<'static, Option<String>> {
    DECLINED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Wall time alone cannot tell delayed buffered delivery from lost audio.
/// Reject either ambiguous case; never synthesize samples to cover a deficit.
fn ambiguous_gap(expected_frames: u64, received_frames: u64, sample_rate: u32) -> bool {
    expected_frames.saturating_sub(received_frames) > sample_rate as u64 * GAP_ABORT_MS / 1000
}

pub(crate) fn listen_enough(pcm_ms: i64, origin_ms: i64, duration_ms: i64) -> bool {
    let covered = pcm_ms.saturating_add(origin_ms);
    if duration_ms <= 0 {
        return pcm_ms >= 30_000;
    }
    let need = (duration_ms * 55 / 100).max(12_000);
    covered >= need
}

fn line_coverage(lines: &[align::TimedLine], words: &[Word]) -> u32 {
    let mut total = 0u32;
    let mut hit = 0u32;
    for line in lines.iter().filter(|line| !line.text.trim().is_empty()) {
        total += 1;
        // A calibrated onset can precede the LRC stamp. Membership is the
        // source line identity, never the word's position in a time window.
        if words.iter().any(|w| w.line_t == Some(line.t)) {
            hit += 1;
        }
    }
    (hit * 100).checked_div(total).unwrap_or(0)
}

// A source handoff invalidates the audio/clock association, even when paused.
fn discard_non_music(np: &NowPlaying, slot: &mut Option<Rec>) -> Option<Rec> {
    if crate::history::music_source(&np.player, &np.media_kind) {
        None
    } else {
        slot.take()
    }
}

pub fn observe(app: &AppHandle, np: &NowPlaying) {
    if !crate::history::music_source(&np.player, &np.media_kind) {
        RECORDING.store(false, Ordering::Relaxed);
        let discarded = discard_non_music(np, &mut lock_rec());
        if let Some(mut rec) = discarded {
            if rec.research.is_some() {
                research::interrupted(
                    &rec,
                    "Playback switched away from the music app. Replay and record again.",
                );
                log::info!(
                    "karaoke: source changed to {} — discarding capture for {}",
                    np.player,
                    rec.title
                );
                sync_state(&rec.key, "waiting", "Playback switched away from the music app. Replay from the beginning to learn timing.");
            } else {
                log::info!(
                    "karaoke: source changed to {} — keeping what {} heard before it",
                    np.player,
                    rec.title
                );
                rec.cut_at_last_anchor();
                try_commit(app, rec);
            }
        }
        return;
    }
    if np.status != "playing" {
        if matches!(np.status.as_str(), "paused" | "stopped") {
            paused(app, np);
        }
        return;
    }
    if np.title.is_empty() && np.artist.is_empty() {
        return;
    }
    if np.duration_ms <= 0 {
        return;
    }
    if spotify::is_remote(app) {
        // Audio moved to a phone/speaker: local capture hears nothing from
        // here on. Finalize whatever was recording instead of leaving it to
        // collect silence until playback comes back local (review).
        RECORDING.store(false, Ordering::Relaxed);
        if let Some(rec) = lock_rec().take() {
            try_commit(app, rec);
        }
        return;
    }
    let key = lyrics::key_for_ms(&np.artist, &np.title, &np.album, np.duration_ms);
    let requested = research::requested(&key);
    let old = {
        let mut slot = lock_rec();
        if matches!(slot.as_ref(), Some(rec) if rec.key == key) {
            // Same track: this beat's pair is evidence for the time map —
            // unless it says the user seeked, which no single-origin or
            // fitted map can absorb. What was heard before the seek is kept
            // as a partial listen (NOT a miss); the next beat may start
            // recording again from where playback is now.
            let mut seeked = None;
            if let Some(rec) = slot.as_mut() {
                if rec.research.is_none() {
                    rec.research = research::begin(&rec.key);
                }
                if let Anchor::Seek(residual, n, pos) = rec.anchor(np) {
                    RECORDING.store(false, Ordering::Relaxed);
                    log::info!(
                        "karaoke: seek during {} — keeping what was heard before it (pair says {}ms, fit predicted {:+.0}ms off it, {} anchors)",
                        rec.title,
                        pos,
                        residual,
                        n
                    );
                    if rec.research.is_some() {
                        sync_state(
                            &rec.key,
                            "waiting",
                            "Seeking interrupted learning. Play from the beginning to try again.",
                        );
                        research::interrupted(
                            rec,
                            "Seeking interrupted the recording. Replay and record again.",
                        );
                        *slot = None;
                    } else {
                        seeked = slot.take();
                    }
                }
            }
            drop(slot);
            if let Some(mut rec) = seeked {
                rec.cut_at_last_anchor();
                try_commit(app, rec);
            }
            return;
        }
        RECORDING.store(false, Ordering::Relaxed);
        slot.take()
    };
    if let Some(rec) = old {
        try_commit(app, rec);
    }
    if !requested
        && sync_states()
            .iter()
            .any(|(k, s)| k == &key && s.phase == "processing")
    {
        return;
    }
    // The raw pair is the player's last push (Spotify ~every 5s, Apple
    // Music floored to whole seconds): project it to now so the origin is
    // the position the first captured sample actually belongs to. The
    // aligner's stamp-anchored offset absorbs what's left.
    let stale = if np.position_at_ms > 0 {
        (unix_ms() - np.position_at_ms).clamp(0, STALE_CAP_MS)
    } else {
        0
    };
    let origin_ms = (np.position_ms + stale).max(0);
    // Past the first seconds, only a song still missing lines records (a
    // partial listen), and only with the acoustic aligner to decode it.
    let late = origin_ms >= ARM_NEAR_START_MS;
    if late
        && (requested
            || acoustic::assets().is_none()
            || declined().as_deref() == Some(key.as_str()))
    {
        return;
    }
    // Only eligible listens need lyrics/cache disk reads.
    let echora = crate::echora::enabled();
    let Some(dir) = karaoke_dir_for(app, echora) else {
        return;
    };
    let Ok(library_revision) = crate::sync_library::generation(dir.parent().unwrap_or(&dir), &key)
    else {
        return;
    };
    if !requested && lock_misses().contains(&(key.clone(), library_revision)) {
        return;
    }
    let synced = lyrics::cached_synced(
        &lyrics_dir(app),
        &np.artist,
        &np.title,
        &np.album,
        np.duration_ms,
    );
    if late {
        let root = dir.parent().unwrap_or(&dir);
        // Echora learns only from whole listens.
        let worth = !echora
            && synced.as_deref().is_some_and(|synced| {
                let lines = align::parse_lrc(synced);
                judgeable_lines(&lines, origin_ms, np.duration_ms, np.duration_ms)
                    >= COLLAPSE_MIN_LINES
                    && wants_partial(root, &dir, &key, synced)
            });
        if !worth {
            *declined() = Some(key);
            return;
        }
    } else if !requested && has_file(&dir, &key, synced.as_deref()) {
        return;
    }
    log::info!(
        "karaoke: recording {} from {} at {}ms; timed lyrics cached={}",
        np.title,
        np.player,
        origin_ms,
        synced.is_some()
    );
    let mut rec = Rec {
        research: None,
        echora,
        library_revision,
        key,
        artist: np.artist.clone(),
        title: np.title.clone(),
        album: np.album.clone(),
        duration_ms: np.duration_ms,
        origin_ms,
        rate_in: 0,
        phase: 0,
        acc: 0.0,
        n: 0,
        samples: Vec::with_capacity(TARGET_HZ as usize * reserve_secs(np.duration_ms)),
        // Reserved like `samples`, so the capture thread never stops to
        // move tens of megabytes mid-song.
        // Echora reads the mono recording only.
        stereo: (crate::vocal_preview::enabled() || (acoustic::second_ear_installed() && !echora))
            .then(|| {
                Vec::with_capacity(
                    crate::loopback::SAMPLE_RATE as usize * 2 * reserve_secs(np.duration_ms),
                )
            }),
        peak: 0.0,
        started: None,
        received: 0,
        anchors: Vec::new(),
        last_anchor_at: np.position_at_ms,
        seek_strikes: 0,
        device_mix: false,
    };
    let mut slot = lock_rec();
    // A cancel/stop command may have landed during the cache reads above.
    if requested {
        rec.research = research::begin(&rec.key);
        if rec.research.is_none() {
            return;
        }
    }
    if slot.is_none() {
        *slot = Some(rec);
        RECORDING.store(true, Ordering::Relaxed);
    }
}

/// Playback paused or stopped: the player's own process sends no audio
/// until it resumes, and the capture's gap check would then drop the whole
/// recording. End it here instead, keeping what was heard (a partial
/// listen), unless it already reached the song's end. Resuming may start a
/// new recording from where playback is.
fn paused(app: &AppHandle, np: &NowPlaying) {
    let key = (np.duration_ms > 0 && !(np.title.is_empty() && np.artist.is_empty()))
        .then(|| lyrics::key_for_ms(&np.artist, &np.title, &np.album, np.duration_ms));
    let rec = {
        let mut slot = lock_rec();
        let ours = slot.as_ref().is_some_and(|rec| {
            rec.research.is_none() && key.as_ref().is_none_or(|k| *k == rec.key)
        });
        if !ours {
            return;
        }
        RECORDING.store(false, Ordering::Relaxed);
        slot.take()
    };
    let Some(mut rec) = rec else {
        return;
    };
    let map = TimeMap::fit(&rec.anchors, TARGET_HZ, rec.origin_ms);
    if !whole_listen(&rec, &map) {
        rec.cut_at_last_anchor();
    }
    log::info!("karaoke: playback {} during {}", np.status, rec.title);
    try_commit(app, rec);
}

pub fn on_capture_stop(app: &AppHandle) {
    RECORDING.store(false, Ordering::Relaxed);
    if let Some(rec) = lock_rec().take() {
        try_commit(app, rec);
    }
}

/// Seconds of audio a recording of a song this long reserves up front: the
/// whole song and a little over, up to the recorder's limit. A flat four
/// minutes made every longer song outgrow its stereo buffer mid-song, and
/// the capture thread stopped to copy about 46 MB.
fn reserve_secs(duration_ms: i64) -> usize {
    ((duration_ms.max(0) / 1000) as usize + 10).min(MAX_SAMPLES / TARGET_HZ as usize)
}

/// Feed one capture block of mono frames, plus the same block as
/// interleaved stereo when the capture path has it. Called from the audio
/// thread; one lock per block (a packet is ~10–20ms of audio), never per
/// sample — the per-sample version took the mutex 48k times a second on the
/// realtime thread.
/// `device_mix`: the block is the whole output device's mix, not the
/// player's own process.
pub fn push_frames(frames: &[f32], stereo: Option<&[f32]>, sample_rate: u32, device_mix: bool) {
    if frames.is_empty() || sample_rate == 0 || !RECORDING.load(Ordering::Relaxed) {
        return;
    }
    let mut slot = rec_slot()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(rec) = slot.as_mut() else {
        return;
    };
    if rec.rate_in == 0 {
        rec.rate_in = sample_rate;
        rec.started = Some(Instant::now());
    } else if rec.rate_in != sample_rate {
        log::info!(
            "karaoke: capture rate changed {}→{} during {} — dropping this recording",
            rec.rate_in,
            sample_rate,
            rec.title
        );
        RECORDING.store(false, Ordering::Relaxed);
        research::interrupted(rec, "The audio format changed. Record again.");
        *slot = None;
        return;
    }
    // Buffered delayed packets and actual missing audio look identical
    // here. Either invalidates this recording, without poisoning retries.
    if let Some(t0) = rec.started {
        let expected = (t0.elapsed().as_secs_f64() * sample_rate as f64) as u64;
        if ambiguous_gap(expected, rec.received, sample_rate) {
            log::info!(
                "karaoke: ambiguous delivery gap during {} — dropping recording",
                rec.title
            );
            RECORDING.store(false, Ordering::Relaxed);
            research::interrupted(
                rec,
                "Audio was interrupted. Record again with Palette visible.",
            );
            *slot = None;
            return;
        }
    }
    for &s in frames {
        if !rec.push(s) {
            log::info!("karaoke: {} ran past MAX_SAMPLES — dropping", rec.title);
            RECORDING.store(false, Ordering::Relaxed);
            research::interrupted(rec, "Recording reached the eight-minute limit.");
            *slot = None;
            return;
        }
    }
    push_stereo(&mut rec.stereo, stereo, frames.len());
    rec.received += frames.len() as u64;
    rec.device_mix |= device_mix;
}

/// Keep the trial's stereo frame-for-frame with the mono recording; a block
/// without matching stereo ends stereo for this recording (mono separation
/// still works), so the two never drift apart.
fn push_stereo(kept: &mut Option<Vec<i16>>, block: Option<&[f32]>, frames: usize) {
    let Some(buf) = kept.as_mut() else {
        return;
    };
    match block {
        Some(block) if block.len() == frames * 2 => {
            buf.extend(block.iter().map(|s| (s.clamp(-1.0, 1.0) * 32767.0) as i16))
        }
        _ => *kept = None,
    }
}

// Writing opt-in diagnostic PCM must not contend with model inference.
static SAVING_EVIDENCE: AtomicBool = AtomicBool::new(false);
struct EvidenceGuard;
impl EvidenceGuard {
    fn acquire() -> Option<Self> {
        (!SAVING_EVIDENCE.swap(true, Ordering::SeqCst)).then(|| Self)
    }
}
impl Drop for EvidenceGuard {
    fn drop(&mut self) {
        SAVING_EVIDENCE.store(false, Ordering::SeqCst);
    }
}

/// Holds ALIGNING for one job thread. Dropped armed (a failed spawn or a
/// panic), it releases the flag and gives up the queue, whose listens
/// learn on their next play instead.
struct AlignGuard {
    armed: bool,
}

impl AlignGuard {
    fn new() -> Self {
        Self { armed: true }
    }
}

impl Drop for AlignGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let mut queue = lock_queue();
        for rec in queue.drain(..) {
            finish_sync_state(
                &rec.key,
                "waiting",
                "Sync stopped before this track’s turn. It needs a fresh listen.",
            );
        }
        *active_job() = None;
        ALIGNING.store(false, Ordering::SeqCst);
    }
}

/// The next queued listen, or None once ALIGNING is released. Both happen
/// under the queue's lock, so a listen queued a moment later is not left
/// behind a job that already finished.
fn next_queued(guard: &mut AlignGuard) -> Option<Rec> {
    let mut queue = lock_queue();
    let next = queue.pop_front();
    if next.is_none() {
        *active_job() = None;
        ALIGNING.store(false, Ordering::SeqCst);
        guard.armed = false;
    }
    next
}

/// Re-decode, in the background, saved syncs whose decoder changed
/// (redecode.rs). Once per launch.
pub fn redecode_saved(app: &AppHandle) {
    redecode::start(app);
}

/// Align the listens that queued behind a job, in order, then release
/// ALIGNING.
fn run_queue(app: &AppHandle, mut guard: AlignGuard) {
    while let Some(rec) = next_queued(&mut guard) {
        sync_state(
            &rec.key,
            "processing",
            "Finishing sync… Your listen is captured; word timing is being aligned.",
        );
        show_job(&rec);
        commit_sync(app, rec);
    }
}

fn show_job(rec: &Rec) {
    *active_job() = Some(ActiveSync {
        key: rec.key.clone(),
        title: rec.title.clone(),
        artist: rec.artist.clone(),
        phase: "processing",
        progress: None,
    });
}

fn try_commit(app: &AppHandle, mut rec: Rec) {
    if rec.research.is_some() {
        research::save(app, rec);
        return;
    }
    // A lone pair off the fit at the end may be the start of a seek: keep
    // only what came before it.
    if rec.seek_strikes > 0 {
        rec.cut_at_last_anchor();
    }
    let map = TimeMap::fit(&rec.anchors, TARGET_HZ, rec.origin_ms);
    let whole = whole_listen(&rec, &map);
    let worth = whole || {
        let synced = lyrics::cached_synced(
            &lyrics_dir(app),
            &rec.artist,
            &rec.title,
            &rec.album,
            rec.duration_ms,
        );
        partial_worth(&rec, &map, synced.as_deref())
    };
    if !worth {
        sync_state(
            &rec.key,
            "waiting",
            "Listen interrupted before enough lines played. Keep listening to learn timing.",
        );
        // Opt-in diagnostics must survive a short replay or a suspect final
        // position pair. These are explicitly untrusted audio, never cached
        // timings and never a karaoke-ready event. Disk work has its own gate.
        if rec.samples.len() >= TARGET_HZ as usize * 15 {
            let Some(guard) = EvidenceGuard::acquire() else {
                log::warn!("karaoke: evidence writer busy for {}", rec.title);
                return;
            };
            let handle = app.clone();
            let result = std::thread::Builder::new().name("karaoke-evidence".into()).spawn(move || {
                let _guard = guard;
                if !settings::get_bool(&handle, DUMP_SETTING, false) { return; }
                let synced = lyrics::cached_synced(&lyrics_dir(&handle), &rec.artist, &rec.title, &rec.album, rec.duration_ms).unwrap_or_default();
                let Ok(root) = handle.path().app_data_dir() else { return; };
                let dir = root.join("karaoke-diagnostics").join(&rec.key);
                let map = TimeMap::fit(&rec.anchors, TARGET_HZ, rec.origin_ms);
                if let Err(e) = write_dump(&dir, &rec, &synced, &[], &map) {
                    log::warn!("karaoke: rejected evidence dump failed ({e})");
                } else {
                    log::info!("karaoke: retained untrusted diagnostic audio for {} at {} ({} unresolved strikes); no cache update", rec.title, dir.display(), rec.seek_strikes);
                }
            });
            if let Err(e) = result {
                log::warn!("karaoke: evidence thread spawn failed ({e})");
            }
        }
        return;
    }
    if rec.peak < PEAK_ABORT && !whole {
        // Too little to call the song silent; a later listen may hear it.
        sync_state(
            &rec.key,
            "waiting",
            "No usable local audio was captured. Play on this computer to learn timing.",
        );
        log::info!("karaoke: silence on part of {} — not kept", rec.title);
        return;
    }
    if rec.peak < PEAK_ABORT {
        sync_state(
            &rec.key,
            "failed",
            "No usable local audio was captured. Play on this computer to learn timing.",
        );
        lock_misses().insert((rec.key, rec.library_revision));
        log::info!("karaoke: silence on {} — leaving line karaoke", rec.title);
        return;
    }
    {
        let mut queue = lock_queue();
        if ALIGNING.swap(true, Ordering::SeqCst) {
            if queue.len() >= QUEUE_MAX {
                sync_state(
                    &rec.key,
                    "waiting",
                    "Other tracks are finishing sync. This track needs a fresh listen afterward.",
                );
                // Neither cached nor a miss: the track re-records on its next listen.
                log::info!(
                    "karaoke: align queue full — skipping {} this listen",
                    rec.title
                );
                return;
            }
            sync_state(
                &rec.key,
                "processing",
                "Your listen is captured. Word timing is aligned after the track ahead of it.",
            );
            log::info!(
                "karaoke: align busy — {} queued ({} ahead of it)",
                rec.title,
                queue.len()
            );
            queue.push_back(rec);
            return;
        }
    }
    sync_state(
        &rec.key,
        "processing",
        "Finishing sync… Your listen is captured; word timing is being aligned.",
    );
    show_job(&rec);
    let status_key = rec.key.clone();
    let handle = app.clone();
    // Move the guard into the closure: a failed spawn drops the closure
    // and releases ALIGNING too, even though the thread body never ran.
    let guard = AlignGuard::new();
    let result = std::thread::Builder::new()
        .name("karaoke-align".into())
        .spawn(move || {
            commit_sync(&handle, rec);
            run_queue(&handle, guard);
        });
    if let Err(e) = result {
        sync_state(
            &status_key,
            "failed",
            "Couldn’t start sync processing. Try again on your next listen.",
        );
        log::warn!("karaoke: align thread spawn failed ({e})");
    }
}

/// True when a fresh pair sits further from the running fit than a seek
/// residual. Needs two anchors to have a fit at all.
#[cfg(test)]
fn seek_detected(anchors: &[(usize, i64)], idx: usize, position_ms: i64) -> bool {
    seek_residual(anchors, idx, position_ms).is_some()
}

/// The signed residual (fit − reported) when it exceeds the seek band;
/// None below it or with fewer than two anchors to fit.
fn seek_residual(anchors: &[(usize, i64)], idx: usize, position_ms: i64) -> Option<f64> {
    if anchors.len() < 2 {
        return None;
    }
    let map = TimeMap::fit(anchors, TARGET_HZ, 0);
    let r = map.residual_ms(idx, position_ms);
    (r.abs() > seek_band(&map)).then_some(r)
}

/// A recording whose pairs agree this closely comes from a player that
/// reports to the millisecond. Spotify's fits on Thien's PC sit at 3 to
/// 26 ms (96 songs, 2026-11-10); Apple Music's whole-second reports never
/// get near it.
const TIGHT_FIT_MS: f64 = 50.0;
const TIGHT_MIN_ANCHORS: usize = 4;
/// The seek band for such a recording. The worst single pair in five
/// dumps sat 41 ms off its fit, so half a second is a scrub or a pause,
/// not jitter. Under the wide band a two-second scrub back passed as
/// jitter and bent the whole song's clock, with nothing downstream to
/// notice.
const TIGHT_SEEK_MS: f64 = 500.0;

/// How far a pair may sit off `map` before it is a seek: `TIGHT_SEEK_MS`
/// once the recording has shown its reports are precise, otherwise
/// `align::SEEK_RESIDUAL_MS`.
fn seek_band(map: &TimeMap) -> f64 {
    if map.n_anchors >= TIGHT_MIN_ANCHORS && map.dropped == 0 && map.residual_rms_ms <= TIGHT_FIT_MS
    {
        TIGHT_SEEK_MS
    } else {
        align::SEEK_RESIDUAL_MS
    }
}

#[derive(Serialize)]
struct DumpMeta<'a> {
    artist: &'a str,
    title: &'a str,
    album: &'a str,
    duration_ms: i64,
    rate_in: u32,
    origin_ms: i64,
    anchors: &'a [(usize, i64)],
    map: &'a TimeMap,
}

/// pcm.i16 + lyrics.lrc + words.json + meta.json under `dir`; the parent
/// keeps at most DUMP_MAX dump directories (oldest evicted).
fn write_dump(
    dir: &Path,
    rec: &Rec,
    lrc: &str,
    words: &[Word],
    map: &TimeMap,
) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let mut pcm = Vec::with_capacity(rec.samples.len() * 2);
    for &s in &rec.samples {
        let v = (s.clamp(-1.0, 1.0) * 32767.0) as i16;
        pcm.extend_from_slice(&v.to_le_bytes());
    }
    write_atomic(&dir.join("pcm.i16"), &pcm)?;
    // Kept for the separator: lets it be replayed offline at `rate_in`.
    if let Some(stereo) = &rec.stereo {
        let bytes: Vec<u8> = stereo.iter().flat_map(|s| s.to_le_bytes()).collect();
        write_atomic(&dir.join("stereo.i16"), &bytes)?;
    }
    write_atomic(&dir.join("lyrics.lrc"), lrc.as_bytes())?;
    let to_io = |e: serde_json::Error| std::io::Error::new(std::io::ErrorKind::InvalidData, e);
    let words_json = serde_json::to_vec(&StoreFile {
        v: STORE_V,
        detail_v: detail_v(),
        recipe: recipe().to_string(),
        synced: Some(lrc.to_string()),
        words: words.to_vec(),
        listens: 1,
        unheard: Vec::new(),
        rough: 0,
    })
    .map_err(to_io)?;
    write_atomic(&dir.join("words.json"), &words_json)?;
    let meta = serde_json::to_vec_pretty(&DumpMeta {
        artist: &rec.artist,
        title: &rec.title,
        album: &rec.album,
        duration_ms: rec.duration_ms,
        rate_in: rec.rate_in,
        origin_ms: rec.origin_ms,
        anchors: &rec.anchors,
        map,
    })
    .map_err(to_io)?;
    write_atomic(&dir.join("meta.json"), &meta)?;
    if let Some(parent) = dir.parent() {
        evict_dump_dirs(parent);
    }
    Ok(())
}

fn evict_dump_dirs(parent: &Path) {
    let Ok(entries) = std::fs::read_dir(parent) else {
        return;
    };
    let mut dirs: Vec<(std::time::SystemTime, PathBuf)> = entries
        .filter_map(|e| {
            let e = e.ok()?;
            let meta = e.metadata().ok()?;
            if !meta.is_dir() {
                return None;
            }
            Some((meta.modified().ok()?, e.path()))
        })
        .collect();
    if dirs.len() <= DUMP_MAX {
        return;
    }
    dirs.sort_by_key(|(t, _)| *t);
    let excess = dirs.len() - DUMP_MAX;
    for (_, path) in dirs.into_iter().take(excess) {
        let _ = std::fs::remove_dir_all(path);
    }
}

fn commit_sync(app: &AppHandle, rec: Rec) {
    let _status = SyncAttempt(rec.key.clone());
    let Some(karaoke_dir) = karaoke_dir_for(app, rec.echora) else {
        return;
    };
    // Opt-in evidence dump (settings.json "karaokeDump": true) — the
    // offline scorer's input. Installed builds have no env vars.
    let dump_dir = if settings::get_bool(app, DUMP_SETTING, false) {
        app.path()
            .app_data_dir()
            .ok()
            .map(|d| d.join(DUMP_DIR).join(&rec.key))
    } else {
        None
    };
    commit_recording(
        rec,
        &lyrics_dir(app),
        &karaoke_dir,
        dump_dir.as_deref(),
        |ready| {
            let _ = app.emit("karaoke-ready", ready);
        },
    );
}

struct SyncAttempt(String);
impl Drop for SyncAttempt {
    fn drop(&mut self) {
        let mut states = sync_states();
        if let Some((_, state)) = states.iter_mut().find(|(k, _)| k == &self.0) {
            if state.phase == "processing" {
                *state = SyncStatus {
                    phase: "failed",
                    detail: "Couldn’t save word sync. This listen did not produce usable timing.",
                };
            }
        }
    }
}

fn commit_recording(
    rec: Rec,
    lyrics_dir: &Path,
    karaoke_dir: &Path,
    dump_dir: Option<&Path>,
    publish: impl FnOnce(KaraokeReady),
) {
    let _status = SyncAttempt(rec.key.clone());
    let Some(synced) = lyrics::cached_synced(
        lyrics_dir,
        &rec.artist,
        &rec.title,
        &rec.album,
        rec.duration_ms,
    ) else {
        sync_state(
            &rec.key,
            "failed",
            "Timed lyrics weren’t available for this recording.",
        );
        log::warn!("karaoke: cannot align {} — timed lyrics missing", rec.title);
        return;
    };
    if has_file(karaoke_dir, &rec.key, Some(&synced)) {
        sync_state(&rec.key, "saved", "Word sync saved on this device.");
        return;
    }
    let lines = align::parse_lrc(&synced);
    if lines.is_empty() {
        return;
    }
    let map = TimeMap::fit(&rec.anchors, TARGET_HZ, rec.origin_ms);
    log::info!(
        "karaoke: time map for {} — {} anchors, origin {}ms, intercept {:.0}ms, rms {:.0}ms{}{}",
        rec.title,
        map.n_anchors,
        rec.origin_ms,
        map.intercept_ms,
        map.residual_rms_ms,
        if map.clamped { ", slope clamped" } else { "" },
        if map.from_origin {
            ", origin fallback"
        } else {
            ""
        },
    );
    if crate::vocal_preview::enabled() && acoustic::assets().is_none() {
        sync_state(
            &rec.key,
            "failed",
            "Vocal preview requires the installed acoustic model. Existing timing is preserved.",
        );
        return;
    }
    let root = karaoke_dir.parent().unwrap_or(karaoke_dir);
    // A partial listen only fills lines a sync is missing (or starts one),
    // and only the acoustic aligner can leave the lines it didn't hold.
    let partial = !whole_listen(&rec, &map);
    if rec.echora {
        commit_echora(rec, &synced, &lines, &map, partial, karaoke_dir, publish);
        return;
    }
    if partial
        && (acoustic::assets().is_none() || !wants_partial(root, karaoke_dir, &rec.key, &synced))
    {
        finish_sync_state(
            &rec.key,
            "waiting",
            "This listen didn’t play the whole song. A full listen learns its timing.",
        );
        log::info!(
            "karaoke: partial listen of {} has nothing to add — not aligned",
            rec.title
        );
        return;
    }
    let (words, take, cut) = if let Some(dir) = acoustic::assets() {
        // Identical quantization to write_dump: replay and production share
        // the same PCM representation, including clipping and scale.
        let pcm: Vec<i16> = rec
            .samples
            .iter()
            .map(|s| (s.clamp(-1.0, 1.0) * 32767.0) as i16)
            .collect();
        let started = Instant::now();
        let stereo = rec.stereo.clone().map(|interleaved| Stereo {
            interleaved,
            rate: rec.rate_in,
        });
        let result = crate::acoustic_worker::align(
            pcm,
            stereo,
            lines.clone(),
            map.clone(),
            partial,
            dir.to_path_buf(),
        );
        match result {
            Ok(aligned) => {
                log::info!(
                    "karaoke: acoustic aligned {} words for {} in {:.2}s",
                    aligned.words.len(),
                    rec.title,
                    started.elapsed().as_secs_f64()
                );
                (aligned.words, aligned.take, aligned.cut)
            }
            Err(e) => {
                // Never cache guessed timings under the acoustic recipe.
                // Retain diagnostic audio and let a later listen retry.
                sync_state(
                    &rec.key,
                    "failed",
                    if crate::vocal_preview::enabled() {
                        "Experimental vocal sync failed. Existing timing is preserved; replay to retry."
                    } else {
                        "Couldn’t align this track’s vocals. Word sync was not saved."
                    },
                );
                log::warn!("karaoke: acoustic alignment failed for {} ({e})", rec.title);
                if let Some(dir) = dump_dir {
                    if let Err(e) = write_dump(dir, &rec, &synced, &[], &map) {
                        log::warn!("karaoke: failure dump failed ({e})");
                    }
                }
                return;
            }
        }
    } else {
        (
            align::align(&rec.samples, TARGET_HZ, &lines, &map),
            None,
            acoustic::EdgeCut::default(),
        )
    };
    // Evidence first: a coverage miss below still leaves something to score.
    if let Some(dir) = dump_dir {
        match write_dump(dir, &rec, &synced, &words, &map) {
            Ok(()) => log::info!("karaoke: dumped {} to {}", rec.title, dir.display()),
            Err(e) => log::warn!("karaoke: dump failed ({e})"),
        }
    }
    // Coverage counts the lines this listen held whole, so a partial listen
    // is judged on what it heard.
    let left: HashSet<i64> = cut.start.iter().chain(&cut.end).copied().collect();
    let heard: Vec<align::TimedLine> = lines
        .iter()
        .filter(|l| !left.contains(&l.t))
        .cloned()
        .collect();
    if partial && (line_coverage(&heard, &words) < MIN_LINE_COVERAGE || !collapse_judged(&words)) {
        // Not a miss: too little was heard to judge the song.
        finish_sync_state(
            &rec.key,
            "waiting",
            "Too few lines matched in this part of the song. Word sync was not saved.",
        );
        log::info!(
            "karaoke: partial listen of {} matched too little ({} of {} lines heard) — not saved",
            rec.title,
            heard.len(),
            lines.len()
        );
        return;
    }
    if line_coverage(&heard, &words) < MIN_LINE_COVERAGE {
        sync_state(
            &rec.key,
            "failed",
            "Not enough vocals matched the lyrics. Keeping line sync for this track.",
        );
        lock_misses().insert((rec.key, rec.library_revision));
        log::info!("karaoke: align missed {} — leaving line karaoke", rec.title);
        return;
    }
    if collapsed(&words) {
        // Not a miss: the capture, not the song, failed, so the next
        // listen may hear it.
        sync_state(
            &rec.key,
            "failed",
            "This listen didn’t pick up the vocals. Word sync was not saved; play it again to retry.",
        );
        log::warn!(
            "karaoke: {} aligned with no vocal evidence (every line collapsed) — not saved",
            rec.title
        );
        return;
    }
    let _library_guard = crate::sync_library::lock();
    if !crate::sync_library::current_locked(root, &rec.key, rec.library_revision) {
        sync_state(
            &rec.key,
            "waiting",
            "Saved timing was changed while this listen was processing. Replay to learn again.",
        );
        return;
    }
    // Listens add up: the saved sync keeps every line this listen isn't
    // surer of. One that improves nothing ends the extra listens.
    let path = karaoke_dir.join(format!("{}.json", rec.key));
    let saved = mergeable(root, &path, &rec.key, &synced);
    if partial && saved.is_none() && read_store(&path, Some(&synced), false).is_some() {
        // A sync it can't merge into (an older recipe) would lose every line
        // this listen didn't hear.
        finish_sync_state(
            &rec.key,
            "waiting",
            "This listen didn’t play the whole song. A full listen learns its timing.",
        );
        return;
    }
    let saved_listens = saved.as_ref().map(|f| f.listens.max(1));
    let Folded {
        words,
        listens,
        unheard,
        merged,
    } = fold_listen(saved.as_ref(), words, partial, &cut);
    let kind = match saved_listens {
        _ if partial => "partial listen".to_string(),
        Some(before) => format!("listen {}", before + 1),
        None => "listen 1".to_string(),
    };
    match merged {
        Some((improved, Some((by, n)))) => log::info!(
            "karaoke: {kind} of {} improved {improved} lines; it sat {by:+}ms from the saved sync ({n} sure words); {} lines unheard",
            rec.title,
            unheard.len()
        ),
        Some((improved, None)) => log::info!(
            "karaoke: {kind} of {} improved {improved} lines; too few sure words in common to line the listens up; {} lines unheard",
            rec.title,
            unheard.len()
        ),
        None if partial => log::info!(
            "karaoke: partial listen of {} saved {} of {} lines; {} lines unheard",
            rec.title,
            heard.len(),
            lines.len(),
            unheard.len()
        ),
        None => {}
    }
    if let Err(e) = write_listens(karaoke_dir, &rec.key, &synced, &words, listens, &unheard)
        .map_err(|e| e.to_string())
        .and_then(|()| crate::sync_library::complete_locked(root, &rec.key))
    {
        sync_state(
            &rec.key,
            "failed",
            "Timing was aligned but couldn’t be saved on this device.",
        );
        log::warn!("karaoke: persist failed ({e})");
        return;
    }
    redecode::keep(
        root,
        &rec,
        &synced,
        take,
        saved_listens,
        listens,
        karaoke_dir == root.join(KARAOKE_DIR),
    );
    declined().take();
    sync_state(
        &rec.key,
        "saved",
        if missing_lines(&unheard) {
            "Saved the lines this listen heard. The rest learn on a later listen."
        } else {
            "Word sync saved on this device."
        },
    );
    publish(KaraokeReady {
        artist: rec.artist,
        title: rec.title,
        album: rec.album,
        duration_ms: rec.duration_ms,
        words: fixes::apply(root, &rec.key, Some(&synced), words),
    });
}

/// Echora's half of `commit_recording` (echora.rs): whole listens only, no
/// merging, no takes. A sync with rough lines learns again on its next
/// whole listens (`echora_settled`); each keeps the cleaner of the two.
fn commit_echora(
    rec: Rec,
    synced: &str,
    lines: &[align::TimedLine],
    map: &TimeMap,
    partial: bool,
    karaoke_dir: &Path,
    publish: impl FnOnce(KaraokeReady),
) {
    if partial {
        finish_sync_state(
            &rec.key,
            "waiting",
            "Echora learns a song from a whole listen.",
        );
        return;
    }
    let root = karaoke_dir.parent().unwrap_or(karaoke_dir);
    let pcm: Vec<i16> = rec
        .samples
        .iter()
        .map(|s| (s.clamp(-1.0, 1.0) * 32767.0) as i16)
        .collect();
    let started = Instant::now();
    let aligned = match crate::echora::align(&pcm, lines, map, &root.join("echora-work")) {
        Ok(aligned) => aligned,
        Err(e) => {
            sync_state(
                &rec.key,
                "failed",
                "Echora couldn’t align this listen. Existing timing is preserved.",
            );
            log::warn!("karaoke: echora alignment failed for {} ({e})", rec.title);
            spend_echora_listen(&rec, synced, karaoke_dir);
            return;
        }
    };
    let words = aligned.words;
    log::info!(
        "karaoke: echora aligned {} words for {} in {:.2}s ({} rough line(s))",
        words.len(),
        rec.title,
        started.elapsed().as_secs_f64(),
        aligned.rough
    );
    if line_coverage(lines, &words) < MIN_LINE_COVERAGE {
        sync_state(
            &rec.key,
            "failed",
            "Echora matched too few lines. Existing timing is preserved.",
        );
        spend_echora_listen(&rec, synced, karaoke_dir);
        return;
    }
    if collapsed(&words) {
        sync_state(
            &rec.key,
            "failed",
            "This listen didn’t pick up the vocals. Word sync was not saved; play it again to retry.",
        );
        log::warn!(
            "karaoke: echora found no vocals in {} — not saved",
            rec.title
        );
        spend_echora_listen(&rec, synced, karaoke_dir);
        return;
    }
    let _library_guard = crate::sync_library::lock();
    if !crate::sync_library::current_locked(root, &rec.key, rec.library_revision) {
        sync_state(
            &rec.key,
            "waiting",
            "Saved timing was changed while this listen was processing. Replay to learn again.",
        );
        return;
    }
    // A sync this listen relearns: keep whichever came out cleaner (a tie
    // goes to the new one, made by the newer rules), and count the listen.
    let path = karaoke_dir.join(format!("{}.json", rec.key));
    let saved = read_store(&path, Some(synced), false);
    let (listens, words, rough) = match saved {
        Some(old) if old.recipe == crate::echora::RECIPE && old.rough < aligned.rough => {
            log::info!(
                "karaoke: echora kept the saved sync of {} ({} rough line(s) vs {})",
                rec.title,
                old.rough,
                aligned.rough
            );
            (old.listens.max(1) + 1, old.words, old.rough)
        }
        Some(old) if old.recipe == crate::echora::RECIPE => {
            (old.listens.max(1) + 1, words, aligned.rough)
        }
        _ => (1, words, aligned.rough),
    };
    if let Err(e) = write_echora(karaoke_dir, &rec.key, synced, &words, listens, rough)
        .map_err(|e| e.to_string())
        .and_then(|()| crate::sync_library::complete_locked(root, &rec.key))
    {
        sync_state(
            &rec.key,
            "failed",
            "Timing was aligned but couldn’t be saved on this device.",
        );
        log::warn!("karaoke: echora persist failed ({e})");
        return;
    }
    sync_state(&rec.key, "saved", "Echora timing saved.");
    publish(KaraokeReady {
        artist: rec.artist,
        title: rec.title,
        album: rec.album,
        duration_ms: rec.duration_ms,
        words: fixes::apply(root, &rec.key, Some(synced), words),
    });
}

/// A whole listen Echora couldn't use still counts toward a rough sync's
/// `echora::MAX_LISTENS`, or a song Echora always fails would be sent to
/// it again on every full play.
fn spend_echora_listen(rec: &Rec, synced: &str, karaoke_dir: &Path) {
    let root = karaoke_dir.parent().unwrap_or(karaoke_dir);
    let _library_guard = crate::sync_library::lock();
    if !crate::sync_library::current_locked(root, &rec.key, rec.library_revision) {
        return;
    }
    let path = karaoke_dir.join(format!("{}.json", rec.key));
    let Some(old) = read_store(&path, Some(synced), false) else {
        return;
    };
    if old.recipe != crate::echora::RECIPE || echora_settled(&old) {
        return;
    }
    let listens = old.listens.max(1) + 1;
    if let Err(e) = write_echora(
        karaoke_dir,
        &rec.key,
        synced,
        &old.words,
        listens,
        old.rough,
    ) {
        log::warn!("karaoke: echora couldn't count a failed listen ({e})");
    }
}

// ── Word lead (docs/specs/2026-09-04-word-lead-nudge.md) ──
//
// How far BEFORE a word's aligned onset the frontend fires its wipe, on
// top of the per-player line lead. The wipe ramps over 90ms; the user's
// preferred visual lead is separate from measured acoustic onset error.
// Thien tunes it with two hotkeys; the value persists across model changes.

pub const WORD_LEAD_DEFAULT_MS: i64 = 160;
const WORD_LEAD_STEP_MS: i64 = 20;
const WORD_LEAD_RANGE_MS: (i64, i64) = (-200, 400);
const WORD_LEAD_SETTING: &str = "wordLeadMs";

fn clamp_word_lead(ms: i64) -> i64 {
    ms.clamp(WORD_LEAD_RANGE_MS.0, WORD_LEAD_RANGE_MS.1)
}

/// One nudge: `earlier` raises the lead by a step, otherwise lowers it.
fn nudged_word_lead(current: i64, earlier: bool) -> i64 {
    clamp_word_lead(if earlier {
        current + WORD_LEAD_STEP_MS
    } else {
        current - WORD_LEAD_STEP_MS
    })
}

pub fn word_lead_ms(app: &AppHandle) -> i64 {
    settings::get_value(app, WORD_LEAD_SETTING)
        .and_then(|v| v.as_i64())
        .map(clamp_word_lead)
        .unwrap_or(WORD_LEAD_DEFAULT_MS)
}

/// Hotkey action: step, persist, tell the webviews ("word-lead").
pub fn nudge_word_lead(app: &AppHandle, earlier: bool) {
    let next = nudged_word_lead(word_lead_ms(app), earlier);
    settings::set_value(app, WORD_LEAD_SETTING, serde_json::json!(next));
    log::info!("karaoke: word lead {next}ms");
    let _ = app.emit("word-lead", next);
}

/// Seed for the frontend mirror (src/lib/wordLead.ts).
#[tauri::command]
pub async fn word_lead(app: AppHandle) -> i64 {
    word_lead_ms(&app)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::align::TimedLine;
    static ALIGNMENT_FLAG_TEST_GATE: Mutex<()> = Mutex::new(());

    #[test]
    fn short_evidence_can_save_while_another_song_is_aligning() {
        let _test_gate = ALIGNMENT_FLAG_TEST_GATE.lock().unwrap();
        ALIGNING.store(true, Ordering::SeqCst);
        let _align = AlignGuard::new();
        let evidence = EvidenceGuard::acquire().expect("diagnostics must not share the model gate");
        assert!(
            EvidenceGuard::acquire().is_none(),
            "one disk writer at a time"
        );
        assert!(
            EvidenceGuard::acquire().is_none(),
            "failed acquisition must not release the active writer"
        );
        drop(evidence);
        assert!(
            ALIGNING.load(Ordering::SeqCst),
            "saving evidence must not unlock inference"
        );
        assert!(EvidenceGuard::acquire().is_some());
    }

    /// Explicit local integration test: real PCM/model through the production
    /// worker, source cache, word cache and karaoke-ready payload. Never writes
    /// the user's app cache. Run alone with the two environment paths below.
    #[test]
    #[ignore = "requires local licensed model assets and a complete evidence dump"]
    fn acoustic_recording_reaches_cache_and_ready_payload() {
        let evidence = PathBuf::from(
            std::env::var_os("PALETTE_KARAOKE_EVIDENCE").expect("evidence directory"),
        );
        let model =
            PathBuf::from(std::env::var_os("PALETTE_KARAOKE_MODEL").expect("model directory"));
        acoustic::configure(model);
        assert!(acoustic::assets().is_some());
        let meta: serde_json::Value =
            serde_json::from_slice(&std::fs::read(evidence.join("meta.json")).unwrap()).unwrap();
        let synced = std::fs::read_to_string(evidence.join("lyrics.lrc")).unwrap();
        let raw = std::fs::read(evidence.join("pcm.i16")).unwrap();
        let artist = meta["artist"].as_str().unwrap().to_string();
        let title = meta["title"].as_str().unwrap().to_string();
        let album = meta["album"].as_str().unwrap().to_string();
        let duration_ms = meta["duration_ms"].as_i64().unwrap();
        let key = lyrics::key_for_ms(&artist, &title, &album, duration_ms);
        let rec = Rec {
            research: None,
            echora: false,
            library_revision: 0,
            key: key.clone(),
            artist: artist.clone(),
            title: title.clone(),
            album: album.clone(),
            duration_ms,
            origin_ms: meta["origin_ms"].as_i64().unwrap(),
            rate_in: TARGET_HZ,
            phase: 0,
            acc: 0.0,
            n: 0,
            samples: raw
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32767.0)
                .collect(),
            stereo: None,
            peak: 1.0,
            started: None,
            received: raw.len() as u64 / 2,
            anchors: serde_json::from_value(meta["anchors"].clone()).unwrap(),
            last_anchor_at: 0,
            seek_strikes: 0,
            device_mix: false,
        };
        assert!(rec.can_finalize());
        let map = TimeMap::fit(&rec.anchors, TARGET_HZ, rec.origin_ms);
        assert!(cache_complete(map.pos_ms(rec.samples.len()), duration_ms));
        let root = std::env::temp_dir().join(format!(
            "palette-native-worker-{}-{}",
            std::process::id(),
            unix_ms()
        ));
        let source = root.join("lyrics");
        let cache = root.join("karaoke");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::write(
            source.join(format!("{key}.json")),
            serde_json::to_vec(&serde_json::json!({"synced":synced})).unwrap(),
        )
        .unwrap();
        let mut ready = None;
        commit_recording(rec, &source, &cache, None, |event| {
            ready = Some(serde_json::to_value(event).unwrap());
        });
        let words = load(&cache, &artist, &title, &album, duration_ms, Some(&synced));
        let expected = align::parse_lrc(&synced)
            .iter()
            .map(|l| align::tokenize(&l.text).len())
            .sum::<usize>();
        assert_eq!(words.len(), expected);
        assert!(words.iter().all(|w| w.line_t.is_some()
            && w.end
                .is_some_and(|end| end > w.t && end <= map.pos_ms(raw.len() / 2))));
        let event = ready.expect("ready payload after persistence");
        assert_eq!(event["title"], title);
        assert_eq!(event["words"].as_array().unwrap().len(), expected);
        let stored: StoreFile =
            serde_json::from_slice(&std::fs::read(cache.join(format!("{key}.json"))).unwrap())
                .unwrap();
        assert_eq!(stored.recipe, acoustic::RECIPE);
        assert_eq!(stored.detail_v, detail_v());
        let detailed = words.iter().filter(|w| !w.points.is_empty()).count();
        assert!(detailed > 0, "English evidence must retain acoustic detail");
        for word in &words {
            if let (Some(first), Some(last)) = (word.points.first(), word.points.last()) {
                assert_eq!(first.t, word.t);
                assert_eq!(Some(last.t), word.end);
                assert_eq!(first.fraction, 0.0);
                assert_eq!(last.fraction, 1.0);
                assert!(word
                    .points
                    .windows(2)
                    .all(|p| p[0].t <= p[1].t && p[0].fraction <= p[1].fraction));
            }
        }
        assert!(has_file(&cache, &key, Some(&synced)));
        // A legacy cache still displays, but allows one future detail upgrade.
        let mut legacy = serde_json::to_value(&stored).unwrap();
        legacy.as_object_mut().unwrap().remove("detail_v");
        std::fs::write(
            cache.join(format!("{key}.json")),
            serde_json::to_vec(&legacy).unwrap(),
        )
        .unwrap();
        assert_eq!(
            load(&cache, &artist, &title, &album, duration_ms, Some(&synced)),
            words
        );
        assert!(!has_file(&cache, &key, Some(&synced)));
        println!("Retained acoustic spelling detail for {detailed} words");
        // A sync saved under the replaced recipe keeps displaying and is never
        // deleted, but the next full listen relearns it.
        let mut earlier = serde_json::to_value(&stored).unwrap();
        earlier["recipe"] = acoustic::EARLIER_RECIPES[0].into();
        std::fs::write(
            cache.join(format!("{key}.json")),
            serde_json::to_vec(&earlier).unwrap(),
        )
        .unwrap();
        assert_eq!(
            load(&cache, &artist, &title, &album, duration_ms, Some(&synced)),
            words
        );
        assert!(!has_file(&cache, &key, Some(&synced)));
        assert!(cache.join(format!("{key}.json")).is_file());

        assert!(load(
            &cache,
            &artist,
            &title,
            &album,
            duration_ms,
            Some("[00:01.00]different lyrics")
        )
        .is_empty());
        println!("Native worker produced {expected} cached words and a matching ready payload; temporary evidence: {}", root.display());
    }

    // Persistence regressions: a useful diagnostic recording is not
    // necessarily a trustworthy permanent word cache.
    #[test]
    fn cache_requires_pcm_near_known_track_end() {
        assert!(listen_enough(99_000, 0, 180_000));
        assert!(!cache_complete(99_000, 180_000));
        assert!(!cache_complete(178_499, 180_000));
        assert!(cache_complete(178_500, 180_000));
        assert!(cache_complete(180_100, 180_000));
        assert!(!cache_complete(180_000, 0));
        // Use mapped PCM end, including the capture origin.
        let map = TimeMap::from_origin(1_000, TARGET_HZ);
        assert!(cache_complete(map.pos_ms(177_500 * 16), 180_000));
    }

    #[test]
    fn pending_seek_rejects_finalization_until_a_good_pair() {
        let mut rec = rec_with(two_anchors(), 180_000);
        rec.samples.resize(100_000 * 16, 0.1);
        assert!(rec.can_finalize());
        rec.anchor(&pair(40_000, 180_000));
        assert_eq!(rec.seek_strikes, 1);
        assert!(!rec.can_finalize());
        // Even an end-clamped pair cannot clear the unresolved strike.
        rec.last_anchor_at = 0;
        rec.anchor(&pair(179_000, 180_000));
        assert!(!rec.can_finalize());
        rec.last_anchor_at = 0;
        rec.anchor(&pair(11_000, 180_000));
        assert!(rec.can_finalize());
    }

    #[test]
    fn delayed_delivery_is_rejected_not_padded() {
        for rate in [16_000u32, 44_100, 48_000] {
            let received = rate as u64 * 10;
            assert!(!ambiguous_gap(received, received, rate));
            assert!(!ambiguous_gap(received + rate as u64 / 20, received, rate));
            assert!(!ambiguous_gap(
                received + rate as u64 * 400 / 1000,
                received,
                rate
            ));
            assert!(ambiguous_gap(
                received + rate as u64 * 400 / 1000 + 1,
                received,
                rate
            ));
            // A one-second backlog might still arrive intact: wall time
            // cannot license inserting another second of synthetic zeros.
            assert!(ambiguous_gap(received + rate as u64, received, rate));
            assert!(!ambiguous_gap(received, received + rate as u64, rate));
        }
    }

    #[test]
    fn dropping_unstarted_alignment_job_releases_flag() {
        let _test_gate = ALIGNMENT_FLAG_TEST_GATE.lock().unwrap();
        ALIGNING.store(true, Ordering::SeqCst);
        let guard = AlignGuard::new();
        let job = move || {
            let _g = guard;
        };
        // Failed Builder::spawn drops its captured job without running it.
        drop(job);
        assert!(!ALIGNING.load(Ordering::SeqCst));
    }

    #[test]
    fn queued_listens_run_in_order_then_the_flag_releases() {
        let _test_gate = ALIGNMENT_FLAG_TEST_GATE.lock().unwrap();
        ALIGNING.store(true, Ordering::SeqCst);
        let mut guard = AlignGuard::new();
        for key in ["first", "second"] {
            let mut rec = rec_with(Vec::new(), 1_000);
            rec.key = key.into();
            lock_queue().push_back(rec);
        }
        assert_eq!(next_queued(&mut guard).unwrap().key, "first");
        assert!(ALIGNING.load(Ordering::SeqCst), "the job keeps the flag");
        assert_eq!(next_queued(&mut guard).unwrap().key, "second");
        assert!(next_queued(&mut guard).is_none());
        assert!(!ALIGNING.load(Ordering::SeqCst));
        // Released under the queue's lock: a job that starts next owns the
        // flag, and this guard's drop must not take it away.
        ALIGNING.store(true, Ordering::SeqCst);
        drop(guard);
        assert!(ALIGNING.load(Ordering::SeqCst));
        ALIGNING.store(false, Ordering::SeqCst);
    }

    #[test]
    fn a_lost_job_gives_up_its_queue() {
        let _test_gate = ALIGNMENT_FLAG_TEST_GATE.lock().unwrap();
        ALIGNING.store(true, Ordering::SeqCst);
        let guard = AlignGuard::new();
        let mut rec = rec_with(Vec::new(), 1_000);
        rec.key = "stranded".into();
        lock_queue().push_back(rec);
        drop(guard);
        assert!(lock_queue().is_empty());
        assert!(!ALIGNING.load(Ordering::SeqCst));
    }

    #[test]
    fn store_requires_exact_current_lyrics_for_load_and_eligibility() {
        let dir = std::env::temp_dir().join(format!("pulse-karaoke-source-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let key = lyrics::key_for_ms("a", "b", "c", 180_000);
        let source = "[00:01.00]one";
        let words = vec![Word {
            t: 900,
            text: "one".into(),
            end: Some(1200),
            line_t: Some(1000),
            points: Vec::new(),
            ..Default::default()
        }];
        write_file(&dir, &key, source, &words).unwrap();
        assert_eq!(load(&dir, "a", "b", "c", 180_000, Some(source)), words);
        assert!(has_file(&dir, &key, Some(source)));
        for absent in [None, Some(""), Some("  ")] {
            assert!(load(&dir, "a", "b", "c", 180_000, absent).is_empty());
            assert!(!has_file(&dir, &key, absent));
        }
        // A transient missing source does not destroy an otherwise valid file.
        assert!(has_file(&dir, &key, Some(source)));
        for changed in ["[00:02.00]one", "[00:01.00]two", "[00:01.00]one\n"] {
            write_file(&dir, &key, source, &words).unwrap();
            assert!(!has_file(&dir, &key, Some(changed)));
            write_file(&dir, &key, source, &words).unwrap();
            assert!(load(&dir, "a", "b", "c", 180_000, Some(changed)).is_empty());
        }
        let path = dir.join(format!("{key}.json"));
        // Even a current version/recipe without identity is ineligible.
        write_file(&dir, &key, source, &words).unwrap();
        let mut legacy: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        legacy.as_object_mut().unwrap().remove("synced");
        std::fs::write(&path, serde_json::to_vec(&legacy).unwrap()).unwrap();
        assert!(!has_file(&dir, &key, Some(source)));
        assert!(!path.exists());
        std::fs::remove_dir(&dir).unwrap();
    }

    #[test]
    fn coverage_uses_line_identity_and_excludes_empty_markers() {
        let lines = vec![
            TimedLine {
                t: 1000,
                text: "one".into(),
            },
            TimedLine {
                t: 1500,
                text: "".into(),
            },
            TimedLine {
                t: 2000,
                text: "two".into(),
            },
            TimedLine {
                t: 2500,
                text: "  ".into(),
            },
        ];
        let words = vec![
            Word {
                t: 900,
                text: "one".into(),
                end: Some(1200),
                line_t: Some(1000),
                points: Vec::new(),
                ..Default::default()
            },
            Word {
                t: 1800,
                text: "two".into(),
                end: Some(2100),
                line_t: Some(2000),
                points: Vec::new(),
                ..Default::default()
            },
        ];
        assert_eq!(line_coverage(&lines, &words), 100);
        assert_eq!(line_coverage(&lines, &words[..1]), 50);
        let unrelated = vec![
            Word {
                t: 1100,
                line_t: Some(1500),
                ..Word::default()
            },
            Word {
                t: 2100,
                line_t: None,
                ..Word::default()
            },
        ];
        assert_eq!(line_coverage(&lines, &unrelated), 0);
        assert_eq!(line_coverage(&lines[1..2], &words), 0);
        assert_eq!(line_coverage(&[], &words), 0);
    }

    #[test]
    fn skip_through_is_not_enough() {
        assert!(!listen_enough(8_000, 0, 180_000));
        assert!(!listen_enough(40_000, 0, 180_000));
    }

    #[test]
    fn majority_listen_is_enough() {
        assert!(listen_enough(100_000, 0, 180_000));
        assert!(listen_enough(12_000, 0, 20_000));
    }

    #[test]
    fn source_guidance_cache_keeps_both_previous_generations_readable() {
        let root =
            std::env::temp_dir().join(format!("palette-source-cache-{}", std::process::id()));
        let baseline = root.join("karaoke");
        let source = "[00:01.00]one";
        let dirs: Vec<&str> = std::iter::once(crate::vocal_preview::CACHE_DIR)
            .chain(crate::vocal_preview::EARLIER_CACHE_DIRS)
            .chain(["karaoke"])
            .collect();
        for (i, dir) in dirs.iter().enumerate() {
            write_file(
                &root.join(dir),
                "song",
                source,
                &[Word {
                    t: 1000 + i as i64 * 100,
                    text: "one".into(),
                    ..Word::default()
                }],
            )
            .unwrap();
        }
        assert_eq!(
            load_cached(&baseline, "song", Some(source), false)[0].t,
            1000 + (dirs.len() as i64 - 1) * 100
        );
        for (i, dir) in dirs.iter().enumerate() {
            assert_eq!(
                load_cached(&baseline, "song", Some(source), true)[0].t,
                1000 + i as i64 * 100
            );
            std::fs::remove_file(root.join(dir).join("song.json")).unwrap();
        }
        assert!(load_cached(&baseline, "song", Some(source), true).is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn preview_cache_falls_back_without_replacing_original() {
        let root =
            std::env::temp_dir().join(format!("palette-preview-cache-{}", std::process::id()));
        let baseline = root.join("karaoke");
        let preview = root.join(crate::vocal_preview::CACHE_DIR);
        let source = "[00:01.00]one";
        let original = vec![Word {
            t: 1000,
            text: "one".into(),
            ..Word::default()
        }];
        write_file(&baseline, "song", source, &original).unwrap();
        let saved = std::fs::read(baseline.join("song.json")).unwrap();
        assert_eq!(load_cached(&baseline, "song", Some(source), true), original);
        let experimental = vec![Word {
            t: 1200,
            text: "one".into(),
            ..Word::default()
        }];
        write_file(&preview, "song", source, &experimental).unwrap();
        assert_eq!(
            load_cached(&baseline, "song", Some(source), true),
            experimental
        );
        assert_eq!(
            load_cached(&baseline, "song", Some(source), false),
            original
        );
        std::fs::write(preview.join("song.json"), b"invalid").unwrap();
        assert_eq!(load_cached(&baseline, "song", Some(source), true), original);
        let previous_dir = root.join(crate::vocal_preview::EARLIER_CACHE_DIRS[0]);
        write_file(&previous_dir, "song", source, &experimental).unwrap();
        let old_bytes = std::fs::read(previous_dir.join("song.json")).unwrap();
        assert_eq!(
            load_cached(&baseline, "song", Some(source), true),
            experimental
        );
        assert!(load_cached(&baseline, "song", Some("[00:01.00]changed"), true).is_empty());
        assert_eq!(
            std::fs::read(previous_dir.join("song.json")).unwrap(),
            old_bytes
        );
        // A changed source leaves the baseline on disk; writing it again is a no-op.
        write_file(&baseline, "song", source, &original).unwrap();
        assert_eq!(std::fs::read(baseline.join("song.json")).unwrap(), saved);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn store_roundtrip_keeps_word_times() {
        let dir = std::env::temp_dir().join(format!("pulse-karaoke-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let words = vec![
            Word {
                t: 1000,
                text: "one ".into(),
                end: Some(1200),
                line_t: Some(1000),
                points: Vec::new(),
                ..Default::default()
            },
            Word {
                t: 1300,
                text: "two".into(),
                end: Some(1500),
                line_t: Some(1000),
                points: Vec::new(),
                ..Default::default()
            },
        ];
        write_file(&dir, "abc", "[00:01.00]one two", &words).unwrap();
        let got = read_file(&dir.join("abc.json"), Some("[00:01.00]one two"));
        assert_eq!(got, words);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `lines` LRC rows four seconds apart, each with `n` spoken words of
    /// `ms` and a comma token between them, the way the aligner saves them.
    fn song(lines: i64, n: i64, ms: i64) -> Vec<Word> {
        let mut words = Vec::new();
        for l in 0..lines {
            let line_t = 10_000 + l * 4_000;
            for i in 0..n {
                let t = line_t + 500 + i * ms;
                words.push(Word {
                    t,
                    text: "la".into(),
                    end: Some(t + ms),
                    line_t: Some(line_t),
                    points: Vec::new(),
                    ..Default::default()
                });
                words.push(Word {
                    t: t + ms,
                    text: ", ".into(),
                    end: Some(t + ms),
                    line_t: Some(line_t),
                    points: Vec::new(),
                    ..Default::default()
                });
            }
        }
        words
    }

    // Shapes from Thien's saved syncs: deaf listens ran 57–87ms per word,
    // the fastest real song (a rap verse) 183ms.
    #[test]
    fn deaf_listen_collapses_and_fast_rap_does_not() {
        assert!(collapsed(&song(40, 6, 40)));
        assert!(collapsed(&song(40, 6, 87)));
        assert!(!collapsed(&song(40, 6, 183)));
        assert!(!collapsed(&song(40, 6, 300)));
    }

    #[test]
    fn too_little_evidence_is_not_judged() {
        // Seven judged lines, or lines of one or two words, say nothing.
        assert!(!collapsed(&song(7, 6, 40)));
        assert!(!collapsed(&song(40, 2, 40)));
        // Words without a source line are ignored, not grouped together.
        let mut loose = song(40, 6, 40);
        loose.iter_mut().for_each(|w| w.line_t = None);
        assert!(!collapsed(&loose));
    }

    #[test]
    fn collapsed_saved_sync_is_dropped_so_the_song_relearns() {
        let dir =
            std::env::temp_dir().join(format!("pulse-karaoke-collapsed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let source = "[00:10.00]la la la la la la";
        write_file(&dir, "deaf", source, &song(40, 6, 40)).unwrap();
        let path = dir.join("deaf.json");
        assert!(read_file_preserving(&path, Some(source)).is_empty());
        assert!(path.is_file(), "the preserving read leaves the file alone");
        assert!(!has_file(&dir, "deaf", Some(source)));
        assert!(!path.is_file());
        write_file(&dir, "heard", source, &song(40, 6, 250)).unwrap();
        assert!(!read_file(&dir.join("heard.json"), Some(source)).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_saves_the_pass_cap_starved_relearn() {
        let w = |line_t: i64, support: f32, reheard: bool| Word {
            t: line_t,
            text: "la".into(),
            line_t: Some(line_t),
            support: Some(support),
            reheard,
            ..Default::default()
        };
        let sure = [w(1_000, 0.95, false), w(1_000, 0.9, false)];
        let reheard = [
            w(1_000, 0.95, false),
            w(2_000, 0.2, true),
            w(2_000, 0.9, false),
        ];
        let starved = [
            w(1_000, 0.95, false),
            w(2_000, 0.9, false),
            w(2_000, 0.3, false),
        ];
        for words in [&sure[..], &reheard[..]] {
            assert!(detail_settled(VOICE_DETAIL_V, words, true));
        }
        assert!(!detail_settled(VOICE_DETAIL_V, &starved, true));
        assert!(
            detail_settled(FULL_EAR_DETAIL_V, &starved, true),
            "relearns once"
        );
        assert!(!detail_settled(SUPPORT_DETAIL_V, &sure, true));
        // Without the second ear nothing could have re-heard the line.
        assert!(detail_settled(SUPPORT_DETAIL_V, &starved, false));
    }

    #[test]
    fn a_save_whose_stamps_run_late_relearns_once() {
        // Ten lines, each first word sure and 480ms before its stamp (the
        // edge of the old window), then a second word.
        let late: Vec<Word> = (0..10)
            .flat_map(|i| {
                let line = 10_000 + i * 4_000;
                [
                    checked(line, line - 480, 0.95),
                    checked(line, line + 300, 0.95),
                ]
            })
            .collect();
        assert!(stuck_late(FULL_EAR_DETAIL_V, &late));
        assert!(!detail_settled(FULL_EAR_DETAIL_V, &late, true));
        // Learned again with its windows moved, it is done.
        assert!(detail_settled(RECENTRE_DETAIL_V, &late, true));
        // Stamps on time: lines start a little after them.
        let on_time: Vec<Word> = (0..10)
            .map(|i| checked(10_000 + i * 4_000, 10_150 + i * 4_000, 0.95))
            .collect();
        assert!(detail_settled(FULL_EAR_DETAIL_V, &on_time, true));
        // Doubted first words don't vote, and too few lines say nothing.
        let doubted: Vec<Word> = late
            .iter()
            .cloned()
            .map(|mut w| {
                w.support = Some(0.2);
                w
            })
            .collect();
        assert!(!stuck_late(FULL_EAR_DETAIL_V, &doubted));
        assert!(!stuck_late(FULL_EAR_DETAIL_V, &late[..12]));
    }

    #[test]
    fn a_save_with_a_jammed_line_relearns_once() {
        let lrc = "[00:10.00] a b\n[00:14.00] a b\n[00:18.00] a b\n";
        let line = |stamp: i64, first: i64, end: i64| {
            let mut a = checked(stamp, first, 0.95);
            a.end = Some(first + 200);
            let mut b = checked(stamp, end - 200, 0.95);
            b.end = Some(end);
            [a, b]
        };
        let fine: Vec<Word> = [
            line(10_000, 10_150, 12_000),
            line(14_000, 14_100, 16_000),
            line(18_000, 18_200, 20_000),
        ]
        .concat();
        assert!(!jammed_save(RECENTRE_DETAIL_V, &fine, Some(lrc)));
        // The middle line's first word at the window's start (a late stamp).
        let late_stamp: Vec<Word> = [
            line(10_000, 10_150, 12_000),
            line(14_000, 13_520, 16_000),
            line(18_000, 18_200, 20_000),
        ]
        .concat();
        assert!(jammed_save(RECENTRE_DETAIL_V, &late_stamp, Some(lrc)));
        // The first line's last word at the window's end (an early next stamp).
        let early_next: Vec<Word> = [
            line(10_000, 10_150, 14_480),
            line(14_000, 14_600, 16_000),
            line(18_000, 18_200, 20_000),
        ]
        .concat();
        assert!(jammed_save(RECENTRE_DETAIL_V, &early_next, Some(lrc)));
        // Learned again with the relook, it is done.
        assert!(!jammed_save(RELOOK_DETAIL_V, &late_stamp, Some(lrc)));
    }

    fn checked(line_t: i64, t: i64, support: f32) -> Word {
        Word {
            t,
            text: "la".into(),
            line_t: Some(line_t),
            support: Some(support),
            ..Default::default()
        }
    }

    #[test]
    fn listens_keep_each_lines_surer_version() {
        let saved = vec![
            checked(1_000, 1_100, 0.95),
            checked(1_000, 1_400, 0.9),
            checked(5_000, 5_200, 0.2),
            checked(9_000, 9_100, 0.6),
        ];
        let new = vec![
            // Worse here, so the saved line stays...
            checked(1_000, 1_900, 0.4),
            checked(1_000, 2_300, 0.3),
            // ...surer here, so this one is taken...
            checked(5_000, 5_600, 0.97),
            // ...and a line the first listen never placed.
            checked(13_000, 13_100, 0.8),
        ];
        let (merged, improved) = merge_listens(&saved, &new);
        let at: Vec<i64> = merged.iter().map(|w| w.t).collect();
        assert_eq!(at, [1_100, 1_400, 5_600, 9_100, 13_100]);
        assert_eq!(improved, 2);
        // The same listen again changes nothing and counts nothing.
        let (again, improved) = merge_listens(&merged, &merged);
        assert_eq!(again, merged);
        assert_eq!(improved, 0);
    }

    #[test]
    fn rounding_alone_never_trades_a_line() {
        // One rounding step apart at the faint end, where a step is
        // largest in log: the same decode, saved twice.
        for (old, new) in [(0.0, 0.01), (0.01, 0.04), (0.05, 0.06), (0.3, 0.31)] {
            let saved = vec![checked(1_000, 1_100, old)];
            let listen = vec![checked(1_000, 1_900, new)];
            let (merged, improved) = merge_listens(&saved, &listen);
            assert_eq!((merged[0].t, improved), (1_100, 0), "{old} against {new}");
        }
        // A real gain still wins.
        let (merged, improved) =
            merge_listens(&[checked(1_000, 1_100, 0.3)], &[checked(1_000, 1_900, 0.4)]);
        assert_eq!((merged[0].t, improved), (1_900, 1));
    }

    #[test]
    fn a_new_listen_is_lined_up_on_words_both_are_sure_of() {
        // Twelve sure words 40ms later in the new listen, one unsure word
        // far off, and one sure word a single listen misplaced.
        let mut saved = Vec::new();
        let mut new = Vec::new();
        for i in 0..12 {
            saved.push(checked(i * 4_000, i * 4_000 + 300, 0.95));
            new.push(checked(i * 4_000, i * 4_000 + 340, 0.99));
        }
        saved.push(checked(60_000, 60_200, 0.2));
        new.push(checked(60_000, 61_900, 0.95));
        saved.push(checked(64_000, 64_100, 0.95));
        new.push(checked(64_000, 66_000, 0.95));
        assert_eq!(listen_offset(&saved, &new), Some((40, 13)));
        // Too few sure words in common says nothing.
        assert_eq!(listen_offset(&saved[..8], &new[..8]), None);
        // A line whose words don't pair up is left out.
        let mut other = new.clone();
        other.push(checked(0, 500, 0.99));
        assert_eq!(listen_offset(&saved, &other), Some((40, 12)));

        // The line the new listen is surer of lands on the saved timeline.
        let combined = combine_listens(&saved[..13], &new[..13]);
        assert_eq!(combined.offset, Some((40, 12)));
        assert_eq!(combined.improved, 1);
        assert_eq!(combined.words[12].t, 61_860);
        assert_eq!(combined.words[..12], saved[..12]);

        let mut held = checked(1_000, 1_340, 0.9);
        held.end = Some(2_340);
        held.points = vec![align::WordPoint {
            t: 1_500,
            fraction: 0.5,
        }];
        let moved = shifted(&[held], -40);
        assert_eq!((moved[0].t, moved[0].end), (1_300, Some(2_300)));
        assert_eq!(moved[0].points[0].t, 1_460);
    }

    #[test]
    fn a_merged_line_never_starts_out_of_order() {
        let saved = vec![
            checked(1_000, 1_100, 0.9),
            checked(5_000, 5_200, 0.2),
            checked(9_000, 9_100, 0.9),
        ];
        // Surer, but before the line above it...
        let early = vec![checked(5_000, 900, 0.99)];
        // ...or after the line below it, in the listen that has it later.
        let late = vec![checked(5_000, 9_300, 0.99), checked(9_000, 9_500, 0.5)];
        for new in [&early, &late] {
            let (merged, improved) = merge_listens(&saved, new);
            assert_eq!(merged, saved);
            assert_eq!(improved, 0);
        }
        let fits = vec![checked(5_000, 5_400, 0.99)];
        assert_eq!(merge_listens(&saved, &fits).0[1].t, 5_400);
        // A line already sure stays, however sure the new listen is.
        let surer = vec![checked(1_000, 1_300, 0.99)];
        assert_eq!(merge_listens(&saved, &surer), (saved.clone(), 0));
    }

    #[test]
    fn a_recording_reserves_the_whole_song_up_to_the_limit() {
        assert_eq!(reserve_secs(200_000), 210);
        assert_eq!(reserve_secs(330_000), 340);
        // Never past the recorder's own eight-minute cut.
        assert_eq!(reserve_secs(3_600_000), 480);
        assert_eq!(reserve_secs(-5), 10);
    }

    #[test]
    fn unsure_songs_get_a_few_listens() {
        let sure = [checked(1_000, 1_000, 0.95)];
        let unsure = [checked(1_000, 1_000, 0.95), checked(2_000, 2_000, 0.3)];
        assert!(!wants_another_listen(1, &sure));
        assert!(
            wants_another_listen(0, &unsure),
            "saved before listens counted"
        );
        assert!(wants_another_listen(MAX_LISTENS - 1, &unsure));
        assert!(!wants_another_listen(MAX_LISTENS, &unsure));
    }

    #[test]
    fn listens_round_trip_and_older_files_count_as_one() {
        let dir =
            std::env::temp_dir().join(format!("pulse-karaoke-listens-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let source = "[00:01.00]one";
        let words = [checked(1_000, 900, 0.9)];
        write_listens(&dir, "a", source, &words, 2, &[]).unwrap();
        let raw = std::fs::read_to_string(dir.join("a.json")).unwrap();
        let file: StoreFile = serde_json::from_str(&raw).unwrap();
        assert_eq!(file.listens, 2);
        let mut old: serde_json::Value = serde_json::from_str(&raw).unwrap();
        old.as_object_mut().unwrap().remove("listens");
        let file: StoreFile = serde_json::from_value(old).unwrap();
        assert_eq!(file.listens, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_sync_with_unheard_lines_keeps_learning() {
        let dir =
            std::env::temp_dir().join(format!("pulse-karaoke-unheard-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let source = "[00:01.00]one\n[00:20.00]two";
        let words = [checked(1_000, 900, 0.95)];
        let path = dir.join("a.json");
        // A partial listen's: line two unheard.
        write_listens(&dir, "a", source, &words, 1, &[20_000]).unwrap();
        let file = read_store(&path, Some(source), false).unwrap();
        assert_eq!(file.unheard, [20_000]);
        assert!(!settled(&path, &file));
        // A line in the first second no play may ever reach doesn't count.
        write_listens(&dir, "a", source, &words, 1, &[1_000]).unwrap();
        let file = read_store(&path, Some(source), false).unwrap();
        assert!(settled(&path, &file));
        // A whole listen's file leaves the field out, and files saved
        // before it read as complete.
        write_listens(&dir, "a", source, &words, 1, &[]).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(!raw.contains("unheard"));
        assert!(read_store(&path, Some(source), false)
            .unwrap()
            .unheard
            .is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn store(words: Vec<Word>, listens: u32, unheard: Vec<i64>) -> StoreFile {
        StoreFile {
            v: STORE_V,
            recipe: String::new(),
            synced: None,
            words,
            detail_v: 0,
            listens,
            unheard,
            rough: 0,
        }
    }

    #[test]
    fn a_rough_echora_sync_learns_again_until_its_listens_run_out() {
        let echora = |recipe: &str, listens: u32, rough: u32| StoreFile {
            recipe: recipe.into(),
            rough,
            ..store(Vec::new(), listens, Vec::new())
        };
        assert!(echora_settled(&echora(crate::echora::RECIPE, 1, 0)));
        assert!(!echora_settled(&echora(crate::echora::RECIPE, 1, 2)));
        assert!(!echora_settled(&echora(crate::echora::RECIPE, 2, 2)));
        assert!(echora_settled(&echora(
            crate::echora::RECIPE,
            crate::echora::MAX_LISTENS,
            2
        )));
        // An earlier recipe still shows, and relearns on the next listen.
        assert!(!echora_settled(&echora("echora-700m/1", 1, 0)));
        assert!(superseded("echora-700m/1", crate::echora::RECIPE));
    }

    #[test]
    fn a_partial_listen_adds_lines_without_spending_listens() {
        let cut = acoustic::EdgeCut {
            start: vec![1_000],
            end: vec![30_000, 40_000],
        };
        // First listen of the song, partial: it starts the sync with what
        // it heard, and the lines it missed wait.
        let first = fold_listen(None, vec![checked(20_000, 20_100, 0.4)], true, &cut);
        assert_eq!(
            (first.listens, first.unheard.clone()),
            (1, vec![1_000, 30_000, 40_000])
        );
        assert!(first.merged.is_none());
        // A later partial listen hears line 30 but not 40 (and not 10,
        // stamped too early): an unsure saved line it is surer of, and the
        // new line, both come in; the listen count stays.
        let saved = store(first.words, 1, first.unheard);
        let cut = acoustic::EdgeCut {
            start: vec![1_000, 10_000],
            end: vec![40_000],
        };
        let new = vec![checked(20_000, 20_300, 0.95), checked(30_000, 30_100, 0.9)];
        let second = fold_listen(Some(&saved), new, true, &cut);
        assert_eq!(second.listens, 1);
        assert_eq!(second.unheard, [1_000, 40_000]);
        assert_eq!(second.merged.map(|m| m.0), Some(2));
        assert_eq!(
            second.words.iter().map(|w| w.t).collect::<Vec<_>>(),
            [20_300, 30_100]
        );
        // A partial listen that improves nothing doesn't end the extra
        // listens for lines it never heard.
        let saved = store(second.words, 1, second.unheard);
        let nothing = fold_listen(Some(&saved), Vec::new(), true, &cut);
        assert_eq!((nothing.listens, nothing.merged.map(|m| m.0)), (1, Some(0)));
        // A whole listen reaches the song's end: only a line sung before it
        // started can stay unheard, and it counts as a listen.
        let whole_cut = acoustic::EdgeCut {
            start: vec![1_000],
            end: vec![40_000],
        };
        let whole = fold_listen(
            Some(&saved),
            vec![checked(40_000, 40_100, 0.3)],
            false,
            &whole_cut,
        );
        assert_eq!(whole.unheard, [1_000]);
        assert_eq!(whole.listens, 2);
        // Nothing improved by a whole listen ends the extra listens, as before.
        let saved = store(whole.words, 2, whole.unheard);
        let again = fold_listen(Some(&saved), Vec::new(), false, &whole_cut);
        assert_eq!(again.listens, MAX_LISTENS);
    }

    #[test]
    fn a_seek_or_pause_keeps_the_audio_before_the_last_agreeing_pair() {
        let mut rec = rec_with(vec![(16_000, 1_000), (96_000, 6_000)], 180_000);
        rec.samples = vec![0.1; 160_000];
        rec.stereo = Some(vec![1; 480_000 * 2]);
        rec.seek_strikes = 1;
        rec.cut_at_last_anchor();
        assert_eq!(rec.samples.len(), 96_000);
        // 48 kHz stereo frames for 6s.
        assert_eq!(rec.stereo.as_ref().map(Vec::len), Some(288_000 * 2));
        assert_eq!(rec.seek_strikes, 0);
        // With no pair to trust, nothing is kept.
        let mut bare = rec_with(Vec::new(), 180_000);
        bare.samples = vec![0.1; 16_000];
        bare.cut_at_last_anchor();
        assert!(bare.samples.is_empty());
    }

    #[test]
    fn only_a_listen_from_the_top_to_the_end_is_whole() {
        let mut rec = rec_with(Vec::new(), 180_000);
        rec.samples = vec![0.0; 180 * 16_000];
        let map = TimeMap::from_origin(rec.origin_ms, TARGET_HZ);
        assert!(whole_listen(&rec, &map));
        // Started late.
        rec.origin_ms = ARM_NEAR_START_MS;
        let late = TimeMap::from_origin(rec.origin_ms, TARGET_HZ);
        assert!(!whole_listen(&rec, &late));
        // Skipped (or cut) before the end.
        rec.origin_ms = 0;
        rec.samples.truncate(170 * 16_000);
        assert!(!whole_listen(&rec, &map));
    }

    #[test]
    fn a_partial_listen_needs_enough_lines_to_judge() {
        // A line every 4s from 0:10, four words each.
        let lrc: String = (0..30)
            .map(|i| {
                format!(
                    "[{:02}:{:02}.00]one two three four\n",
                    (10 + i * 4) / 60,
                    (10 + i * 4) % 60
                )
            })
            .collect();
        let lines = align::parse_lrc(&lrc);
        assert_eq!(judgeable_lines(&lines, 0, 180_000, 180_000), 30);
        // From 1:00 to 1:30: lines 1:02 to 1:22 end inside it (the next
        // stamp plus the margin), the 1:26 line runs past it.
        assert_eq!(judgeable_lines(&lines, 60_000, 90_000, 180_000), 6);
        // Short lines don't count: collapse needs three words to judge.
        let short = align::parse_lrc("[00:10.00]oh oh\n[00:14.00]yeah\n");
        assert_eq!(judgeable_lines(&short, 0, 180_000, 180_000), 0);
    }

    #[test]
    fn a_short_partial_listen_cannot_prove_it_heard_vocals() {
        let line = |t: i64, ms_per_word: i64| -> Vec<Word> {
            (0..4)
                .map(|i| Word {
                    t: t + i * ms_per_word,
                    end: Some(t + (i + 1) * ms_per_word),
                    text: "word".into(),
                    line_t: Some(t),
                    ..Default::default()
                })
                .collect()
        };
        let few: Vec<Word> = (0..COLLAPSE_MIN_LINES as i64 - 1)
            .flat_map(|i| line(i * 5_000, 300))
            .collect();
        assert!(!collapse_judged(&few));
        let enough: Vec<Word> = (0..COLLAPSE_MIN_LINES as i64)
            .flat_map(|i| line(i * 5_000, 300))
            .collect();
        assert!(collapse_judged(&enough) && !collapsed(&enough));
    }

    #[test]
    fn empty_words_file_is_not_a_fill() {
        let dir = std::env::temp_dir().join(format!("pulse-karaoke-empty-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let got = load(&dir, "a", "b", "c", 180_000, Some("[00:01.00]one"));
        assert!(got.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stale_store_version_is_dropped() {
        let dir = std::env::temp_dir().join(format!("pulse-karaoke-v1-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("abc.json");
        std::fs::write(&path, r#"{"v":1,"words":[{"t":1,"text":"nope","end":2}]}"#).unwrap();
        assert!(read_file(&path, Some("[00:01.00]one")).is_empty());
        assert!(!path.is_file());
        // Right version, different aligner: also dropped.
        std::fs::write(
            &path,
            format!(
                r#"{{"v":{STORE_V},"recipe":"other/9","synced":"[00:01.00]one","words":[{{"t":1,"text":"nope","end":2}}]}}"#
            ),
        )
        .unwrap();
        assert!(read_file(&path, Some("[00:01.00]one")).is_empty());
        assert!(
            path.is_file(),
            "a recipe this install doesn't run (its model missing for now) is kept"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    // A sync is a few listens' work: lyrics fetched again as a different
    // upload must not delete it, and the original text brings it back.
    #[test]
    fn changed_lyrics_keep_the_saved_sync() {
        let dir =
            std::env::temp_dir().join(format!("pulse-karaoke-relyric-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let source = "[00:01.00]one";
        let words = vec![Word {
            t: 900,
            text: "one".into(),
            end: Some(1200),
            line_t: Some(1000),
            ..Default::default()
        }];
        write_file(&dir, "song", source, &words).unwrap();
        assert!(read_file(&dir.join("song.json"), Some("[00:01.20]one")).is_empty());
        assert!(!has_file(&dir, "song", Some("[00:01.20]one")));
        assert!(dir.join("song.json").is_file());
        assert_eq!(read_file(&dir.join("song.json"), Some(source)), words);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn saved_source_is_the_text_the_sync_was_learned_on() {
        let root =
            std::env::temp_dir().join(format!("pulse-karaoke-source-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join(KARAOKE_DIR);
        assert_eq!(saved_source(&root, "song"), None);
        let source = "[00:01.00]one";
        let words = vec![Word {
            t: 900,
            text: "one".into(),
            ..Default::default()
        }];
        write_file(&dir, "song", source, &words).unwrap();
        assert_eq!(saved_source(&root, "song").as_deref(), Some(source));
        write_file(&dir, "empty", source, &[]).unwrap();
        assert_eq!(saved_source(&root, "empty"), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn only_the_replaced_acoustic_recipe_stays_readable() {
        assert!(superseded("mms-int8/1", acoustic::RECIPE));
        assert!(superseded("mms-int8/2", acoustic::RECIPE));
        assert!(!superseded("other/9", acoustic::RECIPE));
        assert!(!acoustic::EARLIER_RECIPES.contains(&acoustic::RECIPE));
        // Without the acoustic model, and in the vocal trial's own caches,
        // a recipe mismatch still drops the file as before.
        assert!(!superseded("mms-int8/1", align::Stages::RECIPE));
        assert!(!superseded("mms-int8/1", crate::vocal_preview::RECIPE));
    }

    #[test]
    fn coverage_ignores_silent_lines() {
        let lines = vec![
            TimedLine {
                t: 1000,
                text: "one".into(),
            },
            TimedLine {
                t: 2000,
                text: "two".into(),
            },
            TimedLine {
                t: 3000,
                text: "three".into(),
            },
        ];
        let words = vec![Word {
            t: 1000,
            text: "one".into(),
            end: Some(1400),
            line_t: Some(1000),
            points: Vec::new(),
            ..Default::default()
        }];
        assert_eq!(line_coverage(&lines, &words), 33);
        assert!(line_coverage(&lines, &[]) == 0);
    }

    /// Two anchors 5s apart on a 16kHz grid, true origin 1000ms.
    fn two_anchors() -> Vec<(usize, i64)> {
        vec![(0, 1000), (80_000, 6000)]
    }

    #[test]
    fn a_jump_past_the_band_is_a_seek() {
        // 10s in, the player reports 14s: the user scrubbed forward 3s.
        assert!(seek_detected(&two_anchors(), 160_000, 14_000));
        assert!(seek_detected(&two_anchors(), 160_000, 8_000));
    }

    #[test]
    fn a_precise_player_gets_the_tight_band() {
        // Six pairs 5s apart, within 20ms of a straight line (Spotify).
        let tight: Vec<(usize, i64)> = (0..6)
            .map(|i| {
                (
                    i * 80_000,
                    1_000 + i as i64 * 5_000 + [0, 12, -8, 20, -15, 5][i],
                )
            })
            .collect();
        // 30s of samples in, a pair says 32.4s: scrubbed back about 1.4s
        // short of where it would be, which the wide band calls jitter.
        assert!(seek_detected(&tight, 480_000, 31_000 - 1_400));
        assert!(seek_detected(&tight, 480_000, 31_000 + 700));
        assert!(!seek_detected(&tight, 480_000, 31_000 + 300));
        assert!(!seek_detected(&tight, 480_000, 31_000 - 300));
        // Too few pairs to know the player is precise: the wide band.
        assert!(!seek_detected(&tight[..3], 480_000, 31_000 - 1_400));
        // Whole-second reports (Apple Music) never earn the tight band.
        let coarse: Vec<(usize, i64)> = (0..6)
            .map(|i| {
                (
                    i * 80_000,
                    1_000 + i as i64 * 5_000 + [0, 600, -700, 400, -500, 800][i],
                )
            })
            .collect();
        assert!(!seek_detected(&coarse, 480_000, 31_000 - 1_400));
        assert!(seek_detected(&coarse, 480_000, 31_000 - 4_000));
    }

    #[test]
    fn jitter_inside_the_band_is_not_a_seek() {
        assert!(!seek_detected(&two_anchors(), 160_000, 11_900));
        assert!(!seek_detected(&two_anchors(), 160_000, 9_600));
    }

    pub(super) fn rec_with(anchors: Vec<(usize, i64)>, duration_ms: i64) -> Rec {
        Rec {
            research: None,
            echora: false,
            library_revision: 0,
            key: "k".into(),
            artist: String::new(),
            title: "t".into(),
            album: String::new(),
            duration_ms,
            origin_ms: 0,
            rate_in: 48_000,
            phase: 0,
            acc: 0.0,
            n: 0,
            samples: Vec::new(),
            stereo: None,
            peak: 0.0,
            started: None,
            // 10s of input frames received; pairs below are stamped "now".
            received: 480_000,
            anchors,
            last_anchor_at: 0,
            seek_strikes: 0,
            device_mix: false,
        }
    }

    #[test]
    fn trial_stereo_stays_frame_aligned_or_is_dropped() {
        let mut kept = Some(Vec::new());
        push_stereo(&mut kept, Some(&[0.5, -0.5, 2.0, -2.0]), 2);
        assert_eq!(kept.as_deref(), Some(&[16383, -16383, 32767, -32767][..]));
        // A block with the wrong frame count would shift later audio.
        push_stereo(&mut kept, Some(&[0.0; 3]), 2);
        assert!(kept.is_none());
        let mut kept = Some(Vec::new());
        push_stereo(&mut kept, None, 4);
        assert!(kept.is_none());
        push_stereo(&mut kept, Some(&[0.0; 2]), 1);
        assert!(kept.is_none(), "stereo never restarts mid-recording");
    }

    #[test]
    fn separated_vocals_share_the_recorder_grid() {
        let input: Vec<f32> = (0..48_123)
            .map(|i| ((i * 7919) % 2001) as f32 / 2000.0 - 0.5)
            .collect();
        let mut rec = rec_with(vec![], 180_000);
        for &s in &input {
            assert!(rec.push(s));
        }
        assert_eq!(
            crate::separation::to_target_grid(&input, rec.rate_in, TARGET_HZ),
            rec.samples
        );
    }

    #[test]
    fn browser_handoff_discards_recording_even_when_paused() {
        let mut slot = Some(rec_with(vec![], 180_000));
        let browser = NowPlaying {
            player: "other".into(),
            media_kind: "music".into(),
            title: "Quiet vocals · onset experiment".into(),
            status: "paused".into(),
            ..Default::default()
        };
        assert!(discard_non_music(&browser, &mut slot).is_some());
        assert!(slot.is_none());
        assert!(discard_non_music(&browser, &mut slot).is_none());
    }

    #[test]
    fn music_source_guard_preserves_paused_music_but_rejects_video() {
        for player in ["spotify", "apple_music"] {
            let mut slot = Some(rec_with(vec![], 180_000));
            let mut np = NowPlaying {
                player: player.into(),
                media_kind: "unknown".into(),
                status: "paused".into(),
                ..Default::default()
            };
            assert!(discard_non_music(&np, &mut slot).is_none());
            assert!(slot.is_some());
            np.media_kind = "video".into();
            assert!(discard_non_music(&np, &mut slot).is_some());
            assert!(slot.is_none());
        }
    }

    fn pair(position_ms: i64, duration_ms: i64) -> NowPlaying {
        NowPlaying {
            position_ms,
            position_at_ms: unix_ms(),
            duration_ms,
            status: "playing".into(),
            ..Default::default()
        }
    }

    #[test]
    fn end_of_track_pair_is_not_evidence() {
        // 10s of samples but the pair says 179s of 180s: the clamp zone.
        let mut rec = rec_with(two_anchors(), 180_000);
        assert!(matches!(rec.anchor(&pair(179_000, 180_000)), Anchor::Skip));
        assert_eq!(rec.anchors.len(), 2);
        assert_eq!(rec.seek_strikes, 0);
    }

    #[test]
    fn one_glitched_pair_is_a_strike_two_are_a_seek() {
        let mut rec = rec_with(two_anchors(), 180_000);
        // Fit predicts ~11s at 10s of samples; the pair says 40s.
        assert!(matches!(rec.anchor(&pair(40_000, 180_000)), Anchor::Skip));
        assert_eq!(rec.seek_strikes, 1);
        rec.last_anchor_at = 0;
        assert!(matches!(
            rec.anchor(&pair(40_500, 180_000)),
            Anchor::Seek(..)
        ));
    }

    #[test]
    fn a_good_pair_clears_the_strike() {
        let mut rec = rec_with(two_anchors(), 180_000);
        rec.anchor(&pair(40_000, 180_000));
        rec.last_anchor_at = 0;
        assert!(matches!(rec.anchor(&pair(11_000, 180_000)), Anchor::Added));
        assert_eq!(rec.seek_strikes, 0);
        assert_eq!(rec.anchors.len(), 3);
    }

    #[test]
    fn word_lead_steps_and_clamps() {
        assert_eq!(nudged_word_lead(120, true), 140);
        assert_eq!(nudged_word_lead(120, false), 100);
        assert_eq!(nudged_word_lead(390, true), 400);
        assert_eq!(nudged_word_lead(-190, false), -200);
        assert_eq!(clamp_word_lead(9_999), 400);
    }

    #[test]
    fn no_fit_means_no_seek_verdict() {
        assert!(!seek_detected(&[(0, 1000)], 160_000, 40_000));
        assert!(!seek_detected(&[], 160_000, 40_000));
    }
}

#[cfg(test)]
mod sync_status_tests {
    use super::*;
    // Progress follows captured audio, not wall time or a guessed model ETA.
    #[test]
    fn capture_progress_accounts_for_origin_and_caps_at_completion() {
        assert_eq!(recording_progress(0, 180_000, 6_000), 0);
        assert_eq!(recording_progress(87 * 16_000, 180_000, 6_000), 50);
        assert_eq!(recording_progress(200 * 16_000, 180_000, 6_000), 100);
        assert_eq!(recording_progress(16_000, 0, 0), 0);
    }

    #[test]
    fn numeric_cache_revision_keeps_unrelated_songs() {
        let dir = std::env::temp_dir().join(format!("palette-digit-cache-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (key, text, valid) in [("numeric", "4sho", false), ("ordinary", "hello", true)] {
            let source = format!("[00:01.00]{text}");
            let word = Word {
                t: 1000,
                text: text.into(),
                end: Some(2000),
                line_t: Some(1000),
                points: Vec::new(),
                ..Default::default()
            };
            write_file(&dir, key, &source, &[word]).unwrap();
            let path = dir.join(format!("{key}.json"));
            let mut old: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            old["detail_v"] = 1.into();
            std::fs::write(&path, serde_json::to_vec(&old).unwrap()).unwrap();
            assert_eq!(!read_file(&path, Some(&source)).is_empty(), valid);
            if path.exists() {
                std::fs::remove_file(path).unwrap();
            }
        }
        std::fs::remove_dir(dir).unwrap();
    }
    #[test]
    fn worker_exit_reports_failure_unless_a_terminal_result_was_recorded() {
        let failed = "status-test-failed";
        sync_state(failed, "processing", "working");
        drop(SyncAttempt(failed.into()));
        assert_eq!(
            sync_states()
                .iter()
                .find(|(k, _)| k == failed)
                .unwrap()
                .1
                .phase,
            "failed"
        );
        let active = "status-test-active";
        sync_state(active, "processing", "working");
        sync_state(active, "waiting", "interrupted replay");
        assert_eq!(
            sync_states()
                .iter()
                .find(|(k, _)| k == active)
                .unwrap()
                .1
                .phase,
            "processing"
        );
        finish_sync_state(active, "waiting", "listen ended early");
        drop(SyncAttempt(active.into()));
        assert_eq!(
            sync_states()
                .iter()
                .find(|(k, _)| k == active)
                .unwrap()
                .1
                .phase,
            "waiting"
        );
        let saved = "status-test-saved";
        sync_state(saved, "processing", "working");
        let attempt = SyncAttempt(saved.into());
        sync_state(saved, "saved", "saved");
        drop(attempt);
        let states = sync_states();
        assert_eq!(
            states.iter().find(|(k, _)| k == saved).unwrap().1.phase,
            "saved"
        );
        assert_eq!(
            states.iter().find(|(k, _)| k == failed).unwrap().1.phase,
            "failed"
        );
    }
}
