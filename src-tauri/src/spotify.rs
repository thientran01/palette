//! Spotify Web API adapter — the app's first OAuth. PKCE + loopback redirect
//! (the M5 plan's blessed shape), token cache on disk, and the raw endpoints
//! the queue/up-next features ride (PR 3+). HTTP follows lyrics.rs's
//! discipline: blocking ureq, served-vs-transport error split, and every
//! command async so nothing blocks the webview's STA thread (lib.rs rule).
//!
//! Tokens live in their own app-data file (`spotify_tokens.json`) — NOT
//! settings.json (a shared key-value file; settings.rs owns its
//! read-modify-write). Plaintext on disk is the standard desktop-app
//! tradeoff: the file is user-profile-scoped and holds a refresh token
//! limited to this app's scopes.
//!
//! Token-destruction policy (quick-review hardening, 2026-07-10; narrowed
//! 2026-07-18): tokens are cleared ONLY on proof the session itself is dead —
//! the token endpoint answering exactly 400 or 401 (the invalid_grant/
//! invalid_client class), or a fresh access token still answering 401. Every
//! other token-endpoint status (403/408/429, 5xx) and every transport failure
//! takes the hand-back-the-old-token/offline path: none of those is evidence
//! a re-consent could improve on, and the old blanket 4xx match destroyed a
//! healthy session on a stray 429.

use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64URL;
use base64::Engine;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_opener::OpenerExt;

use crate::settings::{json_capped, JSON_CAP};

/// Public by design under PKCE (no secret exists for this app type).
/// Prerequisite: create the app at developer.spotify.com/dashboard with
/// Redirect URI EXACTLY `http://127.0.0.1:43117/callback` (literal 127.0.0.1,
/// not localhost — Spotify's loopback rules), Web API enabled, then paste the
/// Client ID here. Empty = the tray narrates "Spotify setup needed".
const SPOTIFY_CLIENT_ID: &str = "3f82e7a35eea45ddab8625819a79d1de";

const REDIRECT_PORT: u16 = 43117;
/// read = queue/currently-playing; modify = add-to-queue/skip (play-now and
/// the up-next feeder). The four READ library scopes feed the Search
/// window's Library section (library.rs): `GET /me/playlists`, `GET
/// /me/tracks`, the items of playlists the user owns or collaborates on, and
/// `GET /me/player/recently-played` (the Recents-style sort) —
/// all still open to Development Mode apps after Spotify's February 2026
/// changes. A token consented before they were added lacks them, so
/// library.rs checks the granted scope string and asks for one reconnect
/// instead of 403-ing.
///
/// The like heart's WRITE scope (user-library-modify) stays cut (2026-07-12):
/// Spotify endpoint-blocked PUT/DELETE /me/tracks and GET .../contains for
/// this app id (403 with a valid token; since replaced by /me/library). Don't
/// re-add it without re-verifying the replacement endpoints answer.
pub(crate) const SCOPES: &str = "user-read-playback-state user-modify-playback-state \
playlist-read-private playlist-read-collaborative user-library-read user-read-recently-played";
const UA: &str = concat!(
    "Palette/",
    env!("CARGO_PKG_VERSION"),
    " (https://github.com/thientran01/palette)"
);
const TIMEOUT: Duration = Duration::from_secs(15);
/// How long the loopback listener waits for the browser consent round-trip.
const AUTH_DEADLINE: Duration = Duration::from_secs(300);
/// Refresh when the access token is within this of expiry.
const REFRESH_MARGIN_MS: i64 = 60_000;

// ---- state ----

#[derive(Serialize, Deserialize, Clone)]
struct Tokens {
    v: u32,
    access_token: String,
    refresh_token: String,
    expires_at_ms: i64,
    scope: String,
}

type Narrator = Box<dyn Fn(&AppHandle, &str) + Send + Sync + 'static>;

#[derive(Default)]
pub struct SpotifyAuth {
    inner: Mutex<Inner>,
    /// One consent flow at a time (double tray click, launch races).
    connect_in_flight: AtomicBool,
    /// Single-flight for token refreshes: two callers sharing one stale
    /// refresh token would otherwise race the rotation — the loser's
    /// invalid_grant could clear the winner's just-saved valid tokens.
    /// NEVER held at the same time as `inner` (gate first, inner inside).
    refresh_gate: Mutex<()>,
    /// Tray-label narration, registered by lib.rs at setup. Kept here so
    /// EVERY connection-state change narrates — including backend-triggered
    /// clears (invalid_grant, dead session) and frontend disconnects, not
    /// just tray clicks. The label doubles as the connection state.
    narrator: Mutex<Option<Narrator>>,
    /// One play_now jump at a time; also gates upnext's fed-pop bookkeeping
    /// against the intermediate track flicker a jump produces.
    jump_in_flight: AtomicBool,
    /// One currently-playing enrichment read at a time (fired per track
    /// change from the media loop — must never stack).
    enrich_in_flight: AtomicBool,
    /// Set by every enrich_now call and consumed by the running read, so a
    /// change that lands mid-read still gets its own read (enrich_now).
    enrich_again: AtomicBool,
}

#[derive(Default)]
struct Inner {
    /// app-data dir — None until init() ran.
    dir: Option<PathBuf>,
    tokens: Option<Tokens>,
    /// The current track's uri, remembered by update_now (settled enrichment
    /// reads, verified jump landings) — similar.rs excludes what's playing
    /// from a more-like-this fill by it. Cleared with the tokens. (This slot
    /// once carried a liked flag for the like heart — CUT 2026-07-12:
    /// Spotify endpoint-blocks library writes for this app id.)
    now_uri: Option<String>,
    /// The active playback device, but ONLY when it's a device that produces
    /// no local PC audio (a phone/speaker/etc. — never a Computer). Set by
    /// enrich_now off the same currently-playing read; drives the "Playing on
    /// <device>" tag that explains a quiet waveform (the audio is elsewhere,
    /// not paused). None = local/unknown. Cleared with the tokens.
    active_device: Option<SpotifyDevice>,
    /// The current track's LARGEST cover (640px on Spotify), off the same
    /// enrichment read. Focus shows it in place of the ~300px GSMTC thumbnail,
    /// which is upscaled almost 2x in a 560px box. Cleared with the tokens.
    now_cover: Option<NowCover>,
    /// The title and album GSMTC reported for the newest enrich_now request.
    /// The read re-tries while currently-playing still disagrees.
    enrich_want: Option<(String, String)>,
}

/// The playing track's full-size cover, tagged with the title and artist it
/// belongs to. The enrichment read can land a beat after a skip, so the
/// frontend uses it only while these match what GSMTC says is playing.
#[derive(Serialize, Clone, PartialEq)]
pub struct NowCover {
    pub title: String,
    pub artist: String,
    pub url: String,
}

#[derive(Serialize, Clone)]
pub struct SpotifyStatus {
    pub connected: bool,
}

/// The device playback is running on, when it isn't this PC — the substrate
/// for the "Playing on <name>" tag. Only ever built for non-Computer devices
/// (see parse_device), so its presence means "the audio is elsewhere."
#[derive(Serialize, Clone, PartialEq)]
pub struct SpotifyDevice {
    pub name: String,
    /// Normalized glyph key: "phone" | "speaker" | "tv" | "car" | "other".
    pub kind: String,
}

/// The active device from a currently-playing / player body, mapped to a tag —
/// but ONLY when it produces no local PC audio (anything but a Computer). A
/// Computer (this PC OR another) is treated as local: None, so the common
/// local case never earns a false "playing elsewhere" label. A missing device
/// object or type is also None.
fn parse_device(v: &serde_json::Value) -> Option<SpotifyDevice> {
    let d = &v["device"];
    let name = d["name"].as_str()?.trim().to_string();
    if name.is_empty() {
        return None;
    }
    let kind = match d["type"].as_str()? {
        "Computer" => return None,
        "Smartphone" | "Tablet" => "phone",
        "Speaker" | "AVR" | "STB" | "AudioDongle" | "CastAudio" => "speaker",
        "TV" | "CastVideo" | "GameConsole" => "tv",
        "Automobile" => "car",
        _ => "other",
    }
    .to_string();
    Some(SpotifyDevice { name, kind })
}

