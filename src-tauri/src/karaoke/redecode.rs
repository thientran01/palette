//! Saved syncs re-decoded from their takes (crate::takes) when the decoder
//! changes, instead of each song waiting for its next full listen.
//!
//! Every listen a saved sync is built from keeps its take beside it, in
//! karaoke-takes/<key>.ptk. After an update that bumps
//! `acoustic::RECIPE` but not `acoustic::EMISSIONS`, a background sweep
//! decodes each saved song's takes again with the new decoder, folds them
//! together the way the listens were (`combine_listens`), and saves the
//! result in place, keeping the song's listens and detail. It runs one
//! song at a time on the sync job slot, so a listen that finishes meanwhile
//! queues behind one short decode instead of racing it.
//!
//! A song can't be re-decoded, and relearns on its next full listen as
//! before, when one of its listens kept no take (saved before takes, or on
//! the vocal trial), when the new decoder looks at a window no take holds,
//! or when the model's input changed (`EMISSIONS`).
//!
//! docs/specs/2026-11-10-karaoke-saved-emissions.md
use super::*;
use crate::takes::{lyrics_id, Take, TakeFile};
use std::time::Duration;

const TAKES_DIR: &str = "karaoke-takes";
/// The sweep waits this long after launch, out of startup's way.
const START_DELAY: Duration = Duration::from_secs(90);
/// While a listen's sync holds the job slot, the sweep looks again this
/// often.
const BUSY_RETRY: Duration = Duration::from_secs(20);

fn take_path(root: &Path, key: &str) -> PathBuf {
    root.join(TAKES_DIR).join(format!("{key}.ptk"))
}

/// After a listen saved its sync: keep its take with the takes of the
/// listens the sync was merged from. `saved_listens` is the sync it merged
/// into (None when it started afresh) and `listens` what was saved. Only
/// the main store keeps takes. A listen without one (the vocal trial, the
/// legacy aligner, or a capture of the whole device's mix, whose emissions
/// could spell out voice chat) leaves its song to relearn by listening.
pub(super) fn keep(
    root: &Path,
    rec: &Rec,
    synced: &str,
    take: Option<Take>,
    saved_listens: Option<u32>,
    listens: u32,
    main_store: bool,
) {
    let path = take_path(root, &rec.key);
    let Some(take) = take.filter(|_| main_store && !rec.device_mix) else {
        let _ = std::fs::remove_file(&path);
        return;
    };
    let lyrics = lyrics_id(synced);
    let mut takes = match saved_listens {
        None => Vec::new(),
        Some(before) => match TakeFile::read(&path) {
            Some(file)
                if file.emissions == acoustic::EMISSIONS
                    && file.lyrics == lyrics
                    && file.listens == before =>
            {
                file.takes
            }
            // An earlier listen kept no take: what's left couldn't rebuild
            // the sync, so keep none until a listen starts it afresh.
            _ => {
                let _ = std::fs::remove_file(&path);
                return;
            }
        },
    };
    takes.push(take);
    let file = TakeFile {
        emissions: acoustic::EMISSIONS.to_string(),
        lyrics,
        listens,
        artist: rec.artist.clone(),
        title: rec.title.clone(),
        album: rec.album.clone(),
        duration_ms: rec.duration_ms,
        takes,
    };
    match file.write(&path) {
        Ok(()) => evict_takes(&root.join(TAKES_DIR)),
        Err(e) => log::warn!("karaoke: take not kept for {} ({e})", rec.title),
    }
}

/// A pruned sync's take goes with it.
pub(super) fn forget(sync: &Path) {
    let (Some(dir), Some(key)) = (sync.parent(), sync.file_stem().and_then(|k| k.to_str())) else {
        return;
    };
    if dir.file_name().is_some_and(|d| d == KARAOKE_DIR) {
        if let Some(root) = dir.parent() {
            let _ = std::fs::remove_file(take_path(root, key));
        }
    }
}

/// Takes are 0.5 to 1 MB each and only spare a relearn when the decoder
/// changes, so far fewer are kept than syncs: the newest listens' takes.
const TAKES_MAX_FILES: usize = 500;

fn evict_takes(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = entries
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "ptk"))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    if files.len() <= TAKES_MAX_FILES {
        return;
    }
    files.sort_by_key(|(t, _)| *t);
    let excess = files.len() - TAKES_MAX_FILES;
    for (_, path) in files.into_iter().take(excess) {
        let _ = std::fs::remove_file(path);
    }
}

/// Start the sweep in the background, once per launch.
pub(crate) fn start(app: &AppHandle) {
    let app = app.clone();
    let spawned = std::thread::Builder::new()
        .name("karaoke-redecode".into())
        .spawn(move || {
            std::thread::sleep(START_DELAY);
            sweep(&app);
        });
    if let Err(e) = spawned {
        log::warn!("karaoke: re-decode sweep not started ({e})");
    }
}

