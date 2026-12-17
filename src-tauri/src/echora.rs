//! Opt-in word timing from the Echora Kara 700M aligner (its own Python
//! pipeline, on the GPU) instead of MMS_FA, for a PC that has Echora set up
//! (Thien's). Nothing of Echora ships with Palette: it runs only where
//! `PALETTE_ECHORA` names an existing launcher, and the Prefs switch
//! (`SETTING`, shown only then) turns it off again. Everywhere else
//! Palette uses MMS as before.
//!
//! The launcher (a .cmd on Thien's PC, in C:\Projects\echora-bench) starts
//! Echora's JSON-lines worker (`python -m echora_kara.inference.worker`)
//! with its venv and environment. The worker keeps the model loaded between
//! songs; it is stopped after `IDLE` so it doesn't hold the GPU's memory
//! while a game runs.
//!
//! Echora aligns the whole recording without the LRC's line stamps
//! (2026-12-09 bench: JamendoLyrics 97.7% of words within 300 ms against
//! MMS's 95.4%; Korean CSD roughly level). Thien, by ear (2026-12-10): "it
//! gets rhythm of songs so well it make it so much livelier". Its syncs live
//! in their own folder (`CACHE_DIR`), so switching it off shows MMS's again.
use crate::align::{tokenize, TimeMap, TimedLine, Word, WordPoint};
use std::{
    fs::File,
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError},
        Mutex, OnceLock,
    },
    time::{Duration, Instant},
};

pub const CACHE_DIR: &str = "karaoke-echora-v1";
/// `/2` (2026-12-14): bracketed and far-off lines fitted into their own
/// row instead of left overlapping or cleared, and `rough` saved. A `/1`
/// sync still shows; the next whole listen learns it again.
pub const RECIPE: &str = "echora-700m/2";
pub const EARLIER_RECIPES: &[&str] = &["echora-700m/1"];
/// Whole listens a sync with rough lines is learned from before it's left
/// as it is. Echora hears the same song much the same way each time, so
/// past a few tries another listen is GPU time for nothing.
pub const MAX_LISTENS: u32 = 3;
const IDLE: Duration = Duration::from_secs(5 * 60);
/// Longest wait for one reply. A cold start (model load) took ~30 s and a
/// warm song ~8 s on Thien's PC; past this the worker is taken as hung
/// and ended, so it can't hold up every later sync.
const REPLY_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const HZ: u32 = 16_000;
/// A line whose first word lands this much further from its LRC stamp than
/// the song's usual offset is moved into its own row (`fit_derailed`).
/// Not lower: a single LRC stamp off by 1.5-2.5 s happens
/// (docs/specs/2026-11-13-karaoke-relook.md), and Echora, which never saw
/// it, would be right there.
const DERAIL_MS: i64 = 3_500;
/// Lines with words needed before `fit_derailed` trusts the usual offset.
const DERAIL_MIN_LINES: usize = 5;

type Result<T> = std::result::Result<T, String>;

/// The Prefs switch (settings.json), on by default where Echora is set up.
pub const SETTING: &str = "karaoke_echora";
static ON: AtomicBool = AtomicBool::new(true);

/// A sync saved by Echora (its own folder).
pub fn is_cache(path: &Path) -> bool {
    path.parent()
        .and_then(Path::file_name)
        .is_some_and(|n| n == CACHE_DIR)
}

/// Echora is set up on this PC: `PALETTE_ECHORA` names a launcher that
/// exists.
pub fn available() -> bool {
    launcher().is_some()
}

pub fn enabled() -> bool {
    ON.load(Ordering::Relaxed) && available()
}

/// The Prefs switch, read at startup and on each change. Off frees the
/// GPU at once rather than after `IDLE`.
pub fn set_on(on: bool) {
    ON.store(on, Ordering::Relaxed);
    if !on {
        // Off the caller's thread: a song being aligned holds the slot.
        let _ = std::thread::Builder::new()
            .name("echora-stop".into())
            .spawn(|| {
                let mut guard = slot().lock().unwrap_or_else(|e| e.into_inner());
                if guard.take().is_some() {
                    log::info!("karaoke: echora worker stopped (switched off)");
                }
            });
    }
}

/// Read once: the media loop asks `enabled()` on every tick.
fn launcher() -> Option<String> {
    static LAUNCHER: OnceLock<Option<String>> = OnceLock::new();
    LAUNCHER
        .get_or_init(|| {
            std::env::var("PALETTE_ECHORA")
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty() && Path::new(v).is_file())
        })
        .clone()
}