#[derive(Serialize, Deserialize, Clone)]
pub struct QueueTrack {
    /// Spotify track URI — play-now/re-queue anchor by uri, never by index.
    pub uri: String,
    pub title: String,
    /// Joined artist names.
    pub artist: String,
    pub album: String,
    pub duration_ms: i64,
    /// Cover the webview renders directly. Spotify-sourced adds carry the
    /// smallest suitable remote URL (CSP img-src allow-lists the Spotify
    /// image CDNs); history-sourced adds carry the bounded 96px local thumb
    /// as a data URL. Stored verbatim — never ArtCache's full-size art (the
    /// bloat this field is scoped to keep out of the persisted list).
    pub art_url: Option<String>,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct QueueResult {
    /// "ok" | "disconnected" | "no_playback" | "offline"
    pub status: String,
    pub currently_playing: Option<QueueTrack>,
    pub queue: Vec<QueueTrack>,
    /// False when non-track/unparseable entries occupied positions in the raw list.
    #[serde(skip)]
    pub positions_complete: bool,
}

impl QueueResult {
    fn bare(status: &str) -> Self {
        Self {
            status: status.into(),
            currently_playing: None,
            queue: Vec::new(),
            positions_complete: false,
        }
    }
}

fn unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn lock(auth: &SpotifyAuth) -> std::sync::MutexGuard<'_, Inner> {
    auth.inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn tokens_path(dir: &std::path::Path) -> PathBuf {
    dir.join("spotify_tokens.json")
}

/// Load the token file (if any) and remember the app-data dir. Setup-time.
pub fn init(app: &AppHandle) {
    let Ok(dir) = app.path().app_data_dir() else {
        log::warn!("spotify: app data dir unavailable — adapter disabled this run");
        return;
    };
    let tokens = std::fs::read_to_string(tokens_path(&dir))
        .ok()
        .and_then(|raw| serde_json::from_str::<Tokens>(&raw).ok());
    let auth = app.state::<SpotifyAuth>();
    let mut inner = lock(&auth);
    inner.dir = Some(dir);
    inner.tokens = tokens;
}

/// Register the tray-label narrator (lib.rs setup, capturing the menu item).
pub fn set_narrator(app: &AppHandle, f: impl Fn(&AppHandle, &str) + Send + Sync + 'static) {
    let auth = app.state::<SpotifyAuth>();
    *auth
        .narrator
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Box::new(f));
}

fn narrate(app: &AppHandle, text: &str) {
    let auth = app.state::<SpotifyAuth>();
    let narrator = auth
        .narrator
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(f) = narrator.as_ref() {
        f(app, text);
    }
}

pub fn connected(app: &AppHandle) -> bool {
    let auth = app.state::<SpotifyAuth>();
    let inner = lock(&auth);
    inner.tokens.is_some()
}

/// Whether the stored grant carries every scope in `want` (space-separated
/// grant string from the token endpoint). False when disconnected.
pub(crate) fn has_scopes(app: &AppHandle, want: &[&str]) -> bool {
    let auth = app.state::<SpotifyAuth>();
    let inner = lock(&auth);
    inner.tokens.as_ref().is_some_and(|t| {
        let granted: Vec<&str> = t.scope.split_whitespace().collect();
        want.iter().all(|w| granted.contains(w))
    })
}

pub fn is_remote(app: &AppHandle) -> bool {
    lock(&app.state::<SpotifyAuth>()).active_device.is_some()
}

/// True while a play_now jump is skipping through the queue — upnext::tick
/// suspends its fed-pop bookkeeping for the duration.
pub fn jump_active(app: &AppHandle) -> bool {
    app.state::<SpotifyAuth>()
        .jump_in_flight
        .load(Ordering::SeqCst)
}

/// Resets an in-flight `AtomicBool` on drop. The four single-flight guards
/// (jump/enrich here, feed/reconcile in upnext.rs) run their guarded work on
/// the blocking pool; a panic in that region unwinds as a JoinError the caller
/// swallows, and a flag cleared only by straight-line code AFTER the work would
/// then leak SET forever — a leaked `jump_in_flight` PERMANENTLY disables
/// history ingestion and swallows every queue-aware next (lib.rs gates on
/// `!jump_active`). Hold one for the guarded region and the reset survives the
/// unwind (similar.rs hardened the same shape in its spawn_blocking JoinError
/// arm; this is the RAII sibling for the straight-line call sites).
pub(crate) struct FlagGuard<'a>(&'a AtomicBool);

impl<'a> FlagGuard<'a> {
    /// Create AFTER the CAS that claimed the flag — the guard owns the reset,
    /// not the acquisition.
    pub(crate) fn new(flag: &'a AtomicBool) -> Self {
        FlagGuard(flag)
    }
}

impl Drop for FlagGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// Emit the connection state AND re-sync the tray label to it — the label is
/// derived state and every transition flows through here (tray, frontend
/// command, background invalid_grant), so it can never go stale.
fn emit_status(app: &AppHandle) {
    let connected = connected(app);
    let _ = app.emit("spotify-status", SpotifyStatus { connected });
    narrate(
        app,
        if connected {
            "Disconnect Spotify"
        } else {
            "Connect Spotify"
        },
    );
    // Every connection transition also re-syncs the device tag — a disconnect
    // (clear_tokens ran first) emits None, so the tag can never outlive the
    // session. Per-track updates emit separately from enrich_now. Same for
    // the full-size cover.
    emit_device(app);
    emit_now_cover(app);
}

/// Emit the current active device (or null) to the frontend. Paired with the
/// spotify_device seed command for the mount-after-emit race.
fn emit_device(app: &AppHandle) {
    let device = lock(&app.state::<SpotifyAuth>()).active_device.clone();
    let _ = app.emit("spotify-device", device);
}

fn emit_now_cover(app: &AppHandle) {
    let cover = lock(&app.state::<SpotifyAuth>()).now_cover.clone();
    let _ = app.emit("spotify-now-cover", cover);
}

/// Serializes ALL mutations of the token file (commit_token_write's atomic
/// replace and clear_tokens' remove/neutralize). settings::write_atomic is only
/// concurrency-safe when callers serialize their own writes — it uses a FIXED
/// per-target temp name, so two concurrent writers to spotify_tokens.json would
/// race the same temp/final path and could corrupt or resurrect the file.
/// settings.json is covered by settings.rs's WRITE_GATE; this is the token
/// file's equivalent (the A2-3 fix moved these writes OFF the `inner` lock,
/// which was the only thing serializing them before). Taken ONLY around the
/// file I/O, AFTER `inner` is dropped — never held while acquiring `inner` or
/// `refresh_gate` — so it can't deadlock (the whole point of the off-lock move).
static TOKEN_WRITE_GATE: Mutex<()> = Mutex::new(());

/// Serialize the current tokens to (path, bytes) for an UNLOCKED write. Called
/// under the inner lock; `commit_token_write` performs the returned write after
/// the guard drops — the media loop's per-beat `connected()`/feeder must never
/// block behind a stalled or contended disk write held under the state mutex.
fn stage_token_write(inner: &Inner) -> Option<(PathBuf, Vec<u8>)> {
    let (dir, tokens) = (inner.dir.as_ref()?, inner.tokens.as_ref()?);
    let json = serde_json::to_string(tokens).ok()?;
    Some((tokens_path(dir), json.into_bytes()))
}

/// Perform a staged token write off the lock. Atomic replace: a crash
/// mid-write must not blank a valid session to default (which reads as
/// "disconnected" and forces a re-consent). Serialized against clear_tokens'
/// file ops by TOKEN_WRITE_GATE so a concurrent disconnect can't race the
/// shared temp/final path (both run on the blocking pool).
fn commit_token_write(staged: Option<(PathBuf, Vec<u8>)>) {
    if let Some((path, bytes)) = staged {
        let _gate = TOKEN_WRITE_GATE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Err(e) = crate::settings::write_atomic(&path, &bytes) {
            log::warn!("spotify: token save failed: {e}");
        }
    }
}

/// Drop tokens + file; callers follow with emit_status.
fn clear_tokens(app: &AppHandle) {
    let auth = app.state::<SpotifyAuth>();
    // Clear the in-memory session under the lock, but remove the FILE off it —
    // a stalled/contended unlink must not block the media loop's per-beat
    // connected() behind the state mutex.
    let path = {
        let mut inner = lock(&auth);
        let path = inner.dir.as_ref().map(|dir| tokens_path(dir));
        inner.tokens = None;
        inner.now_uri = None;
        inner.active_device = None;
        inner.now_cover = None;
        path
    };
    let Some(path) = path else { return };
    // Serialize the file ops against a concurrent commit_token_write (an
    // in-flight refresh's save) — both run on the blocking pool and race the
    // same temp/final path otherwise (TOKEN_WRITE_GATE; taken after `inner`
    // dropped, so no lock-order hazard).
    let _gate = TOKEN_WRITE_GATE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // A swallowed delete failure (the old `let _ =`) leaves the token file on
    // disk, and init() RESURRECTS the disconnected session next launch. If the
    // unlink can't land (locked file, EPERM), neutralize the file instead: `{}`
    // fails to deserialize into Tokens, so init() reads no session and the
    // disconnect still sticks.
    match std::fs::remove_file(&path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            log::warn!("spotify: token file delete failed ({e}); neutralizing");
            if let Err(e2) = crate::settings::write_atomic(&path, b"{}") {
                log::warn!("spotify: token file neutralize failed: {e2}");
            }
        }
    }
}

