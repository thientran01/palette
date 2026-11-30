//! Apple Music → Spotify song identity, so one song shares one saved sync.
//!
//! Lyrics and karaoke syncs are keyed by (artist, title, album, duration)
//! (`lyrics::key_for`). The same recording reaches Palette under different
//! names from the two players: Apple Music calls Andless's album "Andless -
//! Single" where Spotify says "<LOVE&POP> pt.2", and credits "A2O & A2O
//! LITE" where Spotify says "A2O LITE". Keyed apart, every word timing
//! Spotify listens had learned was invisible on Apple Music, which fell back
//! to the raw LRC stamps (2026-11-30: "the line by line timing is completely
//! wrong on apple music").
//!
//! So an Apple Music identity that has a Spotify twin (same title, the same
//! length to the second, an artist in common) resolves to the twin before it
//! is hashed: the lyrics cache, the saved sync, hand fixes and new listens
//! all land on the one key. Only identities seen from Apple Music alias, so a
//! Spotify track never moves off its own key. Twins come from finished
//! Spotify listens in the play history (history.rs feeds them in at launch
//! and as listens finish; never from live snapshots, whose first payload can
//! carry the previous song's length). An Apple Music song never played on
//! Spotify keeps its own key, exactly as before.
//!
//! A key must not change under a song: a recording saved under one key and
//! looked up under another reads as lost. So the first Spotify listen of a
//! song is its twin for good (a later album version doesn't re-point it),
//! and until the launch history scan has fed the index in, resolving an
//! Apple Music identity waits for it (bounded) instead of answering early.

use std::collections::{HashMap, HashSet};
use std::sync::{Condvar, LazyLock, Mutex, RwLock};
use std::time::Duration;

/// (artist, title, album, duration in whole seconds), as `lyrics::key_for`.
pub(crate) type Identity = (String, String, String, i64);

#[derive(Default)]
struct Twins {
    /// Spotify identities by (folded title, seconds), most recent last.
    spotify: HashMap<(String, i64), Vec<Identity>>,
    /// Identities seen from Apple Music: the only ones that may alias.
    apple_music: HashSet<Identity>,
}

static TWINS: LazyLock<RwLock<Twins>> = LazyLock::new(Default::default);

/// The launch history scan has fed every past Spotify listen in.
static READY: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());
/// Longer than the launch scan of a long history takes, short enough that a
/// failed scan only delays the first Apple Music lookup.
const READY_WAIT: Duration = Duration::from_secs(3);

/// history.rs: the launch scan finished (or never will).
pub(crate) fn mark_ready() {
    *READY
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = true;
    READY.1.notify_all();
}

fn wait_ready() {
    let g = READY
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _ = READY
        .1
        .wait_timeout_while(g, READY_WAIT, |ready| !*ready)
        .unwrap_or_else(std::sync::PoisonError::into_inner);
}

/// history.rs: the history was cleared, so its listens no longer teach twins.
pub(crate) fn forget_spotify() {
    TWINS
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .spotify
        .clear();
}

fn seconds(duration_ms: i64) -> i64 {
    (duration_ms + 500) / 1000
}