/// The model folder. The worker takes it per request, not at launch, so
/// the default lives here rather than in the launcher.
fn model_dir() -> String {
    std::env::var("PALETTE_ECHORA_MODEL")
        .unwrap_or_else(|_| r"C:\Projects\echora-bench\models\echora-kara-700m-muq".into())
}

struct Worker {
    /// `cmd /C <launcher>`, whose child is the Python worker.
    child: Child,
    stdin: Option<ChildStdin>,
    /// The worker's stdout, line by line, from a reader thread, so a reply
    /// can be waited for with a timeout.
    lines: Receiver<String>,
    used: Instant,
}

impl Drop for Worker {
    fn drop(&mut self) {
        // EOF ends the worker's request loop, and cmd exits with it.
        drop(self.stdin.take());
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        // Still running (a hung job). Killing cmd.exe alone would leave
        // python.exe holding the GPU's memory, so end the whole tree.
        #[cfg(windows)]
        {
            let mut taskkill = Command::new("taskkill");
            taskkill
                .args(["/T", "/F", "/PID", &self.child.id().to_string()])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            no_window(&mut taskkill);
            let _ = taskkill.status();
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        log::warn!("karaoke: echora worker didn't exit on its own; ended it");
    }
}

fn no_window(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = command;
}

fn slot() -> &'static Mutex<Option<Worker>> {
    static SLOT: OnceLock<Mutex<Option<Worker>>> = OnceLock::new();
    SLOT.get_or_init(|| {
        // One reaper for the process's life: frees the GPU once idle.
        std::thread::Builder::new()
            .name("echora-reaper".into())
            .spawn(|| loop {
                std::thread::sleep(Duration::from_secs(30));
                let mut guard = slot().lock().unwrap_or_else(|e| e.into_inner());
                if guard.as_ref().is_some_and(|w| w.used.elapsed() > IDLE) {
                    *guard = None;
                    log::info!("karaoke: echora worker stopped after idling");
                }
            })
            .ok();
        Mutex::new(None)
    })
}

/// Starts the launcher. Its stderr (Python tracebacks, CUDA errors, the
/// launcher's own output) goes to `work`/worker.log, kept until the next
/// start.
fn start(work: &Path) -> Result<Worker> {
    let launcher = launcher().ok_or("PALETTE_ECHORA is not set")?;
    let stderr = File::create(work.join("worker.log"))
        .map(Stdio::from)
        .unwrap_or_else(|_| Stdio::null());
    let mut command = Command::new("cmd");
    command
        .args(["/C", &launcher])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(stderr);
    no_window(&mut command);
    let mut child = command
        .spawn()
        .map_err(|e| format!("echora launcher: {e}"))?;
    let stdin = child.stdin.take().ok_or("echora stdin")?;
    let stdout = child.stdout.take().ok_or("echora stdout")?;
    let (tx, lines) = mpsc::channel();
    std::thread::Builder::new()
        .name("echora-stdout".into())
        .spawn(move || {
            let mut stdout = BufReader::new(stdout);
            let mut buf = Vec::new();
            loop {
                buf.clear();
                match stdout.read_until(b'\n', &mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        let line = String::from_utf8_lossy(&buf).trim().to_string();
                        if tx.send(line).is_err() {
                            break;
                        }
                    }
                }
            }
        })
        .map_err(|e| format!("echora reader: {e}"))?;
    log::info!("karaoke: echora worker started ({launcher})");
    Ok(Worker {
        child,
        stdin: Some(stdin),
        lines,
        used: Instant::now(),
    })
}

/// Sends one request and waits for its reply: the first stdout line that
/// is a JSON object with `ok`. Anything else on stdout is skipped, so a
/// stray print can't shift every later reply by one. Err means the worker
/// can't be trusted any more.
fn exchange(worker: &mut Worker, request: &str) -> Result<serde_json::Value> {
    let stdin = worker.stdin.as_mut().ok_or("echora worker closed")?;
    writeln!(stdin, "{request}")
        .and_then(|()| stdin.flush())
        .map_err(|_| "echora worker exited (see echora-work\\worker.log)")?;
    let deadline = Instant::now() + REPLY_TIMEOUT;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match worker.lines.recv_timeout(left) {
            Ok(line) => match serde_json::from_str::<serde_json::Value>(&line) {
                Ok(reply) if reply.get("ok").is_some() => return Ok(reply),
                _ => log::debug!(
                    "karaoke: echora stdout (not a reply): {}",
                    line.chars().take(200).collect::<String>()
                ),
            },
            Err(RecvTimeoutError::Timeout) => {
                return Err(format!(
                    "echora worker gave no reply in {} s",
                    REPLY_TIMEOUT.as_secs()
                ))
            }
            Err(RecvTimeoutError::Disconnected) => {
                return Err("echora worker exited (see echora-work\\worker.log)".into())
            }
        }
    }
}