/// Shared by the command and the tray click.
pub fn disconnect(app: &AppHandle) {
    clear_tokens(app);
    emit_status(app);
}

// ---- PKCE consent flow ----

fn b64url_random(len: usize) -> String {
    let mut buf = vec![0u8; len];
    rand::thread_rng().fill_bytes(&mut buf);
    B64URL.encode(buf)
}

/// Percent-encode for query components (RFC 3986 unreserved kept).
pub(crate) fn urlenc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Percent-decode a query component (the authorization code is opaque server
/// data with no charset guarantee — using it raw would double-encode any
/// escaped byte in the token exchange).
fn urldec(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3])
                    .ok()
                    .and_then(|h| u8::from_str_radix(h, 16).ok());
                match hex {
                    Some(b) => {
                        out.push(b);
                        i += 3;
                    }
                    None => {
                        out.push(bytes[i]);
                        i += 1;
                    }
                }
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Start the consent flow on its own thread; progress narrates on the tray
/// label via the registered narrator. No-op when a flow is already running.
pub fn start_connect(app: &AppHandle) {
    if SPOTIFY_CLIENT_ID.is_empty() {
        narrate(app, "Spotify setup needed (no client id)");
        return;
    }
    let auth = app.state::<SpotifyAuth>();
    if auth
        .connect_in_flight
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return;
    }
    let app = app.clone();
    std::thread::spawn(move || {
        // RAII reset (the jump/enrich/feed/reconcile family): a panic in
        // run_consent (port bind, HTTP, parse) unwinds this spawned thread, and
        // the old straight-line `store(false)` after it was then skipped —
        // leaking connect_in_flight SET forever blocks every reconnect this
        // session. The guard resets on the normal AND the unwind path.
        let auth = app.state::<SpotifyAuth>();
        let _flag = FlagGuard::new(&auth.connect_in_flight);
        let outcome = run_consent(&app);
        match outcome {
            Ok(()) => emit_status(&app),
            Err(msg) => {
                log::warn!("spotify connect failed: {msg}");
                // Surface the failure IN-APP too (not just the tray label):
                // the prefs Connectors card and any gate point listen for
                // this. A user-canceled consent isn't an error to alarm over.
                let user_msg = if msg.starts_with("consent denied") {
                    "Connection canceled."
                } else {
                    "Couldn't connect to Spotify — please try again."
                };
                let _ = app.emit(
                    "spotify-auth-error",
                    serde_json::json!({ "message": user_msg }),
                );
                narrate(&app, "Spotify connect failed — retry");
            }
        }
    });
}

fn run_consent(app: &AppHandle) -> Result<(), String> {
    let verifier = b64url_random(64);
    let challenge = B64URL.encode(Sha256::digest(verifier.as_bytes()));
    let state = b64url_random(16);
    let redirect = format!("http://127.0.0.1:{REDIRECT_PORT}/callback");

    // Bind BEFORE opening the browser — a busy port fails fast and clean.
    let listener = TcpListener::bind(("127.0.0.1", REDIRECT_PORT))
        .map_err(|e| format!("port {REDIRECT_PORT} unavailable: {e}"))?;
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;

    let url = format!(
        "https://accounts.spotify.com/authorize?response_type=code&client_id={}&scope={}&redirect_uri={}&state={}&code_challenge_method=S256&code_challenge={}",
        urlenc(SPOTIFY_CLIENT_ID),
        urlenc(SCOPES),
        urlenc(&redirect),
        urlenc(&state),
        urlenc(&challenge),
    );
    app.opener()
        .open_url(&url, None::<&str>)
        .map_err(|e| format!("browser open failed: {e}"))?;
    narrate(app, "Connecting… approve in the browser");

    let code = wait_for_callback(&listener, &state)?;
    narrate(app, "Connecting… exchanging tokens");
    let tokens = exchange_code(&code, &redirect, &verifier)?;

    let auth = app.state::<SpotifyAuth>();
    let staged = {
        let mut inner = lock(&auth);
        inner.tokens = Some(tokens);
        stage_token_write(&inner)
    };
    commit_token_write(staged);
    Ok(())
}

