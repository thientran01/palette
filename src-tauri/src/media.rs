//! GSMTC media core: watches the preferred music session (change events
//! plus a heartbeat poll) and exposes transport commands. Capability quirks
//! per player are documented in docs/smtc-support-matrix.md — notably Apple
//! Music ignores seek and packs "artist — album" into the artist field.

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use serde::Serialize;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicU32, AtomicU8, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use windows::Foundation::TypedEventHandler;
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession as Session,
    GlobalSystemMediaTransportControlsSessionManager as Manager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as PlaybackStatus,
};
use windows::Media::MediaPlaybackType;
use windows::Storage::Streams::{Buffer, DataReader, InputStreamOptions};
use windows_future::{
    AsyncOperationCompletedHandler, AsyncOperationWithProgressCompletedHandler, IAsyncOperation,
    IAsyncOperationWithProgress,
};

const TICKS_PER_MS: i64 = 10_000; // WinRT TimeSpan tick = 100ns
/// Offset between the Windows FILETIME epoch (1601) and the unix epoch, in ms.
const FILETIME_EPOCH_OFFSET_MS: i64 = 11_644_473_600_000;

#[derive(Serialize, Clone, Default, PartialEq)]
pub struct NowPlaying {
    pub app_id: String,
    /// "apple_music" | "spotify" | "other" | "none"
    pub player: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    /// "playing" | "paused" | "stopped" | "none"
    pub status: String,
    /// RAW player-reported position — no staleness projection applied. The
    /// frontend owns the one clock that turns (position, reported-at) pairs
    /// into a display position; Rust never projects a UI-visible position.
    pub position_ms: i64,
    pub duration_ms: i64,
    /// Unix ms when the player last stamped its timeline (GSMTC
    /// LastUpdatedTime). 0 = the player never stamped it.
    pub position_at_ms: i64,
    pub can_seek: bool,
    pub art_id: Option<String>,
    /// GSMTC MediaPlaybackType bucket: "music" | "video" | "image" |
    /// "unknown". Copied onto history rows; the history allowlist (Apple
    /// Music / Spotify, dropping video/image) is what actually keeps Search
    /// and the Earlier feed music-only. "" only ever appears on pre-feature
    /// history.jsonl rows (see history::is_music).
    pub media_kind: String,
}

/// Album art for the current track, a per-key state machine (the slot's None
/// = no key claimed). snapshot() only STAMPS art_id from this cache and
/// claims a new key as Pending — it never touches the thumbnail stream, so
/// no emit waits on art (the skip's title paint used to sit behind a
/// 3s-bounded stream read + base64 encode). Every stream read and every
/// Pending→Cached / rev transition happens in art_pump on the media loop
/// thread; other threads' snapshots only insert Pending, which keeps the
/// byte-level state single-writer and the compare-and-set on re-lock small.
pub struct ArtCache(pub Mutex<Option<ArtState>>);

/// How long after a key change we keep distrusting the cached thumbnail.
/// GSMTC updates title/artist before the player attaches the new thumbnail
/// (worst on Apple Music), so the first read after a track change can capture
/// the PREVIOUS track's image. While unsettled inside this window the media
/// loop re-reads and fingerprints the stream each tick; a byte change bumps
/// `rev` so the emitted art_id changes and the frontend re-fetches. Two
/// consecutive reads with identical bytes settle the entry (see
/// apply_art_read) and stop the re-reads early.
const ART_PROBE_WINDOW_MS: i64 = 10_000;

/// Re-read schedule for a MISSING cover once the probe window has closed.
/// A thumbnail that never read inside the window (Spotify still fetching the
/// image, a stream read that timed out) used to stay blank for the whole
/// track. Entry n is the wait after the n-th failed read; the backoff gives
/// up ~2 minutes past the window so a player whose thumbnail is broken for
/// good stops costing reads.
const ART_RETRY_BACKOFF_MS: [i64; 6] = [2_000, 4_000, 8_000, 16_000, 32_000, 60_000];

/// Per-track ceiling on failed re-reads of a missing cover, backoff and
/// wake-triggered (art_rearm) together. Each failed read can hold the media
/// loop for up to ART_TIMEOUT_MS, so a source that spams property-change
/// wakes over a broken thumbnail must not buy unbounded reads.
const ART_MAX_MISSES: u8 = 12;

/// Late re-checks of a cover that has already settled, measured from when
/// the song was first seen. The settle rule trusts two identical reads, but
/// a player that attaches the new song's cover after the probe window (a
/// slow image download) leaves both reads holding the PREVIOUS song's cover,
/// and nothing read the thumbnail again for the rest of the song (Thien,
/// 2026-12-11: covers "still get stuck"). These reads cost one stream read
/// each and need no event from the player, so a lost change event can't
/// strand a stale cover either.
const ART_RECHECK_AT_MS: [i64; 2] = [20_000, 60_000];

/// Per-track ceiling on late re-checks of a present cover, timed and
/// wake-triggered (art_rearm) together, so pause/play wake spam can't buy
/// unbounded reads.
const ART_MAX_RECHECKS: u8 = 6;

/// Source of every claim id. A key claimed again (a skip back to the song,
/// or a metadata flicker A→B→A) used to restart at rev 0 and re-emit the
/// exact id the frontend had already latched to other bytes, so the window
/// kept the old picture, or its glyph, for the whole song. Ids now carry the
/// claim (`"{key}:{claim}.{rev}"`) and are never reused.
static ART_CLAIM: AtomicU32 = AtomicU32::new(1);

fn next_claim() -> u32 {
    ART_CLAIM.fetch_add(1, Ordering::Relaxed)
}

pub enum ArtState {
    /// Key claimed by a metadata-first snapshot; no read has finished yet.
    /// The emitted art_id is None until the media loop's art_pump runs the
    /// deferred first read.
    Pending {
        key: String,
        first_seen_ms: i64,
        /// This claim's id (next_claim), part of the emitted art_id.
        claim: u32,
    },
    /// At least one read finished. url None = the read failed — cached too;
    /// outside the probe window it is re-read only on the retry backoff.
    Cached {
        key: String,
        /// Carried over from the Pending claim.
        claim: u32,
        /// Bumped when probing catches the thumbnail bytes changing under
        /// the same key. Part of the emitted art_id (`"{key}:{claim}.{rev}"`).
        rev: u32,
        url: Option<String>,
        /// Cheap content fingerprint (len + first/last 1KB). None = read failed.
        fingerprint: Option<u64>,
        /// When this key first appeared — anchors the probe window.
        first_seen_ms: i64,
        /// True once a probe read confirmed the bytes unchanged — probing
        /// stops early instead of running out the window.
        settled: bool,
        /// Missing cover only (url None): when the next re-read is due once
        /// the probe window has closed. None = not missing, or retries spent.
        retry_at_ms: Option<i64>,
        /// Failed reads of a missing cover after the window. Indexes
        /// ART_RETRY_BACKOFF_MS and is capped by ART_MAX_MISSES.
        misses: u8,
        /// Present cover only: when the next late re-check is due
        /// (ART_RECHECK_AT_MS, or now on a wake). None = none scheduled.
        recheck_at_ms: Option<i64>,
        /// Late re-checks spent, capped by ART_MAX_RECHECKS.
        rechecks: u8,
    },
}

impl ArtState {
    fn key(&self) -> &str {
        match self {
            ArtState::Pending { key, .. } | ArtState::Cached { key, .. } => key,
        }
    }

    /// True while the media loop owes this entry a read: a Pending first
    /// read (regardless of age — see art_probing), an unsettled entry inside
    /// the probe window, a missing cover whose retry has come due, or a
    /// present cover whose late re-check has come due. The ONE
    /// rule shared by art_pump's sampling and art_probing's beat forcing.
    fn read_due(&self, now: i64) -> bool {
        match self {
            ArtState::Pending { .. } => true,
            ArtState::Cached {
                settled,
                first_seen_ms,
                retry_at_ms,
                recheck_at_ms,
                ..
            } => {
                (!settled && now - first_seen_ms < ART_PROBE_WINDOW_MS)
                    || retry_at_ms.is_some_and(|t| now >= t)
                    || recheck_at_ms.is_some_and(|t| now >= t)
            }
        }
    }

    /// The id emitted as NowPlaying.art_id and matched by the media_art IPC.
    /// None while Pending or after a failed read — the follow-up emit carries
    /// the real id once bytes land.
    fn art_id(&self) -> Option<String> {
        match self {
            ArtState::Pending { .. } => None,
            ArtState::Cached {
                key,
                claim,
                rev,
                url,
                ..
            } => url.is_some().then(|| format!("{key}:{claim}.{rev}")),
        }
    }
}

/// Resolve an emitted art_id (`"{key}:{claim}.{rev}"`) to a data URL: the
/// NEWEST cached cover of that song, even when the id names an older
/// revision. A window that missed the follow-up emit of a rev bump (or asked
/// a moment after it) still gets the song's current cover instead of
/// nothing; the frontend used to treat that None as "a newer payload is
/// coming", and when none came it kept the glyph for the whole song. A
/// different song's id, or a song whose first read hasn't landed yet,
/// resolves to None.
pub fn art_url(cache: &ArtCache, art_id: &str) -> Option<String> {
    let (want_key, _) = art_id.split_once(':')?;
    match lock_art(cache).as_ref() {
        Some(ArtState::Cached { key, url, .. }) if key == want_key => url.clone(),
        _ => None,
    }
}

fn lock_art(cache: &ArtCache) -> std::sync::MutexGuard<'_, Option<ArtState>> {
    cache
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

// ── Stage telemetry + bounded WinRT waits ───────────────────────────────────
// The 2026-07-15 freeze: a WinRT call into the source player never completed,
// wedging the media loop thread forever with no log line and no clue WHICH
// call hung. Two guards live here:
//   1. wait_op/wait_op_progress — every async op gets a timeout, so a player
//      that never answers becomes a logged failure on the call's existing
//      None/false path instead of a hung thread.
//   2. MEDIA_STAGE — names the call the MEDIA LOOP is currently inside; the
//      media-loop watchdog (lib.rs) reads it on a stall so the residual
//      un-timeout-able surface (sync property reads, which windows-rs offers
//      no bounded wait for) self-identifies in pulse.log. Only the loop
//      thread writes stages: transport commands and the now_playing seed run
//      these same functions on other threads and must not scribble over a
//      wedged loop's marker.

#[derive(Clone, Copy)]
#[repr(u8)]
pub enum Stage {
    Idle = 0,
    ManagerRequest,
    GetSession,
    SessionId,
    MediaProps,
    Thumbnail,
    ArtOpen,
    ArtRead,
    Timeline,
    PlaybackInfo,
    Transport,
    SimWedge,
}

const STAGE_NAMES: [&str; 12] = [
    "idle",
    "manager_request",
    "get_session",
    "session_id",
    "media_props",
    "thumbnail",
    "art_open",
    "art_read",
    "timeline",
    "playback_info",
    "transport",
    "sim_wedge",
];