/// One request through the worker: argv in, `{"ok": ...}` out.
fn run(argv: &[String], work: &Path) -> Result<()> {
    let mut guard = slot().lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_none() {
        *guard = Some(start(work)?);
    }
    let request = serde_json::json!({ "argv": argv }).to_string();
    let worker = guard.as_mut().expect("worker started");
    let reply = exchange(worker, &request);
    worker.used = Instant::now();
    let reply = match reply {
        Ok(reply) => reply,
        Err(e) => {
            *guard = None; // the next song starts a fresh worker
            return Err(e);
        }
    };
    if reply["ok"].as_bool() == Some(true) {
        return Ok(());
    }
    let traceback = reply["traceback"].as_str().unwrap_or("");
    let tail: String = {
        let chars: Vec<char> = traceback.chars().collect();
        chars[chars.len().saturating_sub(1500)..].iter().collect()
    };
    log::warn!("karaoke: echora traceback:\n{tail}");
    Err(format!(
        "echora: {}",
        reply["error"].as_str().unwrap_or("failed")
    ))
}

fn write_wav(path: &Path, pcm: &[i16]) -> std::io::Result<()> {
    let data = (pcm.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + data as usize);
    out.extend(b"RIFF");
    out.extend((36 + data).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16u32.to_le_bytes());
    out.extend(1u16.to_le_bytes()); // PCM
    out.extend(1u16.to_le_bytes()); // mono
    out.extend(HZ.to_le_bytes());
    out.extend((HZ * 2).to_le_bytes());
    out.extend(2u16.to_le_bytes());
    out.extend(16u16.to_le_bytes());
    out.extend(b"data");
    out.extend(data.to_le_bytes());
    out.extend(pcm.iter().flat_map(|s| s.to_le_bytes()));
    std::fs::write(path, out)
}

/// The song's language for Echora's spelling rules. With "auto" its
/// language guess called a Korean song English (Cherry 100%, 2026-12-09),
/// so the lyrics' script picks it, by count, so one stray kana doesn't
/// make a Korean song Japanese. Echora still spells each English line as
/// English.
fn lang(lines: &[TimedLine]) -> &'static str {
    let (mut kana, mut hangul, mut han) = (0usize, 0usize, 0usize);
    for c in lines.iter().flat_map(|l| l.text.chars()) {
        match u32::from(c) {
            0x3040..=0x30FF | 0x31F0..=0x31FF | 0xFF66..=0xFF9F => kana += 1,
            0xAC00..=0xD7A3 | 0x1100..=0x11FF | 0x3130..=0x318F => hangul += 1,
            0x4E00..=0x9FFF | 0x3400..=0x4DBF => han += 1,
            _ => {}
        }
    }
    if hangul > kana + han {
        "ko"
    } else if kana > 0 {
        "ja"
    } else if han > 0 {
        "zh"
    } else {
        "auto"
    }
}

/// One listen's words, and how many of its lines came out rough.
pub struct Aligned {
    pub words: Vec<Word>,
    /// Lines Palette had to fix up or couldn't time: a lyric line with no
    /// words, one placed far from its stamp (`fit_derailed`), or a whole
    /// bracketed line that overlapped its neighbours (`fit_bracketed`).
    /// A sync with any learns again on later whole listens, and the
    /// listen with fewer is kept (karaoke.rs `commit_echora`).
    pub rough: u32,
}