fn fold(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// The credited names in an artist field: "A2O & A2O LITE" → {a2o, a2o lite}.
fn names(artist: &str) -> HashSet<String> {
    let folded = fold(artist);
    let mut s = folded.as_str().to_owned();
    for sep in [" & ", ", ", " x ", " feat. ", " ft. ", " with "] {
        s = s.replace(sep, "\u{1}");
    }
    s.split('\u{1}')
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(str::to_owned)
        .collect()
}

fn same_artist(a: &str, b: &str) -> bool {
    let (fa, fb) = (fold(a), fold(b));
    if fa.is_empty() || fb.is_empty() {
        return false;
    }
    fa == fb || !names(a).is_disjoint(&names(b))
}

/// Remember one identity a player reported. Spotify identities (finished
/// listens only) become twins; Apple Music identities become eligible to
/// alias onto them.
pub(crate) fn learn(player: &str, artist: &str, title: &str, album: &str, duration_ms: i64) {
    if title.is_empty() || duration_ms <= 0 {
        return;
    }
    let id: Identity = (
        artist.to_owned(),
        title.to_owned(),
        album.to_owned(),
        seconds(duration_ms),
    );
    match player {
        "spotify" => {
            let slot = (fold(title), id.3);
            if TWINS
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .spotify
                .get(&slot)
                .is_some_and(|v| v.contains(&id))
            {
                return;
            }
            let mut t = TWINS
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let v = t.spotify.entry(slot).or_default();
            if !v.contains(&id) {
                v.push(id);
            }
        }
        "apple_music" => {
            if TWINS
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .apple_music
                .contains(&id)
            {
                return;
            }
            TWINS
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .apple_music
                .insert(id);
        }
        _ => {}
    }
}

/// The Spotify twin of an Apple Music identity, or None to keep it as is.
pub(crate) fn resolve(artist: &str, title: &str, album: &str, duration_s: i64) -> Option<Identity> {
    let id: Identity = (
        artist.to_owned(),
        title.to_owned(),
        album.to_owned(),
        duration_s,
    );
    let eligible = TWINS
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .apple_music
        .contains(&id);
    if !eligible {
        return None;
    }
    wait_ready();
    let t = TWINS
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let twins = t.spotify.get(&(fold(title), duration_s))?;
    // Both apps reported this exact identity: it is a Spotify key already,
    // and must not move onto another album's version.
    if twins.contains(&id) {
        return None;
    }
    twins
        .iter()
        .find(|twin| same_artist(&twin.0, artist))
        .cloned()
}

#[cfg(test)]
pub(crate) fn reset() {
    *TWINS
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Twins::default();
    mark_ready();
}

#[cfg(test)]
mod tests {
    use super::*;

    /// TWINS is process-global; tests that touch it run one at a time.
    static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn guard() -> std::sync::MutexGuard<'static, ()> {
        let g = SERIAL
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        reset();
        g
    }

    #[test]
    fn an_apple_music_single_resolves_to_its_spotify_album() {
        let _g = guard();
        learn("spotify", "tripleS", "Andless", "<LOVE&POP> pt.2", 166_000);
        learn(
            "apple_music",
            "tripleS",
            "Andless",
            "Andless - Single",
            166_000,
        );
        assert_eq!(
            resolve("tripleS", "Andless", "Andless - Single", 166),
            Some((
                "tripleS".into(),
                "Andless".into(),
                "<LOVE&POP> pt.2".into(),
                166
            ))
        );
    }

    #[test]
    fn a_shared_credit_is_the_same_artist() {
        let _g = guard();
        learn("spotify", "A2O LITE", "NEON", "NEON", 208_000);
        learn(
            "apple_music",
            "A2O & A2O LITE",
            "NEON",
            "NEON - Single",
            208_000,
        );
        let twin = resolve("A2O & A2O LITE", "NEON", "NEON - Single", 208).unwrap();
        assert_eq!(twin.0, "A2O LITE");
    }

    #[test]
    fn spotify_tracks_never_alias() {
        let _g = guard();
        learn("spotify", "tripleS", "Andless", "<LOVE&POP> pt.2", 166_000);
        learn(
            "spotify",
            "tripleS",
            "Andless",
            "Andless (Remastered)",
            166_000,
        );
        assert_eq!(
            resolve("tripleS", "Andless", "Andless (Remastered)", 166),
            None
        );
        // Both apps report the remaster identically: it keeps its own key.
        learn(
            "apple_music",
            "tripleS",
            "Andless",
            "Andless (Remastered)",
            166_000,
        );
        learn("spotify", "tripleS", "Andless", "<LOVE&POP> pt.2", 166_000);
        assert_eq!(
            resolve("tripleS", "Andless", "Andless (Remastered)", 166),
            None
        );
        // Never seen from Apple Music: not eligible either.
        assert_eq!(resolve("tripleS", "Andless", "Andless - Single", 166), None);
    }

    #[test]
    fn a_different_length_or_artist_is_a_different_song() {
        let _g = guard();
        learn("spotify", "tripleS", "Andless", "<LOVE&POP> pt.2", 166_000);
        learn(
            "apple_music",
            "tripleS",
            "Andless",
            "Andless (Sped Up)",
            132_000,
        );
        learn(
            "apple_music",
            "Someone Else",
            "Andless",
            "Andless - Single",
            166_000,
        );
        assert_eq!(
            resolve("tripleS", "Andless", "Andless (Sped Up)", 132),
            None
        );
        assert_eq!(
            resolve("Someone Else", "Andless", "Andless - Single", 166),
            None
        );
    }

    #[test]
    fn the_first_spotify_listen_stays_the_twin() {
        let _g = guard();
        learn(
            "spotify",
            "tripleS",
            "Door",
            "Aria <Structure Of Sadness>",
            188_027,
        );
        learn("apple_music", "tripleS", "Door", "Door - Single", 188_000);
        let first = resolve("tripleS", "Door", "Door - Single", 188).unwrap();
        assert_eq!(first.2, "Aria <Structure Of Sadness>");
        // A later album version, or the launch scan replaying an old listen,
        // must not re-point a key a sync may already be saved under.
        learn("spotify", "tripleS", "Door", "Door (Remixes)", 188_000);
        learn(
            "spotify",
            "tripleS",
            "Door",
            "Aria <Structure Of Sadness>",
            188_027,
        );
        assert_eq!(
            resolve("tripleS", "Door", "Door - Single", 188),
            Some(first)
        );
    }

    #[test]
    fn a_cleared_history_teaches_nothing() {
        let _g = guard();
        learn("spotify", "tripleS", "Andless", "<LOVE&POP> pt.2", 166_000);
        learn(
            "apple_music",
            "tripleS",
            "Andless",
            "Andless - Single",
            166_000,
        );
        forget_spotify();
        assert_eq!(resolve("tripleS", "Andless", "Andless - Single", 166), None);
    }

    #[test]
    fn a_slash_is_part_of_a_name() {
        assert!(!same_artist("AC/DC", "DC"));
        assert!(same_artist("A2O & A2O LITE", "a2o lite"));
    }
}