static MEDIA_STAGE: AtomicU8 = AtomicU8::new(0);
/// Last stage TRANSITION on the media loop thread (unix ms; 0 = loop not
/// started). The watchdog measures staleness of this, not iteration
/// completion: one legitimate slow-art iteration can chain dozens of
/// succeeding 3s-bounded chunk reads and take >10s while making real
/// progress — each transition refreshes the beat, so only a single blocking
/// call that never returns goes stale.
static MEDIA_BEAT_MS: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);

thread_local! {
    static IS_MEDIA_LOOP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Called once at the top of the media loop thread (lib.rs). Stage writes and
/// the dev sim-wedge apply only on that thread.
pub fn mark_media_loop_thread() {
    IS_MEDIA_LOOP.with(|f| f.set(true));
    beat();
}

/// Refresh the liveness beat without touching the stage — the media loop
/// calls this once per iteration (covers stage-free hidden beats).
pub fn beat() {
    if IS_MEDIA_LOOP.with(|f| f.get()) {
        MEDIA_BEAT_MS.store(now_ms(), Ordering::Relaxed);
    }
}

fn set_stage(stage: Stage) {
    if IS_MEDIA_LOOP.with(|f| f.get()) {
        MEDIA_STAGE.store(stage as u8, Ordering::Relaxed);
        MEDIA_BEAT_MS.store(now_ms(), Ordering::Relaxed);
    }
}

/// The stage the media loop last entered — read by the watchdog on a stall.
pub fn stage_name() -> &'static str {
    STAGE_NAMES[(MEDIA_STAGE.load(Ordering::Relaxed) as usize) % STAGE_NAMES.len()]
}

/// Ms since the media loop last made progress (a stage transition or an
/// iteration beat); 0 while the loop hasn't started. Read by the watchdog.
pub fn beat_age_ms() -> i64 {
    let beat = MEDIA_BEAT_MS.load(Ordering::Relaxed);
    if beat == 0 {
        0
    } else {
        now_ms() - beat
    }
}

/// Async-op timeout for metadata/manager/transport calls — normally <10ms.
const OP_TIMEOUT_MS: u64 = 2_000;
/// Art timeout, per open/chunk — thumbnail streams marshal from the source app.
const ART_TIMEOUT_MS: u64 = 3_000;

/// `.get()` with a deadline: hook the op's Completed handler (what `.get()`
/// does internally), wait bounded, best-effort Cancel on timeout. Zero cost on
/// the healthy path. Completions arrive on the COM threadpool — every caller
/// thread is MTA (the media loop initializes explicitly; tauri's async workers
/// ride the implicit MTA), so no pump is needed.
fn wait_op<T: windows::core::RuntimeType + 'static>(
    op: IAsyncOperation<T>,
    timeout_ms: u64,
    stage: Stage,
) -> Option<T> {
    set_stage(stage);
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let hooked = op
        .SetCompleted(&AsyncOperationCompletedHandler::new(move |_, _| {
            let _ = tx.send(());
            Ok(())
        }))
        .is_ok();
    let out = if hooked && rx.recv_timeout(Duration::from_millis(timeout_ms)).is_ok() {
        op.GetResults().ok()
    } else {
        if hooked {
            log::warn!(
                "media: WinRT op timed out after {timeout_ms}ms at stage '{}'",
                STAGE_NAMES[stage as u8 as usize]
            );
        } else {
            log::warn!(
                "media: SetCompleted failed at stage '{}' (no wait attempted)",
                STAGE_NAMES[stage as u8 as usize]
            );
        }
        let _ = op.Cancel();
        None
    };
    set_stage(Stage::Idle);
    out
}

/// wait_op for IAsyncOperationWithProgress (thumbnail ReadAsync).
fn wait_op_progress<T, P>(
    op: IAsyncOperationWithProgress<T, P>,
    timeout_ms: u64,
    stage: Stage,
) -> Option<T>
where
    T: windows::core::RuntimeType + 'static,
    P: windows::core::RuntimeType + 'static,
{
    set_stage(stage);
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let hooked = op
        .SetCompleted(&AsyncOperationWithProgressCompletedHandler::new(
            move |_, _| {
                let _ = tx.send(());
                Ok(())
            },
        ))
        .is_ok();
    let out = if hooked && rx.recv_timeout(Duration::from_millis(timeout_ms)).is_ok() {
        op.GetResults().ok()
    } else {
        if hooked {
            log::warn!(
                "media: WinRT op timed out after {timeout_ms}ms at stage '{}'",
                STAGE_NAMES[stage as u8 as usize]
            );
        } else {
            log::warn!(
                "media: SetCompleted failed at stage '{}' (no wait attempted)",
                STAGE_NAMES[stage as u8 as usize]
            );
        }
        let _ = op.Cancel();
        None
    };
    set_stage(Stage::Idle);
    out
}

/// Dev tray "Simulate media wedge": the media loop's next snapshot sleeps
/// under Stage::SimWedge until the deadline, faking the un-reproducible
/// wedged-WinRT-call state. Loop-thread only — seed/transport snapshots stay
/// live, which is exactly the incident's shape (and what the lock narrowing
/// in lib.rs must keep working).
#[cfg(debug_assertions)]
static SIM_WEDGE_UNTIL_MS: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);

#[cfg(debug_assertions)]
pub fn simulate_wedge(ms: i64) {
    SIM_WEDGE_UNTIL_MS.store(now_ms() + ms, Ordering::Relaxed);
}

/// GSMTC manager, cached for the app lifetime: RequestAsync is a blocking
/// cross-process round-trip and was being paid on every snapshot and every
/// transport command. The manager is a stable singleton connection — sessions
/// come and go underneath it. A failed request retries on the next call.
static MANAGER: Mutex<Option<Manager>> = Mutex::new(None);

fn manager() -> Option<Manager> {
    // Fast path: hand back the cached singleton without touching RequestAsync.
    {
        let cached = MANAGER
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(m) = cached.as_ref() {
            return Some(m.clone());
        }
    }
    // Cold/failed: RequestAsync UNLOCKED. Holding MANAGER across RequestAsync +
    // wait_op (up to OP_TIMEOUT_MS) serialized EVERY GSMTC caller — transport
    // commands and hotkeys included — behind a ~2s re-request during a GSMTC
    // restart. The manager is a singleton (sessions come and go underneath it),
    // so a racing second requester is harmless: fill-if-still-empty on re-lock,
    // last-writer-wins either way. A failed request stays uncached and retries
    // on the next call (unchanged).
    let requested = Manager::RequestAsync()
        .ok()
        .and_then(|op| wait_op(op, OP_TIMEOUT_MS, Stage::ManagerRequest))?;
    let mut cached = MANAGER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if cached.is_none() {
        *cached = Some(requested.clone());
        Some(requested)
    } else {
        // Another caller filled it while we requested — prefer the winner (both
        // are valid singletons); our just-made one drops.
        cached.clone()
    }
}

/// One selector for snapshots, artwork, history, event handlers and transport.
/// Spotify > Apple Music > Windows' current session, regardless of playback
/// status or focus. Do not use MediaPlaybackType to identify music: browsers
/// label YouTube videos as Music too (see the support matrix).
pub fn current_session() -> Option<Session> {
    let mgr = manager()?;
    set_stage(Stage::GetSession);
    // IVectorView's IntoIterator unwraps First(), which can fail during a
    // service disconnect. Request the iterator fallibly so recovery reaches
    // the same Windows-current fallback as any other enumeration failure.
    let sessions = mgr
        .GetSessions()
        .ok()
        .and_then(|sessions| sessions.First().ok());
    set_stage(Stage::SessionId);
    let candidates: Vec<_> = sessions
        .into_iter()
        .flatten()
        .filter_map(|session| {
            let id = session.SourceAppUserModelId().ok()?.to_string();
            Some((id, session))
        })
        .collect();
    set_stage(Stage::Idle);
    choose_session(&candidates, || {
        set_stage(Stage::GetSession);
        let current = mgr.GetCurrentSession();
        set_stage(Stage::Idle);
        match current {
            Ok(s) => Some(s),
            // windows-rs maps a null return ("no current session" — a normal
            // state, e.g. Apple Music stopped) to an Err carrying S_OK. Any real
            // failure code means the cached manager's connection died (service
            // restart, sleep/resume) — drop it so the next call re-requests,
            // otherwise the app would stay dark until restart.
            Err(e) => {
                if !e.code().is_ok() {
                    *MANAGER
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
                }
                None
            }
        }
    })
}

/// No playback/metadata reads here: a paused music session still wins. The
/// app-id tie-break keeps enumeration order from changing the selected app.
fn choose_session<T: Clone>(
    sessions: &[(String, T)],
    current: impl FnOnce() -> Option<T>,
) -> Option<T> {
    sessions
        .iter()
        .filter_map(|(id, session)| {
            let rank = match player_kind(id) {
                "spotify" => 0,
                "apple_music" => 1,
                _ => return None,
            };
            Some(((rank, id), session))
        })
        .min_by_key(|(key, _)| *key)
        .map(|(_, session)| session.clone())
        .or_else(current)
}

/// Wake signals sent from WinRT event handlers to the media loop.
pub enum Wake {
    /// Session content changed (metadata/thumbnail/playback) — snapshot now.
    Event,
    /// The session list or OS-current session changed — re-select and subscribe.
    SessionChanged,
}

/// Subscribes to GSMTC change events and forwards them to the media loop as
/// [`Wake`]s. The loop stays the only place that snapshots and emits — the
/// WinRT handlers (which fire on the OS threadpool) only ever poke the
/// channel, so going event-driven adds no new concurrency into snapshot().
pub struct SessionWatch {
    manager: Manager,
    /// CurrentSessionChanged and SessionsChanged registrations.
    manager_tokens: [i64; 2],
    tx: Sender<Wake>,
    /// (session, app_id, [media_props_token, playback_info_token])
    watched: Option<(Session, String, [i64; 2])>,
}

impl SessionWatch {
    /// None when GSMTC is unavailable — the caller falls back to pure polling.
    pub fn new(tx: Sender<Wake>) -> Option<Self> {
        let manager = manager()?;
        let session_tx = tx.clone();
        let current_token = manager
            .CurrentSessionChanged(&TypedEventHandler::new(move |_, _| {
                let _ = session_tx.send(Wake::SessionChanged);
                Ok(())
            }))
            .ok()?;
        // A music app can appear/disappear without changing OS-current (e.g.
        // Spotify opens paused while YouTube is current). Wake immediately.
        let sessions_tx = tx.clone();
        let sessions_token = match manager.SessionsChanged(&TypedEventHandler::new(move |_, _| {
            let _ = sessions_tx.send(Wake::SessionChanged);
            Ok(())
        })) {
            Ok(token) => token,
            Err(_) => {
                let _ = manager.RemoveCurrentSessionChanged(current_token);
                return None;
            }
        };
        Some(Self {
            manager,
            manager_tokens: [current_token, sessions_token],
            tx,
            watched: None,
        })
    }