/// Align a whole listen. `work` is a scratch folder; the recording written
/// there is deleted once Echora has read it.
pub fn align(pcm: &[i16], lines: &[TimedLine], map: &TimeMap, work: &Path) -> Result<Aligned> {
    // Blank LRC lines (vocal-end stamps) carry no words. Leaving them out
    // keeps Echora's line numbers on the lines sent.
    let sent: Vec<TimedLine> = lines
        .iter()
        .filter(|l| !l.text.trim().is_empty())
        .cloned()
        .collect();
    std::fs::create_dir_all(work).map_err(|e| e.to_string())?;
    let audio = work.join("in.wav");
    write_wav(&audio, pcm).map_err(|e| e.to_string())?;
    let text: String = sent.iter().map(|l| format!("{}\n", l.text)).collect();
    std::fs::write(work.join("i.txt"), text).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_file(work.join("o.alignment.json"));
    let argv: Vec<String> = [
        "--path_io",
        &work.to_string_lossy(),
        "--input_audio",
        &audio.to_string_lossy(),
        "--input_text",
        "i.txt",
        "--model",
        "yohane",
        "--hf_model_path",
        &model_dir(),
        "--label_rules",
        "v3-sung",
        "--lang",
        lang(&sent),
        "--detect_language",
        "en,ko,ja,zh,es,de,fr",
        "--head_correct",
        "0",
        "--tail_correct",
        "0",
        "--timing_offset_ms",
        "0",
        // The model card's settings, which gave its published scores.
        "--min_token_ms",
        "100",
        "--min_letter_ms",
        "40",
        "--duration_pace_ratio",
        "0.9",
        "--vocal_activity_weight",
        "2.0",
        "--exact_frame_clock",
        "--blank_free_tokens",
        "--background_decoding",
        "--inline_backing",
        "--fusion",
        "on",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let ran = run(&argv, work);
    let _ = std::fs::remove_file(&audio);
    ran?;
    let raw = std::fs::read_to_string(work.join("o.alignment.json")).map_err(|e| e.to_string())?;
    let doc: serde_json::Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
    let out = doc["alignment"]["lines"]
        .as_array()
        .ok_or("echora: no lines")?;
    Ok(words(&sent, out, map))
}

/// One Echora token: its char span in the line's text and its times
/// (recording ms).
struct Tok {
    from: usize,
    to: usize,
    start: i64,
    end: i64,
    /// On Echora's second stream (`--inline_backing`): a bracketed backing
    /// word, timed on its own and free to overlap the lead.
    backing: bool,
}

fn tokens(line: &serde_json::Value) -> Vec<Tok> {
    let text = line["text"].as_str().unwrap_or("");
    let mut cur = 0;
    let mut out = Vec::new();
    for t in line["tokens"].as_array().into_iter().flatten() {
        let s = t["text"].as_str().unwrap_or("").trim();
        let (Some(start), Some(end)) = (t["start_ms"].as_i64(), t["end_ms"].as_i64()) else {
            continue;
        };
        if s.is_empty() {
            continue;
        }
        if let Some(i) = text[cur..].find(s) {
            let from = cur + i;
            out.push(Tok {
                from,
                to: from + s.len(),
                start,
                end,
                backing: t["stream"].as_u64() == Some(2),
            });
            cur = from + s.len();
        }
    }
    out
}

/// Palette's words (`tokenize`) for each LRC line, timed from Echora's
/// syllables: a word starts with the first syllable that covers its first
/// letter and ends with the last that overlaps it. Every token of the line
/// is kept, so the row still reads its whole text.
fn words(lines: &[TimedLine], out: &[serde_json::Value], map: &TimeMap) -> Aligned {
    // Recording ms → song ms through the capture's time map.
    let song =
        |ms: i64| (map.intercept_ms + (ms * HZ as i64 / 1000) as f64 * map.slope_ms).round() as i64;
    let mut per_line: Vec<Vec<Word>> = lines
        .iter()
        .enumerate()
        .map(|(i, line)| {
            out.iter()
                .find(|l| l["source_index"].as_u64() == Some(i as u64))
                .map(|placed| {
                    let mut words = line_words(line, placed, &song);
                    // A line Echora decoded on its backing-vocal head.
                    if placed["voice"].as_str() == Some("background") {
                        words.iter_mut().for_each(|w| w.backing = true);
                    }
                    words
                })
                .unwrap_or_default()
        })
        .collect();
    let moved = fit_derailed(lines, &mut per_line);
    if moved > 0 {
        log::info!("karaoke: echora moved {moved} line(s) far from their LRC stamps");
    }
    let empty = lines
        .iter()
        .zip(&per_line)
        .filter(|(l, w)| w.is_empty() && l.text.chars().any(char::is_alphanumeric))
        .count();
    let mut words: Vec<Word> = per_line.into_iter().flatten().collect();
    let squeezed = fit_bracketed(lines, &mut words);
    words.iter_mut().for_each(|w| w.echora = true);
    Aligned {
        words,
        rough: (empty + moved + squeezed) as u32,
    }
}

/// A whole line in brackets ("(Ba-da-ba-ba-ba)").
fn whole_bracketed(text: &str) -> bool {
    let t = text.trim();
    let open = t.starts_with('(') || t.starts_with('（');
    let close = t.ends_with(')') || t.ends_with('）');
    let inner = t
        .trim_start_matches(['(', '（'])
        .trim_end_matches([')', '）']);
    open && close && !inner.contains([')', '）', '(', '（'])
}

/// How far a whole bracketed line may start before its stamp or run past
/// the next line's before `fit_bracketed` moves it.
const BRACKET_SLACK_MS: i64 = 500;

/// Echora times a whole bracketed line on its backing-vocal head and lets
/// it overlap the lead lines around it, as backing vocals often are sung.
/// Palette shows one line at a time and moves on at each stamp, so such a
/// line kept filling a line or two after the song had moved on (Thien,
/// 2026-12-14: "the current singing line is two lines ahead of where the
/// parentheses line is"; SUN KISS's "(Ba-da-ba…)" lines all ran ~1 s late
/// and over the next lead line). On his 360 Echora syncs, 19% of timed
/// whole bracketed lines ended over 1 s past the next stamp (MMS: 1%).
///
/// A line that starts BRACKET_SLACK_MS before its stamp or ends that much
/// past the next line's keeps Echora's rhythm, moved to start on its stamp
/// and squeezed (never stretched) to end by the next stamp. Lines that fit
/// are left alone, so this also mends saved syncs as they're read.
/// Returns how many lines it moved.
pub fn fit_bracketed(lines: &[TimedLine], words: &mut [Word]) -> usize {
    let mut stamps: Vec<i64> = lines
        .iter()
        .filter(|l| !l.text.trim().is_empty())
        .map(|l| l.t)
        .collect();
    stamps.sort_unstable();
    stamps.dedup();
    let mut fitted = 0;
    for line in lines.iter().filter(|l| whole_bracketed(&l.text)) {
        let stamp = line.t;
        let Some(next) = stamps.iter().copied().find(|&t| t > stamp) else {
            continue;
        };
        let mine = || words.iter().filter(|w| w.line_t == Some(stamp));
        let (Some(s), Some(e)) = (
            mine().map(|w| w.t).min(),
            mine().map(|w| w.end.unwrap_or(w.t).max(w.t)).max(),
        ) else {
            continue;
        };
        if s >= stamp - BRACKET_SLACK_MS && e <= next + BRACKET_SLACK_MS {
            continue;
        }
        fit_into(
            words.iter_mut().filter(|w| w.line_t == Some(stamp)),
            stamp,
            Some(next - stamp),
        );
        fitted += 1;
    }
    fitted
}

fn line_words(
    line: &TimedLine,
    placed: &serde_json::Value,
    song: &impl Fn(i64) -> i64,
) -> Vec<Word> {
    let text = placed["text"].as_str().unwrap_or("");
    let toks = tokens(placed);
    let mut cur = 0;
    let mut slots: Vec<(String, Option<Word>)> = Vec::new();
    for token in tokenize(&line.text) {
        let core = token.trim();
        let timed = text[cur..].find(core).map(|p| cur + p).and_then(|at| {
            cur = at + core.len();
            timed_word(line.t, &token, at..at + core.len(), &toks, song)
        });
        slots.push((token, timed));
    }
    if slots.iter().all(|(_, w)| w.is_none()) {
        return Vec::new();
    }
    // Punctuation, or a word Echora left unplaced, still has to show:
    // a run of them shares the gap between its timed neighbours, or sits
    // on the one it has (punctuation follows the word before it, as in
    // acoustic.rs).
    let mut words: Vec<Word> = Vec::with_capacity(slots.len());
    let mut k = 0;
    while k < slots.len() {
        if let Some(w) = slots[k].1.take() {
            words.push(w);
            k += 1;
            continue;
        }
        let run_end = (k..slots.len())
            .find(|&j| slots[j].1.is_some())
            .unwrap_or(slots.len());
        let prev = words.last().map(|w| (w.end.unwrap_or(w.t), w.backing));
        let next = slots
            .get(run_end)
            .and_then(|(_, w)| w.as_ref())
            .map(|w| (w.t, w.backing));
        let spoken = slots[k..run_end]
            .iter()
            .any(|(t, _)| t.chars().any(char::is_alphanumeric));
        let n = (run_end - k) as i64;
        for (j, (token, _)) in slots[k..run_end].iter().enumerate() {
            let j = j as i64;
            let (t, end, backing) = match (prev, next) {
                (Some((a, pb)), Some((b, nb))) if spoken && b > a => {
                    (a + (b - a) * j / n, a + (b - a) * (j + 1) / n, pb && nb)
                }
                // An opening bracket or quote belongs to the word after it.
                (_, Some((b, backing))) if opens(token) => (b, b, backing),
                (Some((a, backing)), _) => (a, a, backing),
                (None, Some((b, backing))) => (b, b, backing),
                (None, None) => unreachable!("the line has a timed word"),
            };
            words.push(Word {
                t,
                text: token.clone(),
                end: Some(end),
                line_t: Some(line.t),
                backing,
                ..Word::default()
            });
        }
        k = run_end;
    }
    words
}

/// Punctuation only, starting with an opening bracket or quote.
fn opens(token: &str) -> bool {
    let core = token.trim();
    !core.chars().any(char::is_alphanumeric)
        && core
            .chars()
            .next()
            .is_some_and(|c| "([{（［「『“‘«".contains(c))
}

/// The word over `span` (a char span of Echora's line text), from the
/// Echora tokens that cover it, or None if none does.
fn timed_word(
    line_t: i64,
    token: &str,
    span: std::ops::Range<usize>,
    toks: &[Tok],
    song: &impl Fn(i64) -> i64,
) -> Option<Word> {
    let covering: Vec<&Tok> = toks
        .iter()
        .filter(|t| t.from < span.end && t.to > span.start)
        .collect();
    let first = covering.first()?;
    let last = covering.last().expect("non-empty");
    let core = token.trim();
    let width = span.len() as f64;
    let t = song(first.start);
    let mut points: Vec<WordPoint> = if core.is_ascii() && covering.len() > 1 {
        covering
            .iter()
            .enumerate()
            .flat_map(|(k, tok)| {
                let a = if k == 0 {
                    0.0
                } else {
                    (tok.from.max(span.start) - span.start) as f64 / width
                };
                let b = if k + 1 == covering.len() {
                    1.0
                } else {
                    (tok.to.min(span.end) - span.start) as f64 / width
                };
                [
                    WordPoint {
                        t: song(tok.start),
                        fraction: a,
                    },
                    WordPoint {
                        t: song(tok.end),
                        fraction: b,
                    },
                ]
            })
            .collect()
    } else {
        Vec::new()
    };
    // Overlapping syllables would run time backward, and the frontend
    // drops points that aren't monotone (lrc.ts validWordPoints).
    let mut latest = t;
    for p in &mut points {
        latest = latest.max(p.t);
        p.t = latest;
    }
    let end = points.last().map_or(song(last.end), |p| p.t).max(t);
    Some(Word {
        t,
        text: token.to_string(),
        end: Some(end),
        line_t: Some(line_t),
        points,
        backing: covering.iter().all(|tok| tok.backing),
        ..Word::default()
    })
}

/// Echora never sees the LRC's stamps, so they can check it. A line whose
/// first lead word lands DERAIL_MS further from its stamp than the song's
/// usual offset is most likely misplaced: a loud backing vocal pulled the
/// lead, or the LRC is missing a line or has an extra one (whole-song
/// alignment can't tell). Its words keep Echora's rhythm, moved to start
/// at its stamp plus the usual offset and squeezed to end by the next
/// stamp plus that same offset, where the next line's singing usually
/// starts. (Until 2026-12-14 such lines lost their words and lit whole on
/// the stamp; Thien: "we just straight up throw the word timing away?")
/// Returns how many lines it moved.
fn fit_derailed(lines: &[TimedLine], per_line: &mut [Vec<Word>]) -> usize {
    let offsets: Vec<(usize, i64)> = per_line
        .iter()
        .enumerate()
        .filter_map(|(i, words)| {
            let lead = words.iter().filter(|w| !w.backing).map(|w| w.t).min();
            let first = lead.or_else(|| words.iter().map(|w| w.t).min())?;
            Some((i, first - lines[i].t))
        })
        .collect();
    if offsets.len() < DERAIL_MIN_LINES {
        return 0;
    }
    let mut sorted: Vec<i64> = offsets.iter().map(|&(_, o)| o).collect();
    sorted.sort_unstable();
    let usual = sorted[sorted.len() / 2];
    let mut moved = 0;
    for (i, offset) in offsets {
        if (offset - usual).abs() <= DERAIL_MS {
            continue;
        }
        let stamp = lines[i].t;
        let next = lines.iter().map(|l| l.t).filter(|&t| t > stamp).min();
        // The last line has no next stamp: it keeps its length.
        let room = next.map(|n| n - stamp);
        fit_into(&mut per_line[i], stamp + usual, room);
        moved += 1;
    }
    moved
}

/// Moves `words` to start at `from`, keeping their rhythm, squeezed (never
/// stretched) to last at most `room` ms.
fn fit_into<'a>(words: impl IntoIterator<Item = &'a mut Word>, from: i64, room: Option<i64>) {
    let mut words: Vec<&mut Word> = words.into_iter().collect();
    let (Some(s), Some(e)) = (
        words.iter().map(|w| w.t).min(),
        words.iter().map(|w| w.end.unwrap_or(w.t).max(w.t)).max(),
    ) else {
        return;
    };
    let scale = match room {
        Some(room) if e > s => (room.max(0) as f64 / (e - s) as f64).min(1.0),
        _ => 1.0,
    };
    let fit = |x: i64| from + ((x - s) as f64 * scale).round() as i64;
    for w in words.iter_mut() {
        w.t = fit(w.t);
        w.end = w.end.map(fit);
        for p in &mut w.points {
            p.t = fit(p.t);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn syllables_become_words_on_the_song_clock() {
        let lines = vec![TimedLine {
            t: 1000,
            text: "Hello darkness".into(),
        }];
        let out: Vec<serde_json::Value> = vec![serde_json::json!({
            "source_index": 0, "text": "Hello darkness",
            "tokens": [
                {"text": "Hel", "start_ms": 100, "end_ms": 200},
                {"text": "lo", "start_ms": 200, "end_ms": 400},
                {"text": "dark", "start_ms": 500, "end_ms": 700},
                {"text": "ness", "start_ms": 700, "end_ms": 900}
            ]
        })];
        // Recording starts 1000 ms into the song.
        let map = TimeMap::from_origin(1000, HZ);
        let w = words(&lines, &out, &map).words;
        assert_eq!(w.len(), 2);
        assert_eq!((w[0].t, w[0].end), (1100, Some(1400)));
        assert_eq!((w[1].t, w[1].end), (1500, Some(1900)));
        assert_eq!(w[0].line_t, Some(1000));
        assert_eq!(w[0].points.first().map(|p| p.fraction), Some(0.0));
        assert_eq!(w[0].points.last().map(|p| p.fraction), Some(1.0));
    }

    #[test]
    fn hangul_syllables_are_words() {
        let lines = vec![TimedLine {
            t: 0,
            text: "꿈 속에".into(),
        }];
        let out = vec![serde_json::json!({
            "source_index": 0, "text": "꿈 속에",
            "tokens": [
                {"text": "꿈", "start_ms": 10, "end_ms": 20},
                {"text": "속", "start_ms": 30, "end_ms": 40},
                {"text": "에", "start_ms": 40, "end_ms": 50}
            ]
        })];
        let w = words(&lines, &out, &TimeMap::from_origin(0, HZ)).words;
        assert_eq!(w.iter().map(|w| w.t).collect::<Vec<_>>(), vec![10, 30, 40]);
    }

    #[test]
    fn hangul_or_kana_picks_the_song_language() {
        let line = |text: &str| TimedLine {
            t: 0,
            text: text.into(),
        };
        assert_eq!(
            lang(&[line("Boom, cherry talk"), line("알고 싶어 다")]),
            "ko"
        );
        assert_eq!(lang(&[line("あぶく"), line("hello")]), "ja");
        assert_eq!(lang(&[line("君の名前"), line("呼んだ")]), "ja");
        assert_eq!(lang(&[line("我爱你")]), "zh");
        assert_eq!(lang(&[line("Hello darkness")]), "auto");
        // One stray kana doesn't make a Korean song Japanese.
        assert_eq!(lang(&[line("사랑해 너를 정말"), line("ね")]), "ko");
    }

    fn json_line(text: &str, tokens: serde_json::Value) -> serde_json::Value {
        serde_json::json!({ "source_index": 0, "text": text, "tokens": tokens })
    }

    #[test]
    fn punctuation_and_unplaced_words_keep_the_whole_line() {
        let lines = vec![TimedLine {
            t: 0,
            text: "사랑해 (오)!".into(),
        }];
        let out = vec![json_line(
            "사랑해 (오)!",
            serde_json::json!([
                {"text": "사", "start_ms": 100, "end_ms": 200},
                {"text": "랑", "start_ms": 200, "end_ms": 300},
                {"text": "해", "start_ms": 300, "end_ms": 400},
                {"text": "오", "start_ms": 500, "end_ms": 600, "stream": 2}
            ]),
        )];
        let w = words(&lines, &out, &TimeMap::from_origin(0, HZ)).words;
        let text: String = w.iter().map(|w| w.text.as_str()).collect();
        assert_eq!(text, "사랑해 (오)!");
        // The opening bracket lights with the word it opens.
        let paren = w.iter().find(|w| w.text == "(").unwrap();
        assert_eq!((paren.t, paren.end, paren.backing), (500, Some(500), true));
        let oh = w.iter().find(|w| w.text == "오").unwrap();
        assert!(oh.backing);
        let close = w.last().unwrap();
        assert_eq!((close.t, close.backing), (600, true));
        assert!(w.iter().all(|w| w.line_t == Some(0)));

        // A word Echora left unplaced shares the gap between its neighbours.
        let lines = vec![TimedLine {
            t: 0,
            text: "one two three".into(),
        }];
        let out = vec![json_line(
            "one two three",
            serde_json::json!([
                {"text": "one", "start_ms": 100, "end_ms": 200},
                {"text": "three", "start_ms": 600, "end_ms": 800}
            ]),
        )];
        let w = words(&lines, &out, &TimeMap::from_origin(0, HZ)).words;
        assert_eq!(w.len(), 3);
        assert_eq!((w[1].t, w[1].end), (200, Some(600)));
        assert!(!w[1].backing);

        // Between two backing words it's a backing word too.
        let out = vec![json_line(
            "one two three",
            serde_json::json!([
                {"text": "one", "start_ms": 100, "end_ms": 200, "stream": 2},
                {"text": "three", "start_ms": 600, "end_ms": 800, "stream": 2}
            ]),
        )];
        let w = words(&lines, &out, &TimeMap::from_origin(0, HZ)).words;
        assert!(w[1].backing);
    }

    #[test]
    fn overlapping_syllables_keep_points_monotone() {
        let lines = vec![TimedLine {
            t: 0,
            text: "darkness".into(),
        }];
        let out = vec![json_line(
            "darkness",
            serde_json::json!([
                {"text": "dark", "start_ms": 100, "end_ms": 400},
                {"text": "ness", "start_ms": 300, "end_ms": 350}
            ]),
        )];
        let w = words(&lines, &out, &TimeMap::from_origin(0, HZ)).words;
        let p = &w[0].points;
        assert!(p.windows(2).all(|q| q[1].t >= q[0].t));
        assert_eq!(p.first().map(|q| q.t), Some(w[0].t));
        assert_eq!(p.last().map(|q| q.t), w[0].end);
    }

    #[test]
    fn a_line_far_from_its_stamp_moves_into_its_row() {
        let lines: Vec<TimedLine> = (0..6)
            .map(|i| TimedLine {
                t: i * 5000,
                text: format!("line {i}"),
            })
            .collect();
        // Every line starts 200 ms after its stamp except line 3, 4 s late.
        let out: Vec<serde_json::Value> = (0..6)
            .map(|i| {
                let start = i * 5000 + if i == 3 { 4000 } else { 200 };
                serde_json::json!({
                    "source_index": i, "text": format!("line {i}"),
                    "tokens": [
                        {"text": "line", "start_ms": start, "end_ms": start + 300},
                        {"text": i.to_string(), "start_ms": start + 300, "end_ms": start + 600}
                    ]
                })
            })
            .collect();
        let aligned = words(&lines, &out, &TimeMap::from_origin(0, HZ));
        assert_eq!(aligned.rough, 1);
        let w = aligned.words;
        assert_eq!(w.len(), 12);
        // Kept, with its rhythm, on its stamp plus the song's usual 200 ms.
        let moved: Vec<(i64, Option<i64>)> = w
            .iter()
            .filter(|w| w.line_t == Some(15000))
            .map(|w| (w.t, w.end))
            .collect();
        assert_eq!(moved, vec![(15200, Some(15500)), (15500, Some(15800))]);
    }

    #[test]
    fn a_whole_bracketed_line_fits_its_own_row() {
        let line = |t: i64, text: &str| TimedLine {
            t,
            text: text.into(),
        };
        let lines = vec![
            line(1000, "Sun kiss"),
            line(3000, "(Ba-da-ba ba)"),
            line(5000, "Next lead line"),
            line(7000, "(Ooh)"),
            line(9000, "End"),
        ];
        let word = |line_t: i64, t: i64, end: i64, text: &str| Word {
            t,
            end: Some(end),
            text: text.into(),
            line_t: Some(line_t),
            ..Word::default()
        };
        let mut words = vec![
            word(1000, 1000, 2000, "Sun "),
            // Starts 1 s late and runs 3 s past the next stamp.
            word(3000, 4000, 6000, "(Ba-da-ba "),
            word(3000, 6000, 8000, "ba)"),
            word(5000, 5000, 6000, "Next "),
            // Fits its row: left alone.
            word(7000, 7200, 8500, "(Ooh)"),
        ];
        assert_eq!(fit_bracketed(&lines, &mut words), 1);
        assert_eq!((words[1].t, words[1].end), (3000, Some(4000)));
        assert_eq!((words[2].t, words[2].end), (4000, Some(5000)));
        assert_eq!((words[3].t, words[4].t), (5000, 7200));
        assert!(whole_bracketed("（Ooh）"));
        assert!(!whole_bracketed("(oh) yeah (oh)"));
        assert!(!whole_bracketed("Sun kiss (oh)"));
    }

    #[test]
    fn wav_header_is_44_bytes() {
        let dir = std::env::temp_dir().join("palette-echora-wav-test");
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("a.wav");
        write_wav(&p, &[0, 1, -1]).unwrap();
        assert_eq!(std::fs::metadata(&p).unwrap().len(), 44 + 6);
    }
}