/// Read the request head (through the blank line) with a bounded loop — a
/// single read() is not guaranteed to deliver the whole request line.
fn read_request_head(stream: &mut std::net::TcpStream) -> String {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut buf = Vec::with_capacity(2048);
    let mut chunk = [0u8; 2048];
    while buf.len() < 16_384 {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

fn respond(stream: &mut std::net::TcpStream, status: &str, body: &str) {
    let _ = stream.write_all(
        format!(
            "HTTP/1.1 {status}\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .as_bytes(),
    );
}

fn consent_page(msg: &str) -> String {
    format!(
        "<html><body style=\"font-family:sans-serif;background:#141210;color:#f5efe6;display:grid;place-items:center;height:100vh;margin:0\"><p>{msg}</p></body></html>"
    )
}

/// One-shot loopback accept: poll until OUR redirect lands (state verified)
/// or the deadline passes. Callbacks whose state doesn't match are answered
/// and ignored — any local process can hit this port, and a stray or forged
/// request must not abort the real consent still pending in the browser.
fn wait_for_callback(listener: &TcpListener, want_state: &str) -> Result<String, String> {
    let deadline = Instant::now() + AUTH_DEADLINE;
    loop {
        match listener.accept() {
            Ok((mut stream, _)) => {
                let req = read_request_head(&mut stream);
                let Some(query) = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .and_then(|path| path.strip_prefix("/callback?"))
                else {
                    // Favicons and strays — answer politely, keep waiting.
                    let _ = stream.write_all(
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                    continue;
                };
                let mut code = None;
                let mut got_state = None;
                let mut error = None;
                for pair in query.split('&') {
                    let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
                    match k {
                        "code" => code = Some(urldec(v)),
                        "state" => got_state = Some(urldec(v)),
                        "error" => error = Some(urldec(v)),
                        _ => {}
                    }
                }
                // State FIRST: a callback that isn't ours (wrong/absent
                // state) gets ignored — even an error= one. Only Spotify's
                // own redirect carries our state.
                if got_state.as_deref() != Some(want_state) {
                    respond(
                        &mut stream,
                        "404 Not Found",
                        &consent_page("Not this session."),
                    );
                    continue;
                }
                if let Some(e) = error {
                    respond(
                        &mut stream,
                        "200 OK",
                        &consent_page("Connection canceled — you can close this tab."),
                    );
                    return Err(format!("consent denied: {e}"));
                }
                respond(
                    &mut stream,
                    "200 OK",
                    &consent_page("Palette is connected — you can close this tab."),
                );
                return code.ok_or_else(|| "callback carried no code".into());
            }
            Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if Instant::now() >= deadline {
                    return Err("consent timed out (5 min)".into());
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(e) => return Err(format!("listener error: {e}")),
        }
    }
}

/// Errors: "offline: …" = transport; "token endpoint <code>: …" = served.
fn token_request(form: &[(&str, &str)]) -> Result<Tokens, String> {
    let resp = ureq::post("https://accounts.spotify.com/api/token")
        .set("User-Agent", UA)
        .timeout(TIMEOUT)
        .send_form(form);
    let resp = match resp {
        Ok(r) => r,
        Err(ureq::Error::Status(code, r)) => {
            let body = r.into_string().unwrap_or_default();
            return Err(format!("token endpoint {code}: {body}"));
        }
        Err(e) => return Err(format!("offline: {e}")),
    };
    let v: serde_json::Value = json_capped(resp, JSON_CAP).map_err(|e| e.to_string())?;
    let access = v["access_token"]
        .as_str()
        .ok_or("no access_token")?
        .to_string();
    let expires_in = v["expires_in"].as_i64().unwrap_or(3600);
    // Rotation: a refresh response may omit refresh_token AND scope (keep the
    // old ones — the caller merges); an authorization response carries both.
    // The scope fallback must NOT be the SCOPES const: has_library_scope
    // gates the heart on this string, and stamping today's requested scopes
    // onto a pre-library-consent token would re-open the click-time-403 path
    // the gate exists to avoid (quick-review catch, 2026-07-11).
    let refresh = v["refresh_token"].as_str().unwrap_or_default().to_string();
    Ok(Tokens {
        v: 1,
        access_token: access,
        refresh_token: refresh,
        expires_at_ms: unix_ms() + expires_in * 1000 - 5_000,
        scope: v["scope"].as_str().unwrap_or_default().to_string(),
    })
}

fn exchange_code(code: &str, redirect: &str, verifier: &str) -> Result<Tokens, String> {
    let mut tokens = token_request(&[
        ("grant_type", "authorization_code"),
        ("code", code),
        ("redirect_uri", redirect),
        ("client_id", SPOTIFY_CLIENT_ID),
        ("code_verifier", verifier),
    ])?;
    if tokens.scope.is_empty() {
        // A fresh authorization grants exactly what was asked (Spotify
        // consent is all-or-nothing) — only here is the const the truth.
        tokens.scope = SCOPES.to_string();
    }
    Ok(tokens)
}

/// What to do with a refresh's answer, given the session as it is now.
#[derive(Debug, PartialEq)]
enum Refreshed {
    /// Still the session that asked: store the fresh tokens.
    Store,
    /// Disconnected while the request was out.
    Gone,
    /// A new consent replaced the session; its access token.
    Replaced(String),
}

fn after_refresh(current: Option<&Tokens>, asked_with: &str) -> Refreshed {
    match current {
        None => Refreshed::Gone,
        Some(t) if t.refresh_token == asked_with => Refreshed::Store,
        Some(t) => Refreshed::Replaced(t.access_token.clone()),
    }
}

/// A valid bearer token, refreshing on demand. Refreshes are single-flighted
/// through `refresh_gate`; the state lock is never held across HTTP. On a
/// refresh that CAN'T run (offline, 5xx) the old token is returned — callers
/// distinguish "refresh actually happened" by the token changing.
/// Err = "disconnected" (no/dead session) — ONLY token-endpoint 400/401
/// (invalid_grant, invalid_client) clear the session; every other status and
/// every transient failure never does (module-header policy).
fn ensure_access(app: &AppHandle) -> Result<String, &'static str> {
    let auth = app.state::<SpotifyAuth>();
    {
        let inner = lock(&auth);
        let Some(t) = &inner.tokens else {
            return Err("disconnected");
        };
        if t.expires_at_ms - unix_ms() > REFRESH_MARGIN_MS {
            return Ok(t.access_token.clone());
        }
    }
    // Slow path: serialize refreshes; a waiter re-checks and usually finds
    // the winner's fresh token.
    let _gate = auth
        .refresh_gate
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (old_access, refresh_token, old_scope) = {
        let inner = lock(&auth);
        let Some(t) = &inner.tokens else {
            return Err("disconnected");
        };
        if t.expires_at_ms - unix_ms() > REFRESH_MARGIN_MS {
            return Ok(t.access_token.clone());
        }
        (
            t.access_token.clone(),
            t.refresh_token.clone(),
            t.scope.clone(),
        )
    };
    if refresh_token.is_empty() {
        // Shouldn't happen (authorization always grants one) — a dead
        // session, not a transient.
        clear_tokens(app);
        emit_status(app);
        return Err("disconnected");
    }
    match token_request(&[
        ("grant_type", "refresh_token"),
        ("refresh_token", &refresh_token),
        ("client_id", SPOTIFY_CLIENT_ID),
    ]) {
        Ok(mut fresh) => {
            if fresh.refresh_token.is_empty() {
                fresh.refresh_token = refresh_token.clone();
            }
            if fresh.scope.is_empty() {
                // A refresh can't widen a grant — carry the old truth.
                fresh.scope = old_scope;
            }
            let access = fresh.access_token.clone();
            let staged = {
                let mut inner = lock(&auth);
                // The state lock isn't held across the request, so the
                // session may have changed under it. A disconnect must stay
                // a disconnect: storing `fresh` here brought the session
                // (and spotify_tokens.json) back. A new consent keeps its
                // own tokens.
                match after_refresh(inner.tokens.as_ref(), &refresh_token) {
                    Refreshed::Store => {
                        inner.tokens = Some(fresh);
                        stage_token_write(&inner)
                    }
                    Refreshed::Gone => return Err("disconnected"),
                    Refreshed::Replaced(current) => return Ok(current),
                }
            };
            commit_token_write(staged);
            Ok(access)
        }
        // 400/401 served answer — the dead-grant PROOF class (invalid_grant,
        // invalid_client): the grant itself is dead (revoked, rotated away,
        // bad client) and only a re-consent heals it. Clearing here also
        // heals the "stale tokens presented as connected forever" restart
        // state. Exactly these two codes: the old blanket 4xx match also
        // caught 403/408/429, destroying a healthy session on a stray
        // rate-limit (token_request formats every non-2xx as
        // "token endpoint {code}: {body}", and nothing on the token path
        // honors Retry-After — api_call_impl's 429 arm covers only
        // api.spotify.com).
        Err(e) if e.starts_with("token endpoint 400:") || e.starts_with("token endpoint 401:") => {
            log::warn!("spotify refresh rejected: {e}");
            clear_tokens(app);
            emit_status(app);
            Err("disconnected")
        }
        // Everything else — transport failure, 403/408/429, 5xx: the session
        // may be fine — hand back the old token and let the caller treat a
        // repeat 401 as offline.
        Err(e) => {
            log::warn!("spotify refresh unavailable: {e}");
            Ok(old_access)
        }
    }
}

// ---- Web API ----

/// Call a player endpoint with one 401-refresh retry and one 429 Retry-After
/// honor. Ok(None) = 204 (no active playback) or an empty body.
pub(crate) fn api_call(
    app: &AppHandle,
    method: &str,
    url: &str,
) -> Result<Option<serde_json::Value>, &'static str> {
    api_call_impl(app, method, url, None, "disconnected")
}

/// api_call with a JSON body (start_playback's PUT play needs `uris`).
fn api_call_body(
    app: &AppHandle,
    method: &str,
    url: &str,
    body: &serde_json::Value,
) -> Result<Option<serde_json::Value>, &'static str> {
    api_call_impl(app, method, url, Some(body), "disconnected")
}

/// Whether `url` is on the Web API's own host (the trailing slash keeps
/// look-alikes such as api.spotify.com.example out).
fn is_web_api_url(url: &str) -> bool {
    url.starts_with("https://api.spotify.com/")
}

/// Keep-alive agent for Web API GETs. `ureq::request` builds a fresh agent,
/// so every call paid a new TCP + TLS handshake; discovery and search make
/// several GETs in a row. GETs only: ureq retries an idempotent request whose
/// pooled connection went stale, but not a PUT/POST, so player commands keep
/// their fresh connection.
fn get_agent() -> &'static ureq::Agent {
    static AGENT: std::sync::OnceLock<ureq::Agent> = std::sync::OnceLock::new();
    AGENT.get_or_init(|| ureq::AgentBuilder::new().build())
}

pub(crate) fn api_call_impl(
    app: &AppHandle,
    method: &str,
    url: &str,
    body: Option<&serde_json::Value>,
    on_403: &'static str,
) -> Result<Option<serde_json::Value>, &'static str> {
    // The bearer token only ever goes to the Web API. Paging follows the
    // `next` link Spotify's own answer names (library.rs), so a link that
    // points anywhere else is refused rather than handed the token.
    if !is_web_api_url(url) {
        log::warn!("spotify: refused a request outside api.spotify.com");
        return Err("offline");
    }
    let mut token = ensure_access(app)?;
    let mut refreshed = false;
    let mut waited_429 = false;
    loop {
        let req = if method == "GET" {
            get_agent().request(method, url)
        } else {
            ureq::request(method, url)
        };
        let req = req
            .set("User-Agent", UA)
            .set("Authorization", &format!("Bearer {token}"))
            .timeout(TIMEOUT);
        // Non-GETs must carry an explicit body even when empty: ureq's
        // bodyless call() sends no Content-Length and Spotify's edge answers
        // 411 "Length Required" — which read as "Spotify unreachable" on
        // every play_now and silently starved the feeder (first live soak,
        // 2026-07-11; GETs were never affected, which is why search/enrich
        // worked).
        let resp = match (method, body) {
            ("GET", _) => req.call(),
            (_, Some(b)) => req
                .set("Content-Type", "application/json")
                .send_string(&b.to_string()),
            (_, None) => req.send_bytes(&[]),
        };
        match resp {
            Ok(r) => {
                if r.status() == 204 {
                    return Ok(None);
                }
                // A GET's body is the answer — a garbled one is a failure.
                // POST answers (200/202) may carry no body; that's success.
                if method == "GET" {
                    return json_capped::<serde_json::Value>(r, JSON_CAP)
                        .map(Some)
                        .map_err(|_| "offline");
                }
                return Ok(json_capped::<serde_json::Value>(r, JSON_CAP).ok());
            }
            Err(ureq::Error::Status(401, _)) if !refreshed => {
                refreshed = true;
                // Force a real refresh by expiring the cached token.
                {
                    let auth = app.state::<SpotifyAuth>();
                    let mut inner = lock(&auth);
                    if let Some(t) = inner.tokens.as_mut() {
                        t.expires_at_ms = 0;
                    }
                }
                let fresh = ensure_access(app)?;
                if fresh == token {
                    // The refresh couldn't run (offline/5xx) — retrying the
                    // same token would 401 into the destroy path below. The
                    // session may be fine; report transient.
                    return Err("offline");
                }
                token = fresh;
            }
            Err(ureq::Error::Status(401, _)) => {
                // A genuinely fresh token still 401s — the session is dead.
                clear_tokens(app);
                emit_status(app);
                return Err("disconnected");
            }
            Err(ureq::Error::Status(403, _)) => {
                // 403 is ambiguous on player endpoints (insufficient scope,
                // but ALSO Spotify's Premium-required answer) and definitive
                // on library endpoints (the dev-mode endpoint block). The
                // caller picks the mapping; nothing here destroys tokens —
                // a re-consent is available from the tray any time.
                return Err(on_403);
            }
            Err(ureq::Error::Status(429, r)) if !waited_429 => {
                waited_429 = true;
                let wait = r
                    .header("Retry-After")
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or(1)
                    .min(10);
                std::thread::sleep(Duration::from_secs(wait));
            }
            // Served 5xx and transport failures both mean "can't read the
            // queue right now" — deliberately one bucket for the UI (unlike
            // lyrics.rs, nothing here must avoid caching a miss).
            Err(ureq::Error::Status(_, _)) => return Err("offline"),
            Err(_) => return Err("offline"),
        }
    }
}