    /// Attach change handlers to the SELECTED session if it isn't the watched
    /// one. `force` re-attaches even when the app id matches — a player can
    /// re-register a fresh session under the same id (Apple Music does, on
    /// every stop/start), leaving handlers on the dead one. Missed events are
    /// never fatal: the heartbeat poll still covers everything within 500ms.
    pub fn resubscribe(&mut self, force: bool) {
        let current = current_session();
        set_stage(Stage::SessionId);
        let current_id = current
            .as_ref()
            .and_then(|s| s.SourceAppUserModelId().ok())
            .map(|h| h.to_string());
        set_stage(Stage::Idle);
        let watched_id = self.watched.as_ref().map(|(_, id, _)| id.as_str());
        if !force && current_id.as_deref() == watched_id {
            return;
        }
        if let Some((old, _, [t_props, t_play])) = self.watched.take() {
            // The old session may already be deregistered — best effort.
            let _ = old.RemoveMediaPropertiesChanged(t_props);
            let _ = old.RemovePlaybackInfoChanged(t_play);
        }
        let (Some(session), Some(id)) = (current, current_id) else {
            return;
        };
        let props_tx = self.tx.clone();
        let t_props = session.MediaPropertiesChanged(&TypedEventHandler::new(move |_, _| {
            let _ = props_tx.send(Wake::Event);
            Ok(())
        }));
        let play_tx = self.tx.clone();
        let t_play = session.PlaybackInfoChanged(&TypedEventHandler::new(move |_, _| {
            let _ = play_tx.send(Wake::Event);
            Ok(())
        }));
        // Timeline events are deliberately NOT subscribed: Apple Music fires
        // one per second for position, and the heartbeat already bounds
        // position staleness at the same interval the frontend interpolates
        // over. Events buy latency only where polling is visibly slow —
        // track/art/status changes. Position-only ticks don't marshal
        // metadata either (plan_beat's reuse), so the pair stays: events
        // for the fields that announce themselves, the tick for the one
        // that doesn't.
        match (t_props, t_play) {
            (Ok(t_props), Ok(t_play)) => {
                self.watched = Some((session, id, [t_props, t_play]));
            }
            // Partial registration: remove the half that landed, or the next
            // iteration (watched stayed None) re-registers on this same
            // session and the orphaned handler compounds every heartbeat.
            (Ok(t_props), Err(_)) => {
                let _ = session.RemoveMediaPropertiesChanged(t_props);
            }
            (Err(_), Ok(t_play)) => {
                let _ = session.RemovePlaybackInfoChanged(t_play);
            }
            (Err(_), Err(_)) => {}
        }
    }

    /// The app_id whose change handlers are currently attached. plan_beat's
    /// position-only reuse is licensed by this: "metadata cannot change
    /// without MediaPropertiesChanged waking us" only holds while the
    /// SELECTED session's handlers are live — degraded to pure polling (no
    /// SessionWatch) or inside a failed-attach window, the heartbeat's full
    /// marshal is back to being the only thing that catches a track change.
    pub fn watching(&self) -> Option<&str> {
        self.watched.as_ref().map(|(_, id, _)| id.as_str())
    }
}

impl Drop for SessionWatch {
    fn drop(&mut self) {
        let [current, sessions] = self.manager_tokens;
        let _ = self.manager.RemoveCurrentSessionChanged(current);
        let _ = self.manager.RemoveSessionsChanged(sessions);
        if let Some((session, _, [props, play])) = self.watched.take() {
            let _ = session.RemoveMediaPropertiesChanged(props);
            let _ = session.RemovePlaybackInfoChanged(play);
        }
    }
}

fn player_kind(app_id: &str) -> &'static str {
    let id = app_id.to_lowercase();
    if id.contains("applemusic") {
        "apple_music"
    } else if id.contains("spotify") {
        "spotify"
    } else {
        "other"
    }
}

/// The track identity hash — shared vocabulary across the app: the art cache
/// key, the emitted art_id's key prefix, AND history.rs's entry/thumb key
/// (posClock keys on the same raw tuple frontend-side). Album and duration
/// are deliberately NOT included (that's the lyrics key).
///
/// DefaultHasher's algorithm is not guaranteed stable across Rust releases,
/// and history.rs persists these keys (entry `key`, thumb filenames). A
/// toolchain bump that changes it costs only cosmetics — old thumbs stop
/// resolving (glyph fallback, eviction cleans them up) while entry data stays
/// intact — so we accept it; switch to a fixed hasher if keys ever gain a
/// load-bearing cross-version meaning.
pub(crate) fn ident_key(app_id: &str, title: &str, artist: &str) -> String {
    let mut h = DefaultHasher::new();
    (app_id, title, artist).hash(&mut h);
    format!("{:x}", h.finish())
}

/// True when `key`/`album` is the same song as `prev` (the last observed
/// identity key and album) from another release: the single picked from
/// Search while the album version played, a remaster, a compilation copy.
/// Everything keyed on ident_key (the art cache, the Spotify enrichment
/// read) treats that as no change at all, so the first release's cover
/// stuck for the whole listen (Thien, 2026-11-09). Both albums must be
/// non-empty: a failed or partial properties read must not look like a
/// switch.
pub(crate) fn is_release_switch(prev: Option<&(String, String)>, key: &str, album: &str) -> bool {
    matches!(prev, Some((k, a)) if k == key && !a.is_empty() && !album.is_empty() && a != album)
}

/// Cheap content fingerprint for probe comparisons: length + first/last ~1KB.
/// Deliberately NOT a full-image hash — probing runs every poll for a few
/// seconds and must not re-encode or re-hash whole covers.
fn art_fingerprint(bytes: &[u8]) -> u64 {
    let mut h = DefaultHasher::new();
    bytes.len().hash(&mut h);
    let k = bytes.len().min(1024);
    bytes[..k].hash(&mut h);
    bytes[bytes.len() - k..].hash(&mut h);
    h.finish()
}

/// Read the session thumbnail into raw bytes + mime. Best-effort: any failure
/// → None. ReadAsync may return FEWER bytes than requested (that was shipping
/// truncated images that failed to decode) — loop until the stream is drained.
fn read_art_bytes(session: &Session) -> Option<(Vec<u8>, String)> {
    const CHUNK: u32 = 262_144;
    let props = session
        .TryGetMediaPropertiesAsync()
        .ok()
        .and_then(|op| wait_op(op, OP_TIMEOUT_MS, Stage::MediaProps))?;
    set_stage(Stage::Thumbnail);
    let thumb = props.Thumbnail();
    set_stage(Stage::Idle);
    let stream = thumb
        .ok()?
        .OpenReadAsync()
        .ok()
        .and_then(|op| wait_op(op, ART_TIMEOUT_MS, Stage::ArtOpen))?;
    set_stage(Stage::Thumbnail);
    let size = stream.Size();
    set_stage(Stage::Idle);
    let size = size.ok()?;
    if size == 0 || size > 8_000_000 {
        return None;
    }
    // Apple Music reports a comma-separated LIST ("image/jpeg,image/jpe,image/jpg");
    // commas are invalid inside a data: URL mime — take the first entry only.
    let mime = stream
        .ContentType()
        .map(|h| h.to_string())
        .ok()
        .and_then(|m| m.split(',').next().map(|s| s.trim().to_string()))
        .filter(|m| m.starts_with("image/"))
        .unwrap_or_else(|| "image/jpeg".into());
    let mut bytes: Vec<u8> = Vec::with_capacity(size as usize);
    while (bytes.len() as u64) < size {
        // Cap the final request to the declared remainder — some streams are
        // views into a larger backing store and would return trailing garbage.
        let want = CHUNK.min((size - bytes.len() as u64) as u32);
        let chunk = Buffer::Create(want).ok()?;
        let chunk = stream
            .ReadAsync(&chunk, want, InputStreamOptions::ReadAhead)
            .ok()
            .and_then(|op| wait_op_progress(op, ART_TIMEOUT_MS, Stage::ArtRead))?;
        let len = chunk.Length().ok()? as usize;
        if len == 0 {
            break; // stream ended early — bail below if incomplete
        }
        let reader = DataReader::FromBuffer(&chunk).ok()?;
        let mut part = vec![0u8; len];
        reader.ReadBytes(&mut part).ok()?;
        bytes.extend_from_slice(&part);
    }
    if (bytes.len() as u64) < size {
        return None;
    }
    bytes.truncate(size as usize);
    Some((bytes, mime))
}

fn art_data_url(bytes: &[u8], mime: &str) -> String {
    format!("data:{};base64,{}", mime, B64.encode(bytes))
}

fn none_now() -> NowPlaying {
    NowPlaying {
        player: "none".into(),
        status: "none".into(),
        ..Default::default()
    }
}

/// Metadata + status + raw timeline for a session — everything but art.
/// Shared by snapshot() (which adds the art pipeline) and history_probe()
/// (the hidden-window history feed, which must do zero art work). Returns
/// the payload with art_id None.
fn base_snapshot(session: &Session) -> NowPlaying {
    set_stage(Stage::SessionId);
    let app_id = session.SourceAppUserModelId();
    set_stage(Stage::Idle);
    let app_id = app_id.map(|h| h.to_string()).unwrap_or_default();
    let player = player_kind(&app_id).to_string();

    let props = session
        .TryGetMediaPropertiesAsync()
        .ok()
        .and_then(|op| wait_op(op, OP_TIMEOUT_MS, Stage::MediaProps));
    // Property getters marshal off the fetched proxy too — same stage.
    set_stage(Stage::MediaProps);
    let (mut title, mut artist, mut album, media_kind) = match props {
        Some(p) => (
            p.Title().map(|h| h.to_string()).unwrap_or_default(),
            p.Artist().map(|h| h.to_string()).unwrap_or_default(),
            p.AlbumTitle().map(|h| h.to_string()).unwrap_or_default(),
            // MediaPlaybackType — informational. History's music gate is
            // the Apple Music / Spotify player allowlist; this kind only
            // drops video/image from those apps. Browsers/YouTube often
            // report Music(1) for anime and other video, so the kind alone
            // is not a music signal. Nullable: a null IReference, read
            // error, or Unknown(0) all fall to "unknown". Match the
            // numeric tuple like playback_info's PlaybackStatus(4).
            match p.PlaybackType().ok().and_then(|r| r.Value().ok()) {
                Some(MediaPlaybackType(1)) => "music",
                Some(MediaPlaybackType(2)) => "video",
                Some(MediaPlaybackType(3)) => "image",
                _ => "unknown",
            }
            .to_string(),
        ),
        // Non-empty here too, so "" stays the pre-feature legacy sentinel.
        None => (
            String::new(),
            String::new(),
            String::new(),
            "unknown".into(),
        ),
    };
    set_stage(Stage::Idle);
    // Apple Music packs "artist — album" into the artist field (matrix quirk #5).
    if player == "apple_music" && album.is_empty() {
        if let Some((a, b)) = artist.split_once(" — ") {
            album = b.trim().to_string();
            artist = a.trim().to_string();
        }
    }
    if title.is_empty() && artist.is_empty() {
        title = "Unknown".into();
    }

    let (status, can_seek) = playback_info(session);
    let (mut position_ms, duration_ms, position_at_ms) = raw_timeline(session);
    if duration_ms > 0 {
        position_ms = position_ms.clamp(0, duration_ms);
    }

    NowPlaying {
        app_id,
        player,
        title,
        artist,
        album,
        status: status.to_string(),
        position_ms,
        duration_ms,
        position_at_ms,
        can_seek,
        art_id: None,
        media_kind,
    }
}

