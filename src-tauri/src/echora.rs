//! Opt-in development-only Echora Kara trial: word timing from the Echora
//! Kara 700M aligner (its own Python pipeline, on the GPU) instead of
//! MMS_FA, to compare by ear. Never enabled in release builds.
//!
//! `PALETTE_ECHORA` names a launcher (a .cmd on Thien's PC, in
//! C:\Projects\echora-bench) that starts Echora's JSON-lines worker
//! (`python -m echora_kara.inference.worker`) with its venv and
//! environment. The worker keeps the model loaded between songs; it is
//! stopped after `IDLE` so it doesn't hold the GPU's memory while a game
//! runs.
//!
//! Echora aligns the whole recording without the LRC's line stamps
//! (2026-12-09 bench: JamendoLyrics 97.7% of words within 300 ms against
//! MMS's 95.4%; Korean CSD roughly level). Its syncs live in their own
//! folder (`CACHE_DIR`), so switching the trial off shows MMS's again.
use crate::align::{tokenize, TimeMap, TimedLine, Word, WordPoint};
use std::{
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

pub const CACHE_DIR: &str = "karaoke-echora-v1";
pub const RECIPE: &str = "echora-700m/1";
const IDLE: Duration = Duration::from_secs(5 * 60);
const HZ: u32 = 16_000;

type Result<T> = std::result::Result<T, String>;

/// A sync saved by this trial (its own folder).
pub fn is_cache(path: &Path) -> bool {
    path.parent()
        .and_then(Path::file_name)
        .is_some_and(|n| n == CACHE_DIR)
}

pub fn enabled() -> bool {
    cfg!(debug_assertions) && launcher().is_some()
}

fn launcher() -> Option<String> {
    std::env::var("PALETTE_ECHORA")
        .ok()
        .filter(|v| !v.trim().is_empty())
}

/// The model folder, if not the launcher's default.
fn model_dir() -> String {
    std::env::var("PALETTE_ECHORA_MODEL")
        .unwrap_or_else(|_| r"C:\Projects\echora-bench\models\echora-kara-700m-muq".into())
}

struct Worker {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    used: Instant,
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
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

fn start() -> Result<Worker> {
    let launcher = launcher().ok_or("PALETTE_ECHORA is not set")?;
    let mut command = Command::new("cmd");
    command
        .args(["/C", &launcher])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command
        .spawn()
        .map_err(|e| format!("echora launcher: {e}"))?;
    let stdin = child.stdin.take().ok_or("echora stdin")?;
    let stdout = BufReader::new(child.stdout.take().ok_or("echora stdout")?);
    log::info!("karaoke: echora worker started ({launcher})");
    Ok(Worker {
        child,
        stdin,
        stdout,
        used: Instant::now(),
    })
}

/// One request through the worker: argv in, `{"ok": ...}` out.
fn run(argv: &[String]) -> Result<()> {
    let mut guard = slot().lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_none() {
        *guard = Some(start()?);
    }
    let worker = guard.as_mut().expect("worker started");
    let request = serde_json::json!({ "argv": argv }).to_string();
    let sent = writeln!(worker.stdin, "{request}").and_then(|()| worker.stdin.flush());
    let mut line = String::new();
    let read = sent.and_then(|()| worker.stdout.read_line(&mut line));
    worker.used = Instant::now();
    if read.is_err() || line.is_empty() {
        *guard = None; // dead worker: the next song starts a fresh one
        return Err("echora worker exited".into());
    }
    let reply: serde_json::Value =
        serde_json::from_str(line.trim()).map_err(|e| format!("echora reply: {e}"))?;
    if reply["ok"].as_bool() == Some(true) {
        Ok(())
    } else {
        Err(format!(
            "echora: {}",
            reply["error"].as_str().unwrap_or("failed")
        ))
    }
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
/// so Hangul or kana anywhere picks Korean or Japanese; Echora still
/// spells each English line as English.
fn lang(lines: &[TimedLine]) -> &'static str {
    let has = |range: std::ops::RangeInclusive<u32>| {
        lines
            .iter()
            .any(|l| l.text.chars().any(|c| range.contains(&u32::from(c))))
    };
    if has(0x3040..=0x30FF) {
        "ja"
    } else if has(0xAC00..=0xD7A3) {
        "ko"
    } else {
        "auto"
    }
}

/// Align a whole listen. `work` is a scratch folder (overwritten).
pub fn align(pcm: &[i16], lines: &[TimedLine], map: &TimeMap, work: &Path) -> Result<Vec<Word>> {
    std::fs::create_dir_all(work).map_err(|e| e.to_string())?;
    let audio = work.join("in.wav");
    write_wav(&audio, pcm).map_err(|e| e.to_string())?;
    let text: String = lines.iter().map(|l| format!("{}\n", l.text)).collect();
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
        lang(lines),
        "--detect_language",
        "en,ko,ja,es,de,fr",
        "--head_correct",
        "0",
        "--tail_correct",
        "0",
        "--timing_offset_ms",
        "0",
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
    run(&argv)?;
    let raw = std::fs::read_to_string(work.join("o.alignment.json")).map_err(|e| e.to_string())?;
    let doc: serde_json::Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
    let out = doc["alignment"]["lines"]
        .as_array()
        .ok_or("echora: no lines")?;
    Ok(words(lines, out, map))
}

/// One Echora token: its char span in the line's text and its times
/// (recording ms).
struct Tok {
    from: usize,
    to: usize,
    start: i64,
    end: i64,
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
            });
            cur = from + s.len();
        }
    }
    out
}