/// Width a row cover must reach: rows draw art at up to 48 CSS px (Search's
/// header tile), which is 96 device px at 200% Windows scaling. Spotify's
/// album rungs are 640/300/64, so this lands on 300; the old 64px floor was
/// upscaled at any scaling above 100% (Thien, 2026-11-07: covers looked low
/// quality). The frontend resamples it down to the box (lib/crispArt.ts).
const ROW_ART_MIN_PX: i64 = 96;

/// Smallest image ≥ROW_ART_MIN_PX wins; Spotify orders images largest-first,
/// so the fallback (no usable widths) is also the LAST entry. Playlist images
/// often carry null widths (a mosaic or an upload), which lands on that
/// fallback.
pub(crate) fn small_image(images: &serde_json::Value) -> Option<String> {
    images
        .as_array()
        .and_then(|imgs| {
            imgs.iter()
                .rfind(|i| i["width"].as_i64().unwrap_or(0) >= ROW_ART_MIN_PX)
                .or_else(|| imgs.last())
        })
        .and_then(|i| i["url"].as_str())
        .map(String::from)
}

/// The widest image (Spotify's 640px rung for albums). Images come
/// largest-first, so a list with no usable widths falls back to the FIRST.
pub(crate) fn large_image(images: &serde_json::Value) -> Option<String> {
    let imgs = images.as_array()?;
    imgs.iter()
        .filter(|i| i["width"].as_i64().is_some())
        .max_by_key(|i| i["width"].as_i64().unwrap_or(0))
        .or_else(|| imgs.first())
        .and_then(|i| i["url"].as_str())
        .map(String::from)
}

/// Parse one queue/currently-playing item. Non-track items (episodes) map
/// with best-effort fields; anything without a uri is dropped by the caller.
pub(crate) fn parse_track(v: &serde_json::Value) -> Option<QueueTrack> {
    let uri = v["uri"].as_str()?.to_string();
    let artist = v["artists"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x["name"].as_str())
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default();
    let art_url = small_image(&v["album"]["images"]);
    Some(QueueTrack {
        uri,
        title: v["name"].as_str().unwrap_or_default().to_string(),
        artist,
        album: v["album"]["name"].as_str().unwrap_or_default().to_string(),
        duration_ms: v["duration_ms"].as_i64().unwrap_or(0),
        art_url,
    })
}

/// One "queue" POST: append a track to the END of Spotify's real queue —
/// the up-next feeder's rung and the jump's re-queue primitive.
pub fn add_to_queue(app: &AppHandle, uri: &str) -> Result<(), &'static str> {
    api_call(
        app,
        "POST",
        &format!(
            "https://api.spotify.com/v1/me/player/queue?uri={}",
            urlenc(uri)
        ),
    )
    .map(|_| ())
}

fn next_track(app: &AppHandle) -> Result<(), &'static str> {
    api_call(app, "POST", "https://api.spotify.com/v1/me/player/next").map(|_| ())
}

/// The user's queue (currently playing + up next), read fresh every call —
/// the only consumers are play_now's positioning and upnext's fed-item
/// reconcile, and both must never act on a stale snapshot (the jump skips by
/// position). Deliberately no enrichment here: mid-jump snapshots reflect
/// transient skipped-through tracks, and enriching from one could stamp a
/// wrong uri (enrich_now / verified landings are the enrichment paths). The
/// old cached frontend read (spotify_queue + its 5s cache) was removed
/// 2026-07-15 — the queue UI is Palette-managed (upnext.rs) and never called
/// it. Note Spotify mixes user-queued and autoplay items with no distinction
/// and caps at ~20 items.
pub(crate) fn queue_fresh(app: &AppHandle) -> QueueResult {
    match api_call(app, "GET", "https://api.spotify.com/v1/me/player/queue") {
        Err(status) => QueueResult::bare(status),
        Ok(None) => QueueResult::bare("no_playback"),
        Ok(Some(v)) => {
            let currently_playing = parse_track(&v["currently_playing"]);
            let queue: Vec<_> = v["queue"]
                .as_array()
                .map(|items| items.iter().filter_map(parse_track).collect())
                .unwrap_or_default();
            let positions_complete = v["queue"]
                .as_array()
                .is_some_and(|items| items.len() == queue.len());
            if currently_playing.is_none() && v["queue"].as_array().is_none() {
                QueueResult::bare("no_playback")
            } else {
                QueueResult {
                    status: "ok".into(),
                    currently_playing,
                    queue,
                    positions_complete,
                }
            }
        }
    }
}

// ---- play_now: the context-preserving jump ----

/// Play `uri` NOW without losing the playlist context or the rest of the
/// queue. Never `PUT /me/player/play` with bare uris (that kills the
/// context — Thien's explicit constraint): the target is positioned in the
/// explicit queue via a verified insertion, then advanced one observed step
/// at a time. Playlist continuation is never used as a skip plan. Preserved
/// explicit items are restored after a verified landing.
///
/// Returns: "ok" | "busy" | "queued" | "gone" | "diverged" | "partial" | "no_device"
/// (nothing playing AND Spotify open nowhere it can play) | "disconnected" |
/// "offline". From silence it starts playback outright (start_playback).
pub fn play_now(app: &AppHandle, uri: &str) -> &'static str {
    let auth = app.state::<SpotifyAuth>();
    let upnext = app.state::<crate::upnext::UpNext>();
    let Some(_jump) = crate::upnext::JumpGuard::start(&upnext, &auth.jump_in_flight) else {
        return "busy";
    };
    let Some(_feed) = crate::upnext::pause_feeding(&upnext) else {
        return "busy";
    };
    let outcome = jump(app, uri);
    // NO jump-cancel on "diverged" — upnext::try_queue_skip deliberately
    // lets suppression ride out its window there (the outcome is genuinely
    // uncertain; skips DID happen), and a blanket cancel here would undo
    // that call (quick-review catch). Pre-arm failures (gone/no_device/...)
    // never emitted the arm, and the 6s expiry covers the rest.
    outcome
}

/// The device a PUT play should target: the active one — but never a
/// restricted one (Connect hardware that rejects Web API commands with a
/// 403) — else the first commandable device. Err("no_device") = Spotify
/// isn't open anywhere it can play.
pub(crate) fn pick_device(app: &AppHandle) -> Result<String, &'static str> {
    let devices = match api_call(app, "GET", "https://api.spotify.com/v1/me/player/devices") {
        Ok(Some(v)) => v,
        Ok(None) => return Err("no_device"),
        Err(e) => return Err(e),
    };
    let list = devices["devices"].as_array().cloned().unwrap_or_default();
    let commandable = |d: &&serde_json::Value| d["is_restricted"].as_bool() != Some(true);
    let dev = list
        .iter()
        .filter(commandable)
        .find(|d| d["is_active"].as_bool() == Some(true))
        .or_else(|| list.iter().find(commandable));
    dev.and_then(|d| d["id"].as_str())
        .map(String::from)
        .ok_or("no_device")
}