/// Art-free observation for the history tracker while the window is hidden —
/// the ONE narrow exception to "the media loop does no work while hidden"
/// (~5s cadence, no art marshal, no emit; see lib.rs's media loop).
pub fn history_probe() -> NowPlaying {
    match current_session() {
        Some(session) => base_snapshot(&session),
        None => none_now(),
    }
}

/// Snapshot the current session into a NowPlaying payload, stamping art_id
/// from the art cache. Never blocks on a thumbnail read: a new (app, title,
/// artist) key is claimed as Pending (art_id None) and the media loop's
/// art_pump runs the read off the emit path — every emit_now caller gets the
/// metadata-first behavior with no special cases.
pub fn snapshot(art_cache: &ArtCache) -> NowPlaying {
    // Dev sim-wedge: fake a hung WinRT call, media-loop thread only (see
    // simulate_wedge — seed/transport snapshots must stay live, like the
    // real incident).
    #[cfg(debug_assertions)]
    if IS_MEDIA_LOOP.with(|f| f.get()) {
        let remaining = SIM_WEDGE_UNTIL_MS.load(Ordering::Relaxed) - now_ms();
        if remaining > 0 {
            set_stage(Stage::SimWedge);
            std::thread::sleep(Duration::from_millis(remaining as u64));
            set_stage(Stage::Idle);
        }
    }
    let Some(session) = current_session() else {
        return none_now();
    };
    let mut np = base_snapshot(&session);

    // Every track claims its key, thumbnail or not. A track that showed no
    // thumbnail at its first look used to claim nothing, so nothing ever
    // read it again unless the player's change event for the late cover
    // reached us; when that event was missed the song kept the glyph to the
    // end. A claimed key with no thumbnail fails its read cheaply (no stream
    // to open) and rides the same probe window and retry backoff as any
    // missing cover, which picks up a cover the player attaches late.
    let key = ident_key(&np.app_id, &np.title, &np.artist);
    let mut cache = lock_art(art_cache);
    np.art_id = match cache.as_ref() {
        Some(state) if state.key() == key => state.art_id(),
        // New key: claim it as Pending and emit metadata-first. Racing
        // snapshots (poll thread + hotkey/command emit_now) both see the
        // other's claim under the lock, so one claim wins; art_pump
        // resolves it.
        _ => {
            *cache = Some(ArtState::Pending {
                key,
                first_seen_ms: now_ms(),
                claim: next_claim(),
            });
            None
        }
    };
    np
}

/// A finished thumbnail read, reduced to what the cache stores.
struct ArtRead {
    fingerprint: u64,
    url: String,
}

/// The cache stage art_pump sampled under the lock before its unlocked
/// stream read — the compare-and-set token for the re-lock. A read whose
/// sample no longer matches the slot (the key changed in flight, or the
/// stage advanced) is dropped: the newer key's own pipeline owns the cache.
#[derive(Clone, Copy)]
enum ArtSample {
    Pending,
    Probe { rev: u32, fingerprint: Option<u64> },
}

/// Pure state transition for a completed art read (read None = the read
/// failed) finishing at `now`. Returns true when the emitted art_id changed,
/// i.e. the caller owes the frontend a follow-up emit.
fn apply_art_read(
    slot: &mut Option<ArtState>,
    key: &str,
    sampled: ArtSample,
    read: Option<ArtRead>,
    now: i64,
) -> bool {
    match (slot.as_mut(), sampled) {
        // Deferred first read: Pending → Cached at rev 0. A failed read is
        // cached too (url None, art_id stays None — nothing to emit); probe
        // re-reads inside the window, then the retry backoff, get to
        // upgrade it.
        (
            Some(ArtState::Pending {
                key: k,
                first_seen_ms,
                claim,
            }),
            ArtSample::Pending,
        ) if k == key => {
            let first_seen_ms = *first_seen_ms;
            let claim = *claim;
            let present = read.is_some();
            let (url, fingerprint) = match read {
                Some(r) => (Some(r.url), Some(r.fingerprint)),
                None => (None, None),
            };
            *slot = Some(ArtState::Cached {
                key: key.to_string(),
                claim,
                rev: 0,
                url,
                fingerprint,
                first_seen_ms,
                settled: false,
                retry_at_ms: (!present).then_some(now + ART_RETRY_BACKOFF_MS[0]),
                misses: 0,
                recheck_at_ms: None,
                rechecks: 0,
            });
            present
        }
        (
            Some(ArtState::Cached {
                key: k,
                rev,
                url,
                fingerprint,
                settled,
                first_seen_ms,
                retry_at_ms,
                misses,
                recheck_at_ms,
                rechecks,
                ..
            }),
            ArtSample::Probe {
                rev: sampled_rev,
                fingerprint: sampled_fp,
            },
        ) if k == key && *rev == sampled_rev => {
            // A late re-check of a present cover was due: this read spends it
            // whatever it finds, so a failing stream can't re-read every beat.
            let rechecking = url.is_some() && recheck_at_ms.is_some_and(|t| now >= t);
            match read {
                // Failed probe read = no information — keep the cached entry
                // (don't drop a good image on a transient failure), keep
                // probing. A cover still missing past the window backs off
                // instead of re-reading every beat, and eventually stops.
                None => {
                    if url.is_none() && now - *first_seen_ms >= ART_PROBE_WINDOW_MS {
                        *misses = misses.saturating_add(1);
                        *retry_at_ms = ART_RETRY_BACKOFF_MS
                            .get(*misses as usize)
                            .filter(|_| *misses < ART_MAX_MISSES)
                            .map(|wait| now + wait);
                    }
                    if rechecking {
                        *rechecks = rechecks.saturating_add(1);
                        *recheck_at_ms = next_recheck(*first_seen_ms, *rechecks, now);
                    }
                    false
                }
                // Two consecutive reads with identical bytes: settled, at any
                // rev — a correct first read stops after this confirming read
                // instead of running out the 10s window. A settled cover
                // still gets the late re-checks (ART_RECHECK_AT_MS).
                Some(r) if sampled_fp == Some(r.fingerprint) => {
                    if rechecking {
                        *rechecks = rechecks.saturating_add(1);
                    }
                    *settled = true;
                    *recheck_at_ms = next_recheck(*first_seen_ms, *rechecks, now);
                    false
                }
                // Bytes changed under the same key — the pinned image was
                // stale (or this change IS the stale-to-fresh transition).
                // Bump rev so the emitted art_id changes and the frontend
                // re-fetches; stay unsettled so the next read must confirm
                // stability. A change found after the probe window (a late
                // re-check, a missing cover's retry) re-opens the window so
                // that confirming read happens too.
                Some(r) => {
                    *rev += 1;
                    *url = Some(r.url);
                    *fingerprint = Some(r.fingerprint);
                    *settled = false;
                    *retry_at_ms = None;
                    *recheck_at_ms = None;
                    if rechecking {
                        *rechecks = rechecks.saturating_add(1);
                    }
                    if now - *first_seen_ms >= ART_PROBE_WINDOW_MS {
                        *first_seen_ms = now;
                    }
                    true
                }
            }
        }
        // Key or stage moved on while the read was in flight — drop the
        // result; stamping it would file one track's art under another's id.
        _ => false,
    }
}

/// When the next timed late re-check of a present cover is due: the first
/// ART_RECHECK_AT_MS point still ahead of `now`, while the per-track budget
/// lasts. None = no more timed re-checks.
fn next_recheck(first_seen_ms: i64, rechecks: u8, now: i64) -> Option<i64> {
    if rechecks >= ART_MAX_RECHECKS {
        return None;
    }
    ART_RECHECK_AT_MS
        .iter()
        .map(|at| first_seen_ms + at)
        .find(|t| *t > now)
}

/// Media-loop art pump: runs the deferred first read for a Pending key, the
/// distrust-window probe re-reads, and the backoff re-reads of a missing
/// cover, entirely off the emit path. Called right after emit_now with the
/// payload it returned (`now` names the key the read is for). Returns true when the cached art_id changed — the
/// caller re-emits so the frontend gets the same payload with art_id set.
///
/// Runs ONLY on the media loop thread, right after the emit: single-flight
/// per key for free (one thread, sequential reads), byte-level cache writes
/// stay single-writer, and the loop's stage telemetry covers the read. The
/// cost is that a slow read delays the next heartbeat tick — bounded by
/// wait_op's 3s-per-chunk timeout, the same bound snapshot() itself carried
/// when the read sat on the emit path.
///
/// The lock is never held across the stream read (media_art shares it):
/// sample under the lock, read unlocked, re-lock and compare-and-set.
pub fn art_pump(cache: &ArtCache, now: &NowPlaying) -> bool {
    let key = ident_key(&now.app_id, &now.title, &now.artist);
    // The sample, plus how long ago the song was first seen (for the log).
    let sampled = {
        let slot = lock_art(cache);
        let at = now_ms();
        match slot.as_ref() {
            Some(s) if s.key() == key && s.read_due(at) => Some(match s {
                ArtState::Pending { .. } => (ArtSample::Pending, 0),
                ArtState::Cached {
                    rev,
                    fingerprint,
                    first_seen_ms,
                    ..
                } => (
                    ArtSample::Probe {
                        rev: *rev,
                        fingerprint: *fingerprint,
                    },
                    at - first_seen_ms,
                ),
            }),
            _ => None,
        }
    };
    let Some((sampled, age_ms)) = sampled else {
        return false;
    };
    let read = current_session()
        .and_then(|s| read_art_bytes(&s))
        .map(|(bytes, mime)| ArtRead {
            fingerprint: art_fingerprint(&bytes),
            url: art_data_url(&bytes, &mime),
        });
    let landed = read.is_some();
    let mut slot = lock_art(cache);
    let changed = apply_art_read(&mut slot, &key, sampled, read, now_ms());
    // A missing or stale cover is the art outcome a user notices — leave a
    // trail in pulse.log for each end of it (a read dropped for a newer key
    // has nothing to report).
    if let Some(ArtState::Cached {
        url,
        retry_at_ms,
        misses,
        ..
    }) = slot.as_ref().filter(|s| s.key() == key)
    {
        match sampled {
            ArtSample::Probe {
                fingerprint: None, ..
            } if changed => {
                log::info!("media: album art arrived on a re-read after a failed first read");
            }
            ArtSample::Probe {
                fingerprint: Some(_),
                ..
            } if changed && age_ms >= ART_PROBE_WINDOW_MS => {
                log::info!(
                    "media: album art changed {}s into the song (late re-check replaced a stale cover)",
                    age_ms / 1000
                );
            }
            _ if !landed && url.is_none() && retry_at_ms.is_none() => {
                log::info!(
                    "media: album art still missing after {misses} re-reads; giving up (the player offered no readable cover)"
                );
            }
            _ => {}
        }
    }
    changed
}