fn sweep(app: &AppHandle) {
    let Some(model_dir) = acoustic::assets() else {
        return;
    };
    let Ok(root) = app.path().app_data_dir() else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(root.join(TAKES_DIR)) else {
        return;
    };
    let mut keys: Vec<String> = entries
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            (path.extension()? == "ptk").then(|| path.file_stem()?.to_str().map(str::to_string))?
        })
        .collect();
    keys.sort();
    let dir = root.join(KARAOKE_DIR);
    let mut decoder = None;
    let (mut redone, mut failed) = (0, 0);
    for key in keys {
        if due(&root, &dir, &key).is_none() {
            continue;
        }
        let guard = loop {
            if let Some(guard) = claim() {
                break guard;
            }
            std::thread::sleep(BUSY_RETRY);
        };
        // Again on the slot: a listen may have relearned the song meanwhile.
        if let Some(job) = due(&root, &dir, &key) {
            let decoder =
                decoder.get_or_insert_with(|| acoustic::AcousticAligner::decoder_only(model_dir));
            match redecode(app, &root, &dir, decoder, job) {
                Ok(()) => redone += 1,
                Err(e) => {
                    failed += 1;
                    let _ = std::fs::remove_file(take_path(&root, &key));
                    log::info!("karaoke: {key} relearns by listening ({e})");
                }
            }
        }
        run_queue(app, guard);
    }
    if redone + failed > 0 {
        log::info!(
            "karaoke: re-decoded {redone} saved syncs under {}; {failed} wait for a listen",
            acoustic::RECIPE
        );
    }
}

/// The sync job slot (ALIGNING), when no listen holds it.
fn claim() -> Option<AlignGuard> {
    let _queue = lock_queue();
    (!ALIGNING.swap(true, Ordering::SeqCst)).then(AlignGuard::new)
}

struct Due {
    key: String,
    store: StoreFile,
    synced: String,
    file: TakeFile,
    generation: u64,
}

/// A saved sync an earlier recipe decoded, with a take for every listen it
/// was built from. A take that can never serve it again is removed.
fn due(root: &Path, dir: &Path, key: &str) -> Option<Due> {
    let path = take_path(root, key);
    let store = std::fs::read_to_string(dir.join(format!("{key}.json")))
        .ok()
        .and_then(|raw| serde_json::from_str::<StoreFile>(&raw).ok());
    let Some(store) = store else {
        // Its sync was evicted or dropped.
        let _ = std::fs::remove_file(&path);
        return None;
    };
    let synced = store.synced.clone()?;
    if store.v != STORE_V
        || !superseded(&store.recipe, recipe())
        || store.words.is_empty()
        || collapsed(&store.words)
    {
        return None;
    }
    let (deleted, refresh) = crate::sync_library::flags(root, key);
    if deleted || refresh {
        return None;
    }
    let generation = crate::sync_library::generation(root, key).ok()?;
    let file = TakeFile::read(&path)
        .filter(|f| {
            f.emissions == acoustic::EMISSIONS
                && f.lyrics == lyrics_id(&synced)
                && f.listens == store.listens
                && !f.takes.is_empty()
        })
        .or_else(|| {
            let _ = std::fs::remove_file(&path);
            None
        })?;
    Some(Due {
        key: key.to_string(),
        store,
        synced,
        file,
        generation,
    })
}

fn redecode(
    app: &AppHandle,
    root: &Path,
    dir: &Path,
    decoder: &mut acoustic::AcousticAligner,
    job: Due,
) -> std::result::Result<(), String> {
    let started = Instant::now();
    let lines = align::parse_lrc(&job.synced);
    let words = decode_listens(decoder, &job.file.takes, &lines)?;
    let words = words.ok_or("no takes")?;
    if line_coverage(&lines, &words) < MIN_LINE_COVERAGE || collapsed(&words) {
        return Err("the new decode found too little".into());
    }
    let moved = moved_words(&job.store.words, &words);
    {
        let _library = crate::sync_library::lock();
        if !crate::sync_library::current_locked(root, &job.key, job.generation) {
            return Err("changed in the library meanwhile".into());
        }
        write_store(
            dir,
            &job.key,
            &job.synced,
            &words,
            job.store.listens,
            &job.store.unheard,
            job.store.detail_v,
        )
        .map_err(|e| e.to_string())?;
    }
    log::info!(
        "karaoke: re-decoded {} from {} saved listens in {:.2}s ({moved} of {} words moved)",
        job.file.title,
        job.file.takes.len(),
        started.elapsed().as_secs_f64(),
        words.len(),
    );
    let _ = app.emit(
        "karaoke-ready",
        KaraokeReady {
            artist: job.file.artist,
            title: job.file.title,
            album: job.file.album,
            duration_ms: job.file.duration_ms,
            words: super::fixes::apply(root, &job.key, Some(&job.synced), words),
        },
    );
    Ok(())
}

/// Each take decoded again, oldest first, folded the way its listens were
/// saved.
fn decode_listens(
    decoder: &mut acoustic::AcousticAligner,
    takes: &[Take],
    lines: &[align::TimedLine],
) -> std::result::Result<Option<Vec<Word>>, String> {
    let mut words: Option<Vec<Word>> = None;
    for take in takes {
        let fresh = decoder.redecode(take.clone(), lines)?;
        words = Some(match words {
            None => fresh,
            Some(saved) => combine_listens(&saved, &fresh).words,
        });
    }
    Ok(words)
}

/// Words whose onset or end moved.
fn moved_words(old: &[Word], new: &[Word]) -> usize {
    if old.len() != new.len() {
        return new.len();
    }
    old.iter()
        .zip(new)
        .filter(|(a, b)| a.t != b.t || a.end != b.end)
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(line_t: i64, text: &str, t: i64, end: i64) -> Word {
        Word {
            text: text.into(),
            t,
            end: Some(end),
            line_t: Some(line_t),
            ..Word::default()
        }
    }

    #[test]
    fn moved_words_counts_onsets_and_ends() {
        let old = vec![word(0, "a", 0, 100), word(0, "b", 100, 200)];
        let mut new = old.clone();
        assert_eq!(moved_words(&old, &new), 0);
        new[1].end = Some(210);
        assert_eq!(moved_words(&old, &new), 1);
        assert_eq!(moved_words(&old, &new[..1]), 1);
    }
}