/// Start playback of `uri` from SILENCE. play_now's never-PUT-play-uris rule
/// exists to protect a live playlist context — from no_playback there is no
/// context to kill, and the bare-uris PUT on the best available device is
/// exactly right (the search window's headline case: summon, type, play, with
/// nothing running). "ok" | "no_device" | "disconnected" | "offline".
fn start_playback(app: &AppHandle, uri: &str) -> &'static str {
    let id = match pick_device(app) {
        Ok(id) => id,
        Err(e) => return e,
    };
    if let Err(e) = api_call_body(
        app,
        "PUT",
        &format!(
            "https://api.spotify.com/v1/me/player/play?device_id={}",
            urlenc(&id)
        ),
        &serde_json::json!({ "uris": [uri] }),
    ) {
        return e;
    }
    // Verify the landing — never trust command answers (matrix finding 3;
    // jump() re-reads the same way). A device that accepted the PUT and
    // then went dead reports "diverged": honest uncertainty, retryable.
    for _ in 0..3 {
        std::thread::sleep(Duration::from_millis(400));
        if let Ok(Some(v)) = api_call(
            app,
            "GET",
            "https://api.spotify.com/v1/me/player/currently-playing",
        ) {
            if v["item"]["uri"].as_str() == Some(uri) {
                if let Some(t) = parse_track(&v["item"]) {
                    update_now(app, &t);
                }
                return "ok";
            }
        }
    }
    "diverged"
}

/// Play a whole playlist (or Liked Songs) as the new context, optionally
/// starting at one of its songs — the Search window's Library section.
/// This is the one sanctioned context REPLACEMENT: the user picked a
/// playlist, so swapping the context is the point. It still never sends bare
/// `uris` (the play_now rule) — `context_uri` + an `offset` keeps the
/// playlist running after the song.
///
/// Verified by re-reading currently-playing (never trust the PUT's answer):
/// the context must match, and the offset song must be the item when one was
/// given. Liked Songs plays as `spotify:user:<id>:collection`; Spotify may
/// report that context in another spelling, so any `…:collection` context
/// counts there.
///
/// Returns: "ok" | "busy" | "no_device" | "forbidden" (403: Spotify answers
/// this for non-Premium playback and restricted devices) | "diverged" |
/// "disconnected" | "offline".
pub fn play_context(app: &AppHandle, context_uri: &str, offset_uri: Option<&str>) -> &'static str {
    let auth = app.state::<SpotifyAuth>();
    let upnext = app.state::<crate::upnext::UpNext>();
    // Same exclusion as play_now: one playback rewrite at a time, and the
    // up-next feeder holds still while the context changes under it.
    let Some(_jump) = crate::upnext::JumpGuard::start(&upnext, &auth.jump_in_flight) else {
        return "busy";
    };
    let Some(_feed) = crate::upnext::pause_feeding(&upnext) else {
        return "busy";
    };
    let id = match pick_device(app) {
        Ok(id) => id,
        Err(e) => return e,
    };
    let mut body = serde_json::json!({ "context_uri": context_uri });
    if let Some(o) = offset_uri {
        body["offset"] = serde_json::json!({ "uri": o });
    }
    if let Err(e) = api_call_impl(
        app,
        "PUT",
        &format!(
            "https://api.spotify.com/v1/me/player/play?device_id={}",
            urlenc(&id)
        ),
        Some(&body),
        "forbidden",
    ) {
        return e;
    }
    let collection = context_uri.ends_with(":collection");
    for _ in 0..4 {
        std::thread::sleep(Duration::from_millis(450));
        let Ok(Some(v)) = api_call(
            app,
            "GET",
            "https://api.spotify.com/v1/me/player/currently-playing",
        ) else {
            continue;
        };
        let ctx = v["context"]["uri"].as_str().unwrap_or_default();
        let ctx_ok = ctx == context_uri || (collection && ctx.ends_with(":collection"));
        // Track relinking: Spotify may play a market-specific copy of the
        // requested song and report the original under `linked_from`.
        let item = v["item"]["uri"].as_str();
        let linked = v["item"]["linked_from"]["uri"].as_str();
        let item_ok = offset_uri.is_none_or(|o| item == Some(o) || linked == Some(o));
        if ctx_ok && item_ok {
            if let Some(t) = parse_track(&v["item"]) {
                update_now(app, &t);
            }
            return "ok";
        }
    }
    "diverged"
}

fn jump(app: &AppHandle, target: &str) -> &'static str {
    // 1. Where is the target? (Fresh read — positions go stale in seconds.)
    let q = queue_fresh(app);
    match q.status.as_str() {
        "ok" => {}
        // Nothing playing = nothing to jump within — start from silence
        // instead (see start_playback; this is the search window's core promise).
        "no_playback" => return start_playback(app, target),
        "disconnected" => return "disconnected",
        _ => return "offline",
    }
    if !q.positions_complete || q.currently_playing.is_none() {
        return "offline"; // membership-only data cannot establish skip offsets
    }
    if q.currently_playing
        .as_ref()
        .is_some_and(|t| t.uri == target)
    {
        return "ok"; // already playing
    }
    // A first-position target requires no traversal and no added duplicate.
    // Otherwise ALWAYS establish an explicit insertion: presence farther down
    // this mixed list is not evidence that the user queued that occurrence.
    let (plan, end) = if q.queue.first().is_some_and(|t| t.uri == target) {
        (q.clone(), 0)
    } else {
        if let Err(status) = add_to_queue(app, target) {
            return status;
        }
        let before: Vec<_> = q.queue.iter().map(|t| t.uri.as_str()).collect();
        let mut confirmed = None;
        for _ in 0..6 {
            std::thread::sleep(Duration::from_millis(250));
            let next = queue_fresh(app);
            if next.status != "ok" || !next.positions_complete {
                break;
            }
            if next.currently_playing.as_ref().map(|t| &t.uri)
                != q.currently_playing.as_ref().map(|t| &t.uri)
            {
                break; // playback moved during the append; no stale skip plan
            }
            let after: Vec<_> = next.queue.iter().map(|t| t.uri.as_str()).collect();
            if let Some(end) = crate::spotify_jump::insertion(&before, &after, target) {
                confirmed = Some((next, end));
                break;
            }
        }
        let Some(plan) = confirmed else {
            log::warn!("spotify jump: append accepted but insertion unconfirmed; no skips issued");
            crate::upnext::remember_accepted_front(app, target);
            return "queued"; // don't invite a retry that would append another copy
        };
        plan
    };
    let target_track = &plan.queue[end];
    log::info!(
        "spotify jump: confirmed path, steps={}, preserved_prefix={}",
        end + 1,
        end
    );

    // Arm the pill's announcement suppression in EVERY realm before skipping.
    // The queue UI arms its own realm frontend-side, but a search-initiated
    // play runs in a different webview — the pill's realm only hears about
    // it through this event (same payload as upnext's queue-aware skip).
    let _ = app.emit(
        "spotify-jump",
        serde_json::json!({ "title": target_track.title, "artist": target_track.artist }),
    );

    // Each transition is observed before issuing the next command. A stale
    // URI (especially repeated songs) cannot authorize another blind skip.
    let mut previous = plan.clone();
    let mut landed_track = None;
    for i in 0..=end {
        let expected = &plan.queue[i];
        let remaining: Vec<_> = plan.queue[i + 1..].iter().map(|t| t.uri.as_str()).collect();
        let previous_queue: Vec<_> = previous.queue.iter().map(|t| t.uri.as_str()).collect();
        let sent = next_track(app).is_ok();
        let mut observed = None;
        let mut left_previous = false;
        // Even a failed request can have reached Spotify. Observe it, but do
        // not continue a sequence after an uncertain command result.
        for _ in 0..6 {
            std::thread::sleep(Duration::from_millis(250));
            let next = queue_fresh(app);
            if next.status != "ok" {
                break;
            }
            left_previous |= next.currently_playing.as_ref().is_some_and(|t| {
                Some(&t.uri) != previous.currently_playing.as_ref().map(|p| &p.uri)
            });
            if !next.positions_complete {
                break;
            }
            let queue: Vec<_> = next.queue.iter().map(|t| t.uri.as_str()).collect();
            if crate::spotify_jump::landed(
                next.currently_playing.as_ref().map(|t| t.uri.as_str()),
                &queue,
                &expected.uri,
                &remaining,
                previous.currently_playing.as_ref().map(|t| t.uri.as_str()),
                &previous_queue,
            ) {
                observed = Some(next);
                break;
            }
            if next.currently_playing.as_ref().map(|t| &t.uri)
                != previous.currently_playing.as_ref().map(|t| &t.uri)
                && next.currently_playing.as_ref().map(|t| &t.uri) != Some(&expected.uri)
            {
                break; // another song arrived; stop instead of chasing the target
            }
        }
        let Some(next) = observed else {
            // Restore only songs VERIFIED to have been left behind. The last
            // observed intermediate may still be playing; never duplicate it.
            requeue(
                app,
                &plan.queue[..crate::spotify_jump::consumed_prefix(i, left_previous)],
            );
            log::warn!("spotify jump: transition {} unconfirmed; stopped", i + 1);
            return "diverged";
        };
        if !sent && i != end {
            requeue(app, &plan.queue[..i]);
            return "diverged";
        }
        landed_track = next.currently_playing.clone();
        previous = next;
    }

    // The appended copy replaces one existing explicit target, if present.
    // Otherwise appending + replaying the old copy would create a duplicate.
    let prefix: Vec<_> = plan.queue[..end].iter().map(|t| t.uri.as_str()).collect();
    let restore: Vec<_> = crate::spotify_jump::restore_indices(&prefix, target)
        .into_iter()
        .map(|i| plan.queue[i].clone())
        .collect();
    let requeued_ok = requeue(app, &restore);
    if let Some(t) = landed_track {
        update_now(app, &t);
    }
    if !requeued_ok {
        return "partial";
    }
    "ok"
}