/// Re-open art distrust on a media-properties wake inside the probe window.
/// The settle rule can latch a stale-but-stable first capture: Apple Music
/// attaches the new thumbnail seconds after the metadata, so two early reads
/// both see the OLD cover and settle on it — and the attach announces itself
/// as exactly the MediaPropertiesChanged wake this rides. Un-settling lets
/// the next art_pump catch the byte change (rev bump → follow-up emit).
///
/// Past the window the wake still makes one re-read due at any age, since a
/// thumbnail the player attaches late (after its own download) announces
/// itself the same way: a MISSING cover retries (bounded per track by
/// ART_MAX_MISSES), and a present cover gets a late re-check (bounded by
/// ART_MAX_RECHECKS, so pause/play wake spam costs a few reads at most).
pub fn art_rearm(cache: &ArtCache) {
    rearm_art(&mut lock_art(cache), now_ms());
}

fn rearm_art(slot: &mut Option<ArtState>, now: i64) {
    if let Some(ArtState::Cached {
        settled,
        first_seen_ms,
        url,
        retry_at_ms,
        misses,
        recheck_at_ms,
        rechecks,
        ..
    }) = slot.as_mut()
    {
        let in_window = now - *first_seen_ms < ART_PROBE_WINDOW_MS;
        if *settled && in_window {
            *settled = false;
        }
        if url.is_none() && *misses < ART_MAX_MISSES {
            *retry_at_ms = Some(now);
        }
        if url.is_some() && !in_window && *rechecks < ART_MAX_RECHECKS {
            *recheck_at_ms = Some(now);
        }
    }
}

/// Re-open art distrust for `key` on a release switch (is_release_switch).
/// The thumbnail changed but the key did not, so a settled entry would never
/// read it again: restart the probe window as if the key were new. The
/// cached image stays up until the probe read replaces it (rev bump → the
/// frontend re-fetches), so nothing blanks in between. A missing cover gets
/// a fresh retry budget. Media loop only, like art_pump.
pub fn art_reopen(cache: &ArtCache, key: &str) {
    reopen_art(&mut lock_art(cache), key, now_ms());
}

fn reopen_art(slot: &mut Option<ArtState>, key: &str, now: i64) {
    if let Some(ArtState::Cached {
        key: k,
        settled,
        first_seen_ms,
        url,
        retry_at_ms,
        misses,
        recheck_at_ms,
        rechecks,
        ..
    }) = slot.as_mut()
    {
        if k == key {
            *settled = false;
            *first_seen_ms = now;
            *recheck_at_ms = None;
            *rechecks = 0;
            if url.is_none() {
                *misses = 0;
                *retry_at_ms = Some(now);
            }
        }
    }
}

/// Convert the raw timeline ticks (Position TimeSpan, LastUpdatedTime
/// FILETIME) to the emitted (position_ms, position_at_ms) pair. THE one
/// conversion, shared by raw_timeline (every full snapshot) and the media
/// loop's position-only reuse path (which derives the pair from tick_key's
/// raw ticks) — two copies would let the reused pair drift from what a full
/// snapshot would have emitted this beat. Updated ticks 0 covers both "read
/// failed" and "never stamped"; it converts to the documented position_at_ms
/// sentinel 0, never the negative FILETIME-epoch artifact.
pub fn position_pair_from_ticks(position_ticks: i64, updated_ticks: i64) -> (i64, i64) {
    let position_at_ms = if updated_ticks == 0 {
        0
    } else {
        updated_ticks / TICKS_PER_MS - FILETIME_EPOCH_OFFSET_MS
    };
    (position_ticks / TICKS_PER_MS, position_at_ms)
}

/// Raw GSMTC timeline triple: (position_ms, duration_ms, last_updated_unix_ms).
/// Deliberately NO staleness projection — re-projecting each snapshot is what
/// let Apple Music's 1s-quantized pushes land behind the previous projection
/// (the lyric flash-back), and the old out-of-range fallback to the raw
/// position was a second regression source. last_updated is 0 when the player
/// never stamped the timeline.
fn raw_timeline(session: &Session) -> (i64, i64, i64) {
    set_stage(Stage::Timeline);
    let t = session.GetTimelineProperties();
    set_stage(Stage::Idle);
    let Ok(t) = t else {
        return (0, 0, 0);
    };
    let pos_ticks = t.Position().map(|d| d.Duration).unwrap_or(0);
    let end = t.EndTime().map(|d| d.Duration / TICKS_PER_MS).unwrap_or(0);
    let updated_ticks = t.LastUpdatedTime().map(|d| d.UniversalTime).unwrap_or(0);
    let (pos, updated) = position_pair_from_ticks(pos_ticks, updated_ticks);
    (pos, end, updated)
}

/// (status, can_seek) from ONE GetPlaybackInfo read — snapshot used to fetch
/// it twice (status, then capability).
fn playback_info(session: &Session) -> (&'static str, bool) {
    set_stage(Stage::PlaybackInfo);
    let info = session.GetPlaybackInfo();
    let out = match info {
        Err(_) => ("stopped", false),
        Ok(info) => {
            let status = match info.PlaybackStatus() {
                Ok(PlaybackStatus(4)) => "playing",
                Ok(PlaybackStatus(5)) => "paused",
                _ => "stopped",
            };
            let can_seek = info
                .Controls()
                .and_then(|c| c.IsPlaybackPositionEnabled())
                .unwrap_or(false);
            (status, can_seek)
        }
    };
    set_stage(Stage::Idle);
    out
}

fn playback_status(session: &Session) -> &'static str {
    playback_info(session).0
}

/// The SELECTED session's player bucket ("apple_music"|"spotify"|"other"|
/// "none") — the queue-aware skip's gate (session IDs only, no metadata
/// marshal).
pub fn current_player() -> &'static str {
    match current_session() {
        Some(s) => s
            .SourceAppUserModelId()
            .map(|h| player_kind(&h.to_string()))
            .unwrap_or("other"),
        None => "none",
    }
}