/// Palette's words (`tokenize`) for each LRC line, timed from Echora's
/// syllables: a word starts with the first syllable that covers its first
/// letter and ends with the last that overlaps it.
fn words(lines: &[TimedLine], out: &[serde_json::Value], map: &TimeMap) -> Vec<Word> {
    // Recording ms → song ms through the capture's time map.
    let song =
        |ms: i64| (map.intercept_ms + (ms * HZ as i64 / 1000) as f64 * map.slope_ms).round() as i64;
    let mut words = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        let Some(placed) = out
            .iter()
            .find(|l| l["source_index"].as_u64() == Some(i as u64))
        else {
            continue;
        };
        let text = placed["text"].as_str().unwrap_or("");
        let toks = tokens(placed);
        let mut cur = 0;
        for token in tokenize(&line.text) {
            let core = token.trim();
            let Some(at) = text[cur..].find(core).map(|p| cur + p) else {
                continue;
            };
            cur = at + core.len();
            let span = at..at + core.len();
            let covering: Vec<&Tok> = toks
                .iter()
                .filter(|t| t.from < span.end && t.to > span.start)
                .collect();
            let Some(first) = covering.first() else {
                continue; // punctuation, or a word Echora left unplaced
            };
            let last = covering.last().expect("non-empty");
            let width = core.len() as f64;
            let points = if core.is_ascii() && covering.len() > 1 {
                covering
                    .iter()
                    .enumerate()
                    .flat_map(|(k, t)| {
                        let a = if k == 0 {
                            0.0
                        } else {
                            (t.from.max(span.start) - span.start) as f64 / width
                        };
                        let b = if k + 1 == covering.len() {
                            1.0
                        } else {
                            (t.to.min(span.end) - span.start) as f64 / width
                        };
                        [
                            WordPoint {
                                t: song(t.start),
                                fraction: a,
                            },
                            WordPoint {
                                t: song(t.end),
                                fraction: b,
                            },
                        ]
                    })
                    .collect()
            } else {
                Vec::new()
            };
            words.push(Word {
                t: song(first.start),
                text: token.clone(),
                end: Some(song(last.end)),
                line_t: Some(line.t),
                points,
                ..Word::default()
            });
        }
    }
    words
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
        let w = words(&lines, &out, &map);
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
        let w = words(&lines, &out, &TimeMap::from_origin(0, HZ));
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
        assert_eq!(lang(&[line("Hello darkness")]), "auto");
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