fn requeue(app: &AppHandle, items: &[QueueTrack]) -> bool {
    let mut ok = true;
    for t in items {
        if add_to_queue(app, &t.uri).is_err() {
            ok = false;
        }
        std::thread::sleep(Duration::from_millis(120));
    }
    ok
}

// ---- the current-track memory (history enrichment + similar.rs's seed) ----

/// The single writer of the current-track memory: stamp history's candidate
/// and remember the uri. Callers hand it a track they TRUST: a settled
/// currently-playing read (enrich_now) or a verified jump landing — never a
/// mid-jump snapshot.
pub(crate) fn update_now(app: &AppHandle, t: &QueueTrack) {
    crate::history::enrich_uri(app, &t.title, &t.artist, &t.uri);
    let auth = app.state::<SpotifyAuth>();
    let mut inner = lock(&auth);
    // A disconnect can race this in-flight read — its clear must win.
    if inner.tokens.is_some() {
        inner.now_uri = Some(t.uri.clone());
    }
}

// ---- history enrichment + uri resolution ----

/// How many times the enrichment re-reads when currently-playing still
/// describes something other than what GSMTC says is playing, and how long
/// it waits between reads. The Web API can trail the desktop client by a
/// beat after a change. Past the last retry the read is used as it is, so a
/// title or album that is simply spelled differently by the two sources
/// costs a few extra reads, never the enrichment.
const ENRICH_STALE_RETRIES: u32 = 3;
const ENRICH_RETRY_MS: u64 = 1_000;

/// True when an enrichment read describes the track GSMTC reported (`want`
/// is its title and album). Album is the field that tells two releases of
/// one song apart (single vs album version); an empty album on either side
/// can't disagree. Pure, for tests.
fn read_matches(t: &QueueTrack, want: &(String, String)) -> bool {
    let norm = |s: &str| s.trim().to_lowercase();
    let (title, album) = want;
    norm(&t.title) == norm(title)
        && (album.trim().is_empty() || t.album.trim().is_empty() || norm(&t.album) == norm(album))
}

/// Stamp the CURRENT track's uri onto history's in-flight candidate. Fired
/// once per track change from the media loop (via upnext::tick) while
/// connected and Spotify is active — this is the path that makes history
/// rows actionable (play-now/+ anchor by uri). The v0.6.0 wiring only
/// enriched from queue reads the shipped UI never performs, so no entry
/// ever earned a uri and the up-next list was unbootstrappable (Thien's
/// live find, 2026-07-11).
///
/// Also fired on a release switch: the same song (title and artist) started
/// from another album, e.g. the single picked from Search while the album
/// version was playing. The full-size cover is dropped right away, because
/// the frontend can only match it by title and artist, which both releases
/// share. Without that, Focus kept the first release's cover for the whole
/// listen (Thien, 2026-11-09). `title` and `album` are what GSMTC reports;
/// the read waits for currently-playing to agree with them.
///
/// One read runs at a time. A request that arrives mid-read is not dropped:
/// it marks `enrich_again` and the running worker reads once more, with the
/// newest title and album.
pub fn enrich_now(app: &AppHandle, title: &str, album: &str) {
    if !connected(app) {
        return;
    }
    let auth = app.state::<SpotifyAuth>();
    let cleared = {
        let mut inner = lock(&auth);
        inner.enrich_want = Some((title.to_string(), album.to_string()));
        inner.now_cover.take().is_some()
    };
    if cleared {
        emit_now_cover(app);
    }
    auth.enrich_again.store(true, Ordering::SeqCst);
    if auth
        .enrich_in_flight
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let auth = app.state::<SpotifyAuth>();
        loop {
            {
                // RAII reset — a panic in the read/parse below would otherwise
                // leak enrich_in_flight SET and stop all further enrichment
                // this run.
                let _flag = FlagGuard::new(&auth.enrich_in_flight);
                while auth.enrich_again.swap(false, Ordering::SeqCst) {
                    enrich_once(&app);
                }
            }
            // A request that landed after the last swap but before the flag
            // reset saw the flag still set and left its work to us.
            if !auth.enrich_again.load(Ordering::SeqCst)
                || auth
                    .enrich_in_flight
                    .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                    .is_err()
            {
                break;
            }
        }
    });
}

/// One enrichment pass: read currently-playing (re-reading while it still
/// trails GSMTC), then stamp the uri, the full-size cover and the device.
fn enrich_once(app: &AppHandle) {
    let auth = app.state::<SpotifyAuth>();
    let want = lock(&auth).enrich_want.clone();
    let mut tries = 0;
    let v = loop {
        let Ok(Some(v)) = api_call(
            app,
            "GET",
            "https://api.spotify.com/v1/me/player/currently-playing",
        ) else {
            return;
        };
        let current = match (&want, parse_track(&v["item"])) {
            (Some(w), Some(t)) => read_matches(&t, w),
            _ => true,
        };
        // A newer request is waiting: let it read for its own track.
        if current || tries >= ENRICH_STALE_RETRIES || auth.enrich_again.load(Ordering::SeqCst) {
            break v;
        }
        tries += 1;
        std::thread::sleep(Duration::from_millis(ENRICH_RETRY_MS));
    };
    let track = parse_track(&v["item"]);
    if let Some(t) = &track {
        update_now(app, t);
    }
    // Same read: the full-size cover for Focus. Tagged with the
    // track it belongs to; emitted only on a real change.
    let cover = track.and_then(|t| {
        large_image(&v["item"]["album"]["images"]).map(|url| NowCover {
            title: t.title,
            artist: t.artist,
            url,
        })
    });
    let cover_changed = {
        let mut inner = lock(&auth);
        if inner.tokens.is_some() && inner.now_cover != cover {
            inner.now_cover = cover;
            true
        } else {
            false
        }
    };
    if cover_changed {
        emit_now_cover(app);
    }
    // Same read, no extra call: capture WHICH device is playing so the
    // UI can explain a quiet waveform (audio is elsewhere, not paused).
    // Computer/local → None. Only emit on a real change; the seed
    // command covers a frontend that mounts between changes. Guarded
    // against a racing disconnect exactly like update_now.
    let device = parse_device(&v);
    let changed = {
        let mut inner = lock(&auth);
        if inner.tokens.is_some() && inner.active_device != device {
            inner.active_device = device;
            true
        } else {
            false
        }
    };
    if changed {
        emit_device(app);
    }
}

/// Raw ranked track search — the search window's list and the fielded resolvers'
/// substrate. Ok(empty) = the API answered with no hits.
pub fn search_tracks(
    app: &AppHandle,
    query: &str,
    limit: u32,
) -> Result<Vec<QueueTrack>, &'static str> {
    let url = format!(
        "https://api.spotify.com/v1/search?type=track&limit={limit}&q={}",
        urlenc(query)
    );
    let v = api_call(app, "GET", &url)?;
    Ok(v.and_then(|v| {
        v["tracks"]["items"]
            .as_array()
            .map(|items| items.iter().filter_map(parse_track).collect())
    })
    .unwrap_or_default())
}

/// Resolve the best-matching track by search — the path for history entries
/// logged before enrichment existed (or from Apple Music sessions), and the
/// track builder for more-like-this. Best match = same title (ci) + artist
/// overlap, first 5 results.
pub fn search_best(app: &AppHandle, title: &str, artist: &str) -> Option<QueueTrack> {
    let items = search_tracks(app, &format!("track:{title} artist:{artist}"), 5).ok()?;
    let title_lc = title.trim().to_lowercase();
    let artist_lc = artist.trim().to_lowercase();
    items
        .iter()
        .find(|t| {
            let a = t.artist.trim().to_lowercase();
            t.title.trim().to_lowercase() == title_lc
                && (artist_lc.is_empty() || a.contains(&artist_lc) || artist_lc.contains(&a))
        })
        // Fall back to Spotify's own top hit — search relevance is usually
        // right even when metadata strings differ (remaster suffixes etc).
        .or_else(|| items.first())
        .cloned()
}