/// Cheap heartbeat probe: (app_id, timeline Position + LastUpdatedTime ticks,
/// status). The media loop skips the full snapshot (metadata marshal + art
/// work + emit) when this hasn't moved since the previous tick, and when ONLY
/// the timeline pair moved it republishes the last emitted payload with the
/// fresh pair instead of marshaling (see plan_beat) — Apple Music floors
/// position to 1s, so a full marshal per tick meant waking the player process
/// every second for the length of every song. Position is included on its own
/// because a player may move it without re-stamping LastUpdatedTime
/// (unverified for programmatic Spotify seeks) — the post-seek UI bound must
/// stay one heartbeat, not one push cadence. Metadata-only changes still
/// snapshot: MediaPropertiesChanged wakes force one.
///
/// The last field is the timeline's EndTime (duration, ms). It is the one
/// metadata field that does NOT announce itself: a skip's properties event
/// can snapshot before the player restamps its timeline, so the first
/// payload may carry the previous track's duration. Without it here, the
/// correction looked like a position-only delta once art probing settled,
/// and the reuse path republished the stale duration for the whole track.
pub type TickKey = (String, i64, i64, &'static str, i64);

pub fn tick_key() -> Option<TickKey> {
    let session = current_session()?;
    set_stage(Stage::SessionId);
    let app_id = session.SourceAppUserModelId();
    set_stage(Stage::Idle);
    let app_id = app_id.map(|h| h.to_string()).unwrap_or_default();
    set_stage(Stage::Timeline);
    let timeline = session.GetTimelineProperties();
    set_stage(Stage::Idle);
    let (position, updated, end_ms) = timeline
        .map(|t| {
            (
                t.Position().map(|d| d.Duration).unwrap_or(0),
                t.LastUpdatedTime().map(|d| d.UniversalTime).unwrap_or(0),
                t.EndTime().map(|d| d.Duration / TICKS_PER_MS).unwrap_or(0),
            )
        })
        .unwrap_or((0, 0, 0));
    Some((app_id, position, updated, playback_status(&session), end_ms))
}

/// True while the art pipeline needs the media loop to run full snapshots
/// (where art_pump lives): a Pending key waiting for its deferred first
/// read, an unsettled Cached entry inside the distrust window (art_pump
/// re-reads each tick then), a missing cover whose retry is due, or a late
/// re-check that is due — the same ArtState::read_due rule art_pump samples
/// with. Settled or window-expired Cached entries stop forcing snapshots
/// between retries and re-checks.
/// Pending probes REGARDLESS of age: a key claimed by an off-loop snapshot (hotkey emit
/// while hidden) can outlive the window before the loop ever pumps it, and
/// the position-only reuse path would otherwise starve that first read
/// forever — pre-reuse, the position-forced full snapshots healed it by
/// accident.
pub fn art_probing(cache: &ArtCache) -> bool {
    lock_art(cache)
        .as_ref()
        .is_some_and(|e| e.read_due(now_ms()))
}

/// What the media loop's heartbeat does this beat (see plan_beat).
#[derive(Debug, PartialEq)]
pub enum BeatAction {
    /// Nothing moved — no snapshot, no emit.
    Skip,
    /// Only the raw timeline pair moved and the last emitted payload is
    /// reusable: republish it with a fresh position pair (lib.rs
    /// emit_position_refresh), no metadata marshal, no art_pump.
    ReusePosition,
    /// Full snapshot: metadata marshal, emit, art_pump.
    Snapshot,
}

/// The heartbeat escalation decision, pure so the branch is testable.
/// `last_payload` summarizes the last payload actually emitted, as
/// (app_id, status); None = nothing emitted yet. `subscribed` = the tick's
/// session is the one SessionWatch currently holds handlers on.
///
/// Reusing on a position-only delta is sound because metadata cannot change
/// without MediaPropertiesChanged firing, and that wake sets `force` before
/// the next beat; status is part of the tick itself. Every other delta
/// escalates to the full marshal:
/// - `force` (event wakes, first beat after launch/show) and `probing` (the
///   art pipeline needs the full path — art_pump only runs there).
/// - Session appear/vanish (either tick None), or an app_id/status delta.
/// - A duration (EndTime) delta: the late timeline of a skip (see TickKey).
/// - A missing or mismatched last payload: a session that vanished and came
///   back must re-marshal, and an empty app_id is never trusted as identity.
/// - `subscribed` false: without live handlers the reuse premise is gone —
///   a track auto-advance would republish stale metadata under fresh
///   positions for the rest of playback. The heartbeat marshal is the
///   pre-reuse safety net ("missed events are never fatal"); keep it.
pub fn plan_beat(
    tick: Option<&TickKey>,
    last_tick: Option<&TickKey>,
    force: bool,
    probing: bool,
    subscribed: bool,
    last_payload: Option<(&str, &str)>,
) -> BeatAction {
    if force || probing {
        return BeatAction::Snapshot;
    }
    if tick == last_tick {
        return BeatAction::Skip;
    }
    let (Some((app_id, _, _, status, end)), Some((last_app, _, _, last_status, last_end))) =
        (tick, last_tick)
    else {
        return BeatAction::Snapshot;
    };
    let position_only =
        !app_id.is_empty() && app_id == last_app && status == last_status && end == last_end;
    let payload_matches =
        last_payload.is_some_and(|(p_app, p_status)| p_app == app_id && p_status == *status);
    if position_only && payload_matches && subscribed {
        BeatAction::ReusePosition
    } else {
        BeatAction::Snapshot
    }
}

pub fn play_pause() -> bool {
    current_session()
        .and_then(|s| s.TryTogglePlayPauseAsync().ok())
        .and_then(|op| wait_op(op, OP_TIMEOUT_MS, Stage::Transport))
        .unwrap_or(false)
}

pub fn next() -> bool {
    current_session()
        .and_then(|s| s.TrySkipNextAsync().ok())
        .and_then(|op| wait_op(op, OP_TIMEOUT_MS, Stage::Transport))
        .unwrap_or(false)
}

pub fn prev() -> bool {
    current_session()
        .and_then(|s| s.TrySkipPreviousAsync().ok())
        .and_then(|op| wait_op(op, OP_TIMEOUT_MS, Stage::Transport))
        .unwrap_or(false)
}

/// Absolute seek. Returns false when the session is gone or refuses the call.
/// NOTE: Apple Music returns true and does nothing — callers should treat the
/// bool as "command delivered", not "seek happened" (matrix finding #3).
pub fn seek_abs_ms(target_ms: i64) -> bool {
    let Some(session) = current_session() else {
        return false;
    };
    let target = target_ms.max(0) * TICKS_PER_MS;
    session
        .TryChangePlaybackPositionAsync(target)
        .ok()
        .and_then(|op| wait_op(op, OP_TIMEOUT_MS, Stage::Transport))
        .unwrap_or(false)
}

/// Relative seek anchored on a locally projected position (Spotify's raw
/// reported position can be ~5s behind what the user hears), clamped to the
/// track bounds. This projection is the ONE left in Rust and it never reaches
/// the UI — global hotkeys land here without passing through the frontend, so
/// the ±10s anchor must be computed on this side.
pub fn seek_rel_ms(delta_ms: i64) -> bool {
    let Some(session) = current_session() else {
        return false;
    };
    let (pos, end, updated) = raw_timeline(&session);
    let staleness = now_ms() - updated;
    let pos = if playback_status(&session) == "playing" && (0..30_000).contains(&staleness) {
        pos + staleness
    } else {
        pos
    };
    let end = if end > 0 { end } else { i64::MAX };
    seek_abs_ms((pos + delta_ms).clamp(0, end))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Captured 2026-10-03: Windows selected Claude's Federer YouTube video
    // while Spotify.exe had a live music session. Clicks/playback must never
    // outrank an available music app, including when that app is paused.
    #[test]
    fn session_priority_spotify_beats_video_regardless_of_order_or_status() {
        for status in ["playing", "paused", "stopped", "unknown"] {
            let mut sessions = vec![
                ("Claude_pzs8sxrjxfjjc!Claude".into(), "video"),
                ("Spotify.exe".into(), status),
            ];
            for _ in 0..2 {
                assert_eq!(choose_session(&sessions, || Some("video")), Some(status));
                sessions.reverse();
            }
        }
    }

    #[test]
    fn session_priority_apple_music_beats_video_even_when_paused() {
        let sessions = vec![
            ("chrome.exe".into(), "playing video"),
            ("AppleInc.AppleMusic_win!App".into(), "paused music"),
        ];
        assert_eq!(
            choose_session(&sessions, || Some("playing video")),
            Some("paused music")
        );
    }

    #[test]
    fn session_priority_spotify_beats_apple_music_without_consulting_windows() {
        let sessions = vec![
            ("AppleInc.AppleMusic_win!App".into(), "playing Apple Music"),
            ("SPOTIFY.EXE".into(), "paused Spotify"),
        ];
        assert_eq!(
            choose_session(&sessions, || panic!("music needs no OS-current lookup")),
            Some("paused Spotify")
        );
    }

    #[test]
    fn session_priority_falls_back_to_windows_only_without_music() {
        let sessions = vec![("chrome.exe".into(), "video")];
        assert_eq!(choose_session(&sessions, || Some("video")), Some("video"));
        assert_eq!(choose_session(&sessions, || None), None);
        assert_eq!(choose_session::<&str>(&[], || Some("video")), Some("video"));
        assert_eq!(choose_session::<&str>(&[], || None), None);
    }

    #[test]
    fn session_priority_is_stable_for_multiple_sessions_from_the_same_player() {
        let mut sessions = vec![
            ("Spotify.Z".into(), "second"),
            ("Spotify.A".into(), "first"),
        ];
        assert_eq!(choose_session(&sessions, || Some("video")), Some("first"));
        sessions.reverse();
        assert_eq!(choose_session(&sessions, || Some("video")), Some("first"));
    }

    /// Manual integration regression for the reported Spotify + tennis-video
    /// incident. Run with Spotify open while Windows has selected another app.
    #[test]
    #[ignore = "requires a live Spotify GSMTC session"]
    fn live_spotify_stays_selected_when_windows_points_elsewhere() {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(
                None,
                windows::Win32::System::Com::COINIT_MULTITHREADED,
            );
        }
        let mgr = manager().expect("GSMTC manager");
        let spotify = mgr
            .GetSessions()
            .expect("live sessions")
            .into_iter()
            .find(|s| {
                s.SourceAppUserModelId()
                    .map(|id| player_kind(&id.to_string()) == "spotify")
                    .unwrap_or(false)
            })
            .expect("open Spotify before running this test");
        let expected = spotify.SourceAppUserModelId().unwrap().to_string();
        let os_current = mgr
            .GetCurrentSession()
            .ok()
            .and_then(|s| s.SourceAppUserModelId().ok())
            .map(|id| id.to_string());
        let selected = current_session()
            .expect("Palette's selected session")
            .SourceAppUserModelId()
            .unwrap()
            .to_string();
        println!("Windows current: {os_current:?}; Palette selected: {selected}");
        assert_eq!(selected, expected);
        assert_eq!(current_player(), "spotify");
        assert_eq!(tick_key().unwrap().0, expected);
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut watch = SessionWatch::new(tx).expect("session watcher");
        watch.resubscribe(true);
        assert_eq!(watch.watching(), Some(expected.as_str()));
    }

    fn read(fp: u64) -> Option<ArtRead> {
        Some(ArtRead {
            fingerprint: fp,
            url: format!("data:image/jpeg;base64,fp{fp}"),
        })
    }

    fn pending(key: &str) -> Option<ArtState> {
        Some(ArtState::Pending {
            key: key.into(),
            first_seen_ms: now_ms(),
            claim: 0,
        })
    }

    fn cached(key: &str, rev: u32, fp: Option<u64>, settled: bool) -> Option<ArtState> {
        Some(ArtState::Cached {
            key: key.into(),
            claim: 0,
            rev,
            url: fp.map(|f| format!("data:image/jpeg;base64,fp{f}")),
            fingerprint: fp,
            first_seen_ms: now_ms(),
            settled,
            retry_at_ms: None,
            misses: 0,
            recheck_at_ms: None,
            rechecks: 0,
        })
    }

    fn state(slot: &Option<ArtState>) -> (u32, Option<u64>, bool) {
        match slot.as_ref().expect("cached state") {
            ArtState::Cached {
                rev,
                fingerprint,
                settled,
                ..
            } => (*rev, *fingerprint, *settled),
            ArtState::Pending { .. } => panic!("expected Cached"),
        }
    }

    #[test]
    fn pending_first_read_lands_at_rev_zero_and_emits() {
        let mut slot = pending("a");
        assert!(apply_art_read(
            &mut slot,
            "a",
            ArtSample::Pending,
            read(7),
            now_ms()
        ));
        assert_eq!(state(&slot), (0, Some(7), false));
        assert_eq!(
            slot.as_ref().unwrap().art_id().as_deref(),
            Some("a:0.0"),
            "first landed read emits the rev-0 id"
        );
    }

    #[test]
    fn identical_probe_reads_settle_at_rev_zero_and_stop_probing() {
        let mut slot = pending("a");
        apply_art_read(&mut slot, "a", ArtSample::Pending, read(7), now_ms());
        let emit = apply_art_read(
            &mut slot,
            "a",
            ArtSample::Probe {
                rev: 0,
                fingerprint: Some(7),
            },
            read(7),
            now_ms(),
        );
        assert!(!emit, "settling changes no art_id");
        assert_eq!(state(&slot), (0, Some(7), true));
        let cache = ArtCache(Mutex::new(slot));
        assert!(!art_probing(&cache), "settled stops the forced snapshots");
    }

    #[test]
    fn byte_change_bumps_rev_and_requires_one_more_stable_read() {
        let mut slot = cached("a", 0, Some(7), false);
        let emit = apply_art_read(
            &mut slot,
            "a",
            ArtSample::Probe {
                rev: 0,
                fingerprint: Some(7),
            },
            read(9),
            now_ms(),
        );
        assert!(emit, "a rev bump owes the frontend a follow-up emit");
        assert_eq!(state(&slot), (1, Some(9), false));
        assert_eq!(slot.as_ref().unwrap().art_id().as_deref(), Some("a:0.1"));
        {
            let cache = ArtCache(Mutex::new(slot.take()));
            assert!(art_probing(&cache), "re-armed after the change");
            slot = cache.0.into_inner().unwrap();
        }
        let emit = apply_art_read(
            &mut slot,
            "a",
            ArtSample::Probe {
                rev: 1,
                fingerprint: Some(9),
            },
            read(9),
            now_ms(),
        );
        assert!(!emit);
        assert_eq!(state(&slot), (1, Some(9), true));
    }

    #[test]
    fn failed_probe_read_keeps_state_and_keeps_probing() {
        let mut slot = cached("a", 0, Some(7), false);
        let emit = apply_art_read(
            &mut slot,
            "a",
            ArtSample::Probe {
                rev: 0,
                fingerprint: Some(7),
            },
            None,
            now_ms(),
        );
        assert!(!emit);
        assert_eq!(
            state(&slot),
            (0, Some(7), false),
            "no information, no change"
        );
    }

    #[test]
    fn pending_failed_read_caches_miss_then_a_success_upgrades() {
        let mut slot = pending("a");
        let emit = apply_art_read(&mut slot, "a", ArtSample::Pending, None, now_ms());
        assert!(!emit, "nothing to show yet, nothing to emit");
        assert_eq!(state(&slot), (0, None, false));
        assert_eq!(slot.as_ref().unwrap().art_id(), None);
        let emit = apply_art_read(
            &mut slot,
            "a",
            ArtSample::Probe {
                rev: 0,
                fingerprint: None,
            },
            read(7),
            now_ms(),
        );
        assert!(emit, "None→Some fingerprint counts as a byte change");
        assert_eq!(state(&slot), (1, Some(7), false));
    }

    /// A key first seen `age_ms` ago whose first read failed at `now`.
    fn missed(key: &str, age_ms: i64, now: i64) -> Option<ArtState> {
        let mut slot = Some(ArtState::Pending {
            key: key.into(),
            first_seen_ms: now - age_ms,
            claim: 0,
        });
        apply_art_read(&mut slot, key, ArtSample::Pending, None, now);
        slot
    }

    fn retry(slot: &Option<ArtState>) -> (Option<i64>, u8) {
        match slot.as_ref().expect("cached state") {
            ArtState::Cached {
                retry_at_ms,
                misses,
                ..
            } => (*retry_at_ms, *misses),
            ArtState::Pending { .. } => panic!("expected Cached"),
        }
    }

    const MISS_PROBE: ArtSample = ArtSample::Probe {
        rev: 0,
        fingerprint: None,
    };

    #[test]
    fn missing_cover_backs_off_past_the_window_then_gives_up() {
        let mut now = now_ms();
        let mut slot = missed("a", ART_PROBE_WINDOW_MS + 1_000, now);
        let entry = slot.as_ref().unwrap();
        assert!(
            !entry.read_due(now),
            "window closed, first retry not due yet"
        );
        assert!(entry.read_due(now + ART_RETRY_BACKOFF_MS[0]));
        for (n, wait) in ART_RETRY_BACKOFF_MS.iter().enumerate().skip(1) {
            now = retry(&slot).0.expect("retry scheduled");
            assert!(!apply_art_read(&mut slot, "a", MISS_PROBE, None, now));
            assert_eq!(retry(&slot), (Some(now + wait), n as u8));
        }
        now = retry(&slot).0.unwrap();
        apply_art_read(&mut slot, "a", MISS_PROBE, None, now);
        assert_eq!(
            retry(&slot),
            (None, ART_RETRY_BACKOFF_MS.len() as u8),
            "backoff spent"
        );
        assert!(!slot.as_ref().unwrap().read_due(now + 3_600_000));
    }

    #[test]
    fn missing_cover_inside_the_window_probes_every_beat_without_counting() {
        let now = now_ms();
        let mut slot = missed("a", 0, now);
        assert!(slot.as_ref().unwrap().read_due(now), "window still open");
        apply_art_read(&mut slot, "a", MISS_PROBE, None, now + 500);
        assert_eq!(
            retry(&slot),
            (Some(now + ART_RETRY_BACKOFF_MS[0]), 0),
            "in-window misses don't spend the backoff"
        );
    }

    #[test]
    fn late_retry_recovers_a_missing_cover() {
        let now = now_ms();
        let mut slot = missed("a", ART_PROBE_WINDOW_MS + 1_000, now);
        let at = retry(&slot).0.unwrap();
        assert!(apply_art_read(&mut slot, "a", MISS_PROBE, read(7), at));
        assert_eq!(state(&slot), (1, Some(7), false));
        assert_eq!(retry(&slot).0, None, "found art stops the retries");
        assert_eq!(slot.as_ref().unwrap().art_id().as_deref(), Some("a:0.1"));
    }

    #[test]
    fn release_switch_needs_same_song_and_two_different_albums() {
        let prev = ("k".to_string(), "Comfort In Chaos".to_string());
        assert!(is_release_switch(Some(&prev), "k", "Go Back"));
        assert!(!is_release_switch(Some(&prev), "k", "Comfort In Chaos"));
        assert!(
            !is_release_switch(Some(&prev), "other", "Go Back"),
            "a new song is a track change"
        );
        assert!(
            !is_release_switch(Some(&prev), "k", ""),
            "a failed props read is not a switch"
        );
        let blank = ("k".to_string(), String::new());
        assert!(!is_release_switch(Some(&blank), "k", "Go Back"));
        assert!(!is_release_switch(None, "k", "Go Back"));
    }

    #[test]
    fn release_switch_reopens_a_settled_cover_and_catches_the_new_one() {
        // Settled long ago on the first release's cover.
        let mut slot = cached("a", 0, Some(1), true);
        if let Some(ArtState::Cached { first_seen_ms, .. }) = slot.as_mut() {
            *first_seen_ms -= 600_000;
        }
        let now = now_ms();
        assert!(
            !slot.as_ref().unwrap().read_due(now),
            "settled: no more reads"
        );

        reopen_art(&mut slot, "other", now);
        assert!(
            !slot.as_ref().unwrap().read_due(now),
            "another key is left alone"
        );

        reopen_art(&mut slot, "a", now);
        assert!(slot.as_ref().unwrap().read_due(now));
        assert_eq!(
            slot.as_ref().unwrap().art_id().as_deref(),
            Some("a:0.0"),
            "the old cover stays up until the new one reads"
        );
        let probe = ArtSample::Probe {
            rev: 0,
            fingerprint: Some(1),
        };
        assert!(apply_art_read(&mut slot, "a", probe, read(2), now));
        assert_eq!(slot.as_ref().unwrap().art_id().as_deref(), Some("a:0.1"));
    }

    #[test]
    fn release_switch_gives_a_missing_cover_a_fresh_retry_budget() {
        let now = now_ms();
        let mut slot = missed("a", 600_000, now);
        if let Some(ArtState::Cached {
            retry_at_ms,
            misses,
            ..
        }) = slot.as_mut()
        {
            *retry_at_ms = None;
            *misses = ART_MAX_MISSES;
        }
        assert!(!slot.as_ref().unwrap().read_due(now), "retries spent");
        reopen_art(&mut slot, "a", now);
        assert!(slot.as_ref().unwrap().read_due(now));
        assert_eq!(retry(&slot), (Some(now), 0));
    }

    #[test]
    fn rearm_makes_a_missing_cover_due_at_any_age_up_to_the_cap() {
        let cache = ArtCache(Mutex::new(missed("a", 600_000, now_ms())));
        assert!(!art_probing(&cache), "old miss waits for its backoff");
        art_rearm(&cache);
        assert!(art_probing(&cache), "a wake re-reads a missing cover now");

        if let Some(ArtState::Cached {
            retry_at_ms,
            misses,
            ..
        }) = lock_art(&cache).as_mut()
        {
            *retry_at_ms = None;
            *misses = ART_MAX_MISSES;
        }
        art_rearm(&cache);
        assert!(!art_probing(&cache), "capped: wakes stop buying reads");

        let cache = ArtCache(Mutex::new(cached("a", 0, Some(7), true)));
        {
            let mut slot = lock_art(&cache);
            if let Some(ArtState::Cached { first_seen_ms, .. }) = slot.as_mut() {
                *first_seen_ms -= 600_000;
            }
        }
        art_rearm(&cache);
        assert!(
            art_probing(&cache),
            "a wake past the window re-checks a present cover once"
        );
    }

    #[test]
    fn in_flight_key_change_drops_the_read() {
        // Read for key "a" sampled Pending, but "b" claimed the slot while
        // the stream read ran — the result must not stamp a's art onto b.
        let mut slot = pending("b");
        assert!(!apply_art_read(
            &mut slot,
            "a",
            ArtSample::Pending,
            read(7),
            now_ms()
        ));
        match slot.as_ref().unwrap() {
            ArtState::Pending { key, .. } => assert_eq!(key, "b"),
            ArtState::Cached { .. } => panic!("b's Pending claim must survive"),
        }
        // Same for a probe read raced by a rev advance under the same key.
        let mut slot = cached("a", 2, Some(9), false);
        let emit = apply_art_read(
            &mut slot,
            "a",
            ArtSample::Probe {
                rev: 1,
                fingerprint: Some(7),
            },
            read(8),
            now_ms(),
        );
        assert!(!emit);
        assert_eq!(state(&slot), (2, Some(9), false), "stale-rev read dropped");
    }

    #[test]
    fn pending_forces_probing_and_rearm_reopens_the_window() {
        let cache = ArtCache(Mutex::new(pending("a")));
        assert!(
            art_probing(&cache),
            "a pending key must keep the loop ticking"
        );
        let cache = ArtCache(Mutex::new(cached("a", 0, Some(7), true)));
        assert!(!art_probing(&cache));
        art_rearm(&cache);
        assert!(
            art_probing(&cache),
            "a wake inside the window re-opens distrust"
        );
    }

    #[test]
    fn art_url_resolves_any_id_of_the_cached_song_to_its_newest_cover() {
        let cache = ArtCache(Mutex::new(cached("a", 1, Some(7), true)));
        let newest = Some("data:image/jpeg;base64,fp7".to_string());
        assert_eq!(art_url(&cache, "a:0.1"), newest);
        assert_eq!(
            art_url(&cache, "a:0.0"),
            newest,
            "an id whose rev bump never reached the window still gets the cover"
        );
        assert_eq!(art_url(&cache, "b:0.1"), None, "different song");
        assert_eq!(art_url(&cache, "garbage"), None);
        let cache = ArtCache(Mutex::new(pending("a")));
        assert_eq!(art_url(&cache, "a:0.0"), None, "pending has no bytes yet");
    }

    #[test]
    fn pending_probes_regardless_of_window_age() {
        // A key claimed off-loop (hotkey emit while hidden) can outlive the
        // probe window before the loop ever pumps it — position-only reuse
        // must not starve that first read.
        let cache = ArtCache(Mutex::new(Some(ArtState::Pending {
            key: "a".into(),
            first_seen_ms: now_ms() - ART_PROBE_WINDOW_MS - 60_000,
            claim: 0,
        })));
        assert!(
            art_probing(&cache),
            "aged Pending still owes its first read"
        );
    }

    fn rechecks(slot: &Option<ArtState>) -> (Option<i64>, u8) {
        match slot.as_ref().expect("cached state") {
            ArtState::Cached {
                recheck_at_ms,
                rechecks,
                ..
            } => (*recheck_at_ms, *rechecks),
            ArtState::Pending { .. } => panic!("expected Cached"),
        }
    }

    fn first_seen(slot: &Option<ArtState>) -> i64 {
        match slot.as_ref().expect("cached state") {
            ArtState::Cached { first_seen_ms, .. } => *first_seen_ms,
            ArtState::Pending { .. } => panic!("expected Cached"),
        }
    }

    const PROBE_7: ArtSample = ArtSample::Probe {
        rev: 0,
        fingerprint: Some(7),
    };

    #[test]
    fn settled_cover_is_rechecked_late_and_a_stale_one_is_replaced() {
        // The previous song's cover read twice inside the window: settled
        // on it. The player attaches the real cover 30s in, with no event.
        let mut slot = pending("a");
        let t0 = first_seen_pending(&slot);
        apply_art_read(&mut slot, "a", ArtSample::Pending, read(7), t0);
        apply_art_read(&mut slot, "a", PROBE_7, read(7), t0 + 500);
        assert_eq!(state(&slot), (0, Some(7), true));
        assert_eq!(
            rechecks(&slot),
            (Some(t0 + ART_RECHECK_AT_MS[0]), 0),
            "settling schedules the first late re-check"
        );
        assert!(!slot.as_ref().unwrap().read_due(t0 + 5_000));
        let at = t0 + ART_RECHECK_AT_MS[0];
        assert!(slot.as_ref().unwrap().read_due(at));

        // 20s: still the same bytes. Spends one re-check, schedules 60s.
        assert!(!apply_art_read(&mut slot, "a", PROBE_7, read(7), at));
        assert_eq!(rechecks(&slot), (Some(t0 + ART_RECHECK_AT_MS[1]), 1));
        assert!(!slot.as_ref().unwrap().read_due(at + 1));

        // 60s: the real cover is there now. Rev bump, emit, and the probe
        // window re-opens so the next read confirms it.
        let at = t0 + ART_RECHECK_AT_MS[1];
        assert!(apply_art_read(&mut slot, "a", PROBE_7, read(9), at));
        assert_eq!(state(&slot), (1, Some(9), false));
        assert_eq!(first_seen(&slot), at, "window re-opened at the change");
        assert!(slot.as_ref().unwrap().read_due(at + 500));
        let probe_9 = ArtSample::Probe {
            rev: 1,
            fingerprint: Some(9),
        };
        assert!(!apply_art_read(&mut slot, "a", probe_9, read(9), at + 500));
        assert_eq!(state(&slot), (1, Some(9), true));
    }

    #[test]
    fn a_failed_recheck_is_spent_not_repeated_every_beat() {
        let mut slot = cached("a", 0, Some(7), true);
        let t0 = first_seen(&slot);
        if let Some(ArtState::Cached { recheck_at_ms, .. }) = slot.as_mut() {
            *recheck_at_ms = Some(t0 + ART_RECHECK_AT_MS[0]);
        }
        let at = t0 + ART_RECHECK_AT_MS[0];
        assert!(!apply_art_read(&mut slot, "a", PROBE_7, None, at));
        assert_eq!(rechecks(&slot), (Some(t0 + ART_RECHECK_AT_MS[1]), 1));
        assert_eq!(state(&slot), (0, Some(7), true), "the good cover stays");
        let at = t0 + ART_RECHECK_AT_MS[1];
        apply_art_read(&mut slot, "a", PROBE_7, None, at);
        assert_eq!(rechecks(&slot), (None, 2), "no timed re-checks left");
        assert!(!slot.as_ref().unwrap().read_due(at + 3_600_000));
    }

    #[test]
    fn wakes_past_the_window_buy_a_bounded_number_of_rechecks() {
        let mut slot = cached("a", 0, Some(7), true);
        let t0 = first_seen(&slot);
        let mut now = t0 + 120_000;
        for n in 0..ART_MAX_RECHECKS {
            rearm_art(&mut slot, now);
            assert!(slot.as_ref().unwrap().read_due(now), "wake {n} re-checks");
            apply_art_read(&mut slot, "a", PROBE_7, read(7), now);
            assert_eq!(rechecks(&slot).1, n + 1);
            now += 1_000;
        }
        rearm_art(&mut slot, now);
        assert!(
            !slot.as_ref().unwrap().read_due(now),
            "budget spent: pause/play spam buys no more reads"
        );
    }

    #[test]
    fn release_switch_gives_rechecks_a_fresh_budget() {
        let mut slot = cached("a", 0, Some(7), true);
        if let Some(ArtState::Cached { rechecks, .. }) = slot.as_mut() {
            *rechecks = ART_MAX_RECHECKS;
        }
        reopen_art(&mut slot, "a", now_ms());
        assert_eq!(rechecks(&slot), (None, 0));
    }

    #[test]
    fn a_new_claim_never_reuses_an_id_the_frontend_already_saw() {
        // Song "a" played, then a flicker or skip-back re-claims "a". The
        // second claim's first read must not come back as the first claim's
        // id, or a window that latched that id keeps the old picture.
        let mut ids = Vec::new();
        for _ in 0..2 {
            let mut slot = Some(ArtState::Pending {
                key: "a".into(),
                first_seen_ms: now_ms(),
                claim: next_claim(),
            });
            apply_art_read(&mut slot, "a", ArtSample::Pending, read(7), now_ms());
            ids.push(slot.unwrap().art_id().unwrap());
        }
        assert_ne!(ids[0], ids[1]);
        assert!(ids.iter().all(|id| id.starts_with("a:")), "key prefix kept");
    }

    fn first_seen_pending(slot: &Option<ArtState>) -> i64 {
        match slot.as_ref().unwrap() {
            ArtState::Pending { first_seen_ms, .. } => *first_seen_ms,
            ArtState::Cached { .. } => panic!("expected Pending"),
        }
    }

    fn tick(app: &str, pos: i64, updated: i64, status: &'static str) -> TickKey {
        (app.into(), pos, updated, status, 200_000)
    }

    #[test]
    fn duration_delta_escalates_to_a_snapshot() {
        // A skip's first snapshot can carry the previous track's duration;
        // the timeline's correction must re-marshal, not republish it.
        let last = tick("spotify", 10_000_000, 500, "playing");
        let mut now = tick("spotify", 20_000_000, 600, "playing");
        now.4 = 185_000;
        assert_eq!(
            plan_beat(
                Some(&now),
                Some(&last),
                false,
                false,
                true,
                Some(("spotify", "playing")),
            ),
            BeatAction::Snapshot
        );
    }

    #[test]
    fn position_only_delta_reuses_the_last_payload() {
        let last = tick("am", 10_000_000, 500, "playing");
        let now = tick("am", 20_000_000, 600, "playing");
        assert_eq!(
            plan_beat(
                Some(&now),
                Some(&last),
                false,
                false,
                true,
                Some(("am", "playing")),
            ),
            BeatAction::ReusePosition
        );
        // LastUpdatedTime re-stamped without the position moving is still a
        // timeline-pair-only delta.
        let restamped = tick("am", 10_000_000, 900, "playing");
        assert_eq!(
            plan_beat(
                Some(&restamped),
                Some(&last),
                false,
                false,
                true,
                Some(("am", "playing")),
            ),
            BeatAction::ReusePosition
        );
    }

    #[test]
    fn app_id_or_status_delta_escalates() {
        let last = tick("am", 10, 500, "playing");
        let switched = tick("spotify", 20, 600, "playing");
        assert_eq!(
            plan_beat(
                Some(&switched),
                Some(&last),
                false,
                false,
                true,
                Some(("am", "playing")),
            ),
            BeatAction::Snapshot
        );
        let paused = tick("am", 20, 600, "paused");
        assert_eq!(
            plan_beat(
                Some(&paused),
                Some(&last),
                false,
                false,
                true,
                Some(("am", "playing")),
            ),
            BeatAction::Snapshot
        );
    }

    #[test]
    fn force_or_probing_escalates_even_unchanged() {
        let t = tick("am", 10, 500, "playing");
        let payload = Some(("am", "playing"));
        assert_eq!(
            plan_beat(Some(&t), Some(&t), true, false, true, payload),
            BeatAction::Snapshot
        );
        assert_eq!(
            plan_beat(Some(&t), Some(&t), false, true, true, payload),
            BeatAction::Snapshot
        );
    }

    #[test]
    fn unsubscribed_session_escalates() {
        // No live MediaPropertiesChanged handler on this session (degraded
        // polling-only mode, or a failed-attach window) — the reuse premise
        // is gone, so a position-only delta still marshals.
        let last = tick("am", 10, 500, "playing");
        let now = tick("am", 20, 600, "playing");
        assert_eq!(
            plan_beat(
                Some(&now),
                Some(&last),
                false,
                false,
                false,
                Some(("am", "playing")),
            ),
            BeatAction::Snapshot
        );
    }

    #[test]
    fn missing_or_mismatched_last_payload_escalates() {
        let last = tick("am", 10, 500, "playing");
        let now = tick("am", 20, 600, "playing");
        assert_eq!(
            plan_beat(Some(&now), Some(&last), false, false, true, None),
            BeatAction::Snapshot,
            "nothing emitted yet"
        );
        assert_eq!(
            plan_beat(
                Some(&now),
                Some(&last),
                false,
                false,
                true,
                Some(("spotify", "playing")),
            ),
            BeatAction::Snapshot,
            "payload from a different app"
        );
        assert_eq!(
            plan_beat(
                Some(&now),
                Some(&last),
                false,
                false,
                true,
                Some(("am", "paused")),
            ),
            BeatAction::Snapshot,
            "payload's playing-shape out of step with the tick"
        );
    }

    #[test]
    fn session_edges_and_empty_identity_escalate_or_skip() {
        let t = tick("am", 10, 500, "playing");
        let payload = Some(("am", "playing"));
        assert_eq!(
            plan_beat(None, Some(&t), false, false, true, payload),
            BeatAction::Snapshot,
            "session vanished"
        );
        assert_eq!(
            plan_beat(Some(&t), None, false, false, true, payload),
            BeatAction::Snapshot,
            "session appeared"
        );
        assert_eq!(
            plan_beat(None, None, false, false, true, None),
            BeatAction::Skip,
            "no session on both beats is an unchanged tick"
        );
        let anon_last = tick("", 10, 500, "playing");
        let anon_now = tick("", 20, 600, "playing");
        assert_eq!(
            plan_beat(
                Some(&anon_now),
                Some(&anon_last),
                false,
                false,
                true,
                Some(("", "playing")),
            ),
            BeatAction::Snapshot,
            "an empty app_id is never trusted as identity"
        );
    }

    #[test]
    fn unchanged_tick_skips() {
        let t = tick("am", 10, 500, "playing");
        assert_eq!(
            plan_beat(
                Some(&t),
                Some(&t),
                false,
                false,
                true,
                Some(("am", "playing"))
            ),
            BeatAction::Skip
        );
    }

    #[test]
    fn position_pair_conversion_matches_raw_timeline() {
        // 3_000 ms of 100ns ticks; a known unix stamp through the FILETIME
        // epoch offset — the same math raw_timeline applies.
        let unix_ms = 1_756_700_000_123i64;
        let updated_ticks = (unix_ms + FILETIME_EPOCH_OFFSET_MS) * TICKS_PER_MS;
        assert_eq!(
            position_pair_from_ticks(3_000 * TICKS_PER_MS, updated_ticks),
            (3_000, unix_ms)
        );
        assert_eq!(
            position_pair_from_ticks(0, 0),
            (0, 0),
            "updated 0 = never stamped, the documented sentinel"
        );
    }
}