pub fn search_track(app: &AppHandle, title: &str, artist: &str) -> Option<String> {
    search_best(app, title, artist).map(|t| t.uri)
}

/// Fresh uri and progress of the current item — upnext's replay check.
pub(crate) fn playing_progress(app: &AppHandle) -> Option<(String, i64)> {
    let v = api_call(
        app,
        "GET",
        "https://api.spotify.com/v1/me/player/currently-playing",
    )
    .ok()??;
    Some((
        v["item"]["uri"].as_str()?.to_owned(),
        v["progress_ms"].as_i64()?,
    ))
}

/// The current track's uri, if the enrichment has seen one.
pub fn now_uri(app: &AppHandle) -> Option<String> {
    let auth = app.state::<SpotifyAuth>();
    let inner = lock(&auth);
    inner.now_uri.clone()
}

// ---- commands ----

/// Search-resolve a uri for a history row that never got enriched. Returns
/// null on no match / disconnected / offline — the UI toasts.
#[tauri::command]
pub async fn spotify_resolve_uri(app: AppHandle, title: String, artist: String) -> Option<String> {
    tauri::async_runtime::spawn_blocking(move || search_track(&app, &title, &artist))
        .await
        .unwrap_or_else(|e| {
            log::error!("spotify resolve task panicked: {e}");
            None
        })
}

#[tauri::command]
pub async fn spotify_status(app: AppHandle) -> SpotifyStatus {
    SpotifyStatus {
        connected: connected(&app),
    }
}

/// Seed for the "spotify-device" event — the active non-PC device (or null),
/// so a window mounting between track changes still gets the current tag.
#[tauri::command]
pub async fn spotify_device(app: AppHandle) -> Option<SpotifyDevice> {
    lock(&app.state::<SpotifyAuth>()).active_device.clone()
}

/// Seed for the "spotify-now-cover" event, for a Focus window that opens
/// between track changes.
#[tauri::command]
pub async fn spotify_now_cover(app: AppHandle) -> Option<NowCover> {
    lock(&app.state::<SpotifyAuth>()).now_cover.clone()
}

/// The connected account's display name (prefs "Connected as {name}"), via a
/// GET /me. Falls back to the account id, then None. Blocking HTTP on the
/// dedicated pool. Never destroys tokens (api_call's own 401 path handles a
/// dead session).
#[tauri::command]
pub async fn spotify_display_name(app: AppHandle) -> Option<String> {
    tauri::async_runtime::spawn_blocking(move || {
        match api_call(&app, "GET", "https://api.spotify.com/v1/me") {
            Ok(Some(v)) => v["display_name"]
                .as_str()
                .filter(|s| !s.is_empty())
                .or_else(|| v["id"].as_str())
                .map(String::from),
            _ => None,
        }
    })
    .await
    .unwrap_or(None)
}

#[tauri::command]
pub async fn spotify_disconnect(app: AppHandle) {
    disconnect(&app);
}

/// The context-preserving jump (from silence: an outright start). Statuses:
/// ok | busy (a jump is already running — ignore) | no_device (nothing
/// playing and Spotify open nowhere) | gone | diverged (concurrent user
/// action; stopped) | partial (re-queue incomplete) | disconnected |
/// offline. Up to ~several seconds of blocking work — dedicated pool.
#[tauri::command]
pub async fn spotify_play_now(app: AppHandle, uri: String) -> String {
    tauri::async_runtime::spawn_blocking(move || play_now(&app, &uri).to_string())
        .await
        .unwrap_or_else(|e| {
            log::error!("spotify play_now task panicked: {e}");
            "offline".into()
        })
}

#[derive(Serialize, Clone)]
pub struct SearchResult {
    /// "ok" | "disconnected" | "offline"
    pub status: String,
    pub tracks: Vec<QueueTrack>,
}

/// Free-text track search for the search window. Ok + empty list = a real "no
/// hits" answer.
#[tauri::command]
pub async fn spotify_search(app: AppHandle, query: String, limit: Option<u32>) -> SearchResult {
    tauri::async_runtime::spawn_blocking(move || {
        let limit = limit.unwrap_or(8).clamp(1, 20);
        match search_tracks(&app, &query, limit) {
            Ok(tracks) => SearchResult {
                status: "ok".into(),
                tracks,
            },
            Err(e) => SearchResult {
                status: e.into(),
                tracks: Vec::new(),
            },
        }
    })
    .await
    .unwrap_or_else(|e| {
        log::error!("spotify search task panicked: {e}");
        SearchResult {
            status: "offline".into(),
            tracks: Vec::new(),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::{
        after_refresh, is_web_api_url, large_image, read_matches, small_image, QueueTrack,
        Refreshed, Tokens,
    };
    use serde_json::json;

    #[test]
    fn the_token_only_goes_to_the_web_api() {
        assert!(is_web_api_url(
            "https://api.spotify.com/v1/me/tracks?offset=50&limit=50"
        ));
        assert!(!is_web_api_url("https://api.spotify.com.example/v1/me"));
        assert!(!is_web_api_url("http://api.spotify.com/v1/me"));
        assert!(!is_web_api_url(
            "https://example.com/?https://api.spotify.com/"
        ));
        assert!(!is_web_api_url("https://api.spotify.com@example.com/v1"));
    }

    #[test]
    fn a_refresh_never_brings_back_a_session_that_ended_meanwhile() {
        let session = |refresh: &str, access: &str| Tokens {
            v: 1,
            access_token: access.into(),
            refresh_token: refresh.into(),
            expires_at_ms: 0,
            scope: String::new(),
        };
        assert_eq!(
            after_refresh(Some(&session("r1", "a1")), "r1"),
            Refreshed::Store
        );
        // Disconnected while the request was out.
        assert_eq!(after_refresh(None, "r1"), Refreshed::Gone);
        // Connected again meanwhile: the new consent's tokens stand.
        assert_eq!(
            after_refresh(Some(&session("r2", "a2")), "r1"),
            Refreshed::Replaced("a2".into())
        );
    }

    fn track(title: &str, album: &str) -> QueueTrack {
        QueueTrack {
            uri: "spotify:track:x".into(),
            title: title.into(),
            artist: "John Summit".into(),
            album: album.into(),
            duration_ms: 220_000,
            art_url: None,
        }
    }

    #[test]
    fn enrichment_read_must_match_the_release_gsmtc_reports() {
        let want = (
            "Go Back (feat. Julia Church)".to_string(),
            "Go Back".to_string(),
        );
        assert!(read_matches(
            &track("Go Back (feat. Julia Church)", "Go Back"),
            &want
        ));
        assert!(read_matches(
            &track(" go back (feat. julia church) ", "GO BACK"),
            &want
        ));
        // currently-playing still on the first release: re-read.
        assert!(!read_matches(
            &track("Go Back (feat. Julia Church)", "Comfort In Chaos"),
            &want
        ));
        // ...or still on the previous song.
        assert!(!read_matches(&track("Other", "Go Back"), &want));
        // An empty album on either side can't disagree.
        let no_album = ("Go Back (feat. Julia Church)".to_string(), String::new());
        assert!(read_matches(
            &track("Go Back (feat. Julia Church)", "Comfort In Chaos"),
            &no_album
        ));
        assert!(read_matches(
            &track("Go Back (feat. Julia Church)", ""),
            &want
        ));
    }

    #[test]
    fn small_image_takes_the_300_rung_for_rows() {
        let imgs = json!([
            {"url": "big", "width": 640, "height": 640},
            {"url": "mid", "width": 300, "height": 300},
            {"url": "tiny", "width": 64, "height": 64},
        ]);
        assert_eq!(small_image(&imgs).as_deref(), Some("mid"));
    }

    #[test]
    fn large_image_takes_the_widest_rung() {
        let imgs = json!([
            {"url": "mid", "width": 300, "height": 300},
            {"url": "big", "width": 640, "height": 640},
            {"url": "tiny", "width": 64, "height": 64},
        ]);
        assert_eq!(large_image(&imgs).as_deref(), Some("big"));
        let upload = json!([{"url": "upload", "width": null, "height": null}]);
        assert_eq!(large_image(&upload).as_deref(), Some("upload"));
        assert_eq!(large_image(&json!([])), None);
    }

    #[test]
    fn small_image_falls_back_to_the_last_entry() {
        let imgs = json!([{"url": "upload", "width": null, "height": null}]);
        assert_eq!(small_image(&imgs).as_deref(), Some("upload"));
        assert_eq!(small_image(&json!([])), None);
    }
}
