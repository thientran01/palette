/*
 * The summon search (design "A1"): a Raycast-style floating search pane in
 * its OWN webview window (src-tauri/src/search.rs — created hidden at
 * setup, shown by Ctrl+Alt+S). One verb: get to a song in under a second.
 * Type → debounced Spotify search; Enter plays now (the context-preserving
 * jump; from silence it starts playback outright); Shift+Enter queues to
 * Pulse's up-next and stays open so several tracks queue in one summon.
 * Esc / blur / background click dismiss.
 *
 * The empty state answers "what do you want to hear?" in two sections: "From
 * your history" (up to four resurfacing picks over the local play log, rotated
 * on a day-block seed — stable within a sitting, fresh a few times a day,
 * never a per-summon shuffle) and "Your playlists" (up to three: the ones
 * pinned from Library, then the most recently played). Default content, not a
 * feature surface: verbs live on rows, not on the chrome.
 *
 * "Your playlists" replaced Last.fm's "Something different" in Dec 2026:
 * Last.fm put every read method behind a paid Pro subscription on
 * 2026-12-01, so the suggestions failed on every request and only showed at
 * all while an earlier answer was cached (Thien chose to turn them off).
 *
 * Realm notes (this is the codebase's first second window): this module
 * runs in its own JS realm — its own backend listeners, no reactive vote
 * (this pane renders no Waveform; lib.rs ORs only inserted keys, so a
 * missing Search entry is not a true vote), no posClock (the
 * search window never renders position). Announcement suppression for a play
 * lives in the MAIN realm, armed by the backend's "spotify-jump" emit —
 * never armed from here.
 *
 * FULLY MONOCHROME (Thien, 2026-07-17): accent lives where the song is
 * VISIBLE — widget and focus room render the playing track's identity, so
 * the song's extracted color has an anchor there; this pane renders no
 * now-playing content, and a song-colored queue flash arrived with no
 * referent (tried both the resting hue and a synced song accent — both
 * read wrong). The queued-row flash is a neutral fg/20 brightening (a
 * clear pop above the fg/10 selection wash) + the "Queued ·" note; the
 * realm runs no art→accent pipeline (the --accent var here only ever
 * holds the resting value, effectively unused).
 */
import { Fragment, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { commands, onHistoryCleared, onSearchSection, onSearchShown } from "./lib/backend";
import { RowThumb, useSpotifyStatus } from "./Queue";
import { playNowNote } from "./lib/playNowStatus";
import { browserStorage } from "./lib/browserStorage";
import { nextSection, pinKey, SECTIONS, togglePin } from "./lib/searchLibrary";
import { createArtCache, withinBudget } from "./lib/historyArt";
import {
  aggregate,
  createShownMemory,
  DAY_MS,
  pickResurfaced,
  type Agg,
} from "./lib/resurface";
import { SpotifyConnectButton } from "./SpotifyConnectButton";
import {
  BackIcon,
  EnterKeyIcon,
  HistoryIcon,
  LibraryIcon,
  PinIcon,
  PlayIcon,
  SearchIcon,
  ShiftKeyIcon,
  SongsIcon,
  TabKeyIcon,
  UpKeyIcon,
} from "./icons/searchIcons";
import {
  drillItems,
  historyItems,
  historyLog,
  ItemTile,
  libraryItems,
  ReconnectButton,
  trackRow,
  useHistoryList,
  useHistoryThumbs,
  isPlayingTarget,
  pinnable,
  playlistPickItems,
  useLibrary,
  useNowContext,
  useOpenedTracks,
  usePublicPlaylists,
  type Item,
  type OpenTarget,
  type SearchRow,
} from "./SearchSections";
import { IN_TAURI, type QueueTrack, type SearchSection } from "./types";

const RESULT_LIMIT = 8;
/** History rows rendered at once; scrolling (or arrowing) near the end
 * renders more, then pages the log. */
const HISTORY_RENDER_STEP = 60;
/** The browser mock's starting section (`?window=search&section=library`);
 * live, every summon names its section. */
const INITIAL_SECTION: SearchSection = (() => {
  const s = IN_TAURI ? null : new URLSearchParams(window.location.search).get("section");
  return s === "library" || s === "history" ? s : "songs";
})();
const SECTION_LABEL: Record<SearchSection, string> = {
  songs: "Songs",
  library: "Library",
  history: "History",
};
const SECTION_GLYPH: Record<SearchSection, () => React.ReactNode> = {
  songs: () => <SongsIcon />,
  library: () => <LibraryIcon />,
  history: () => <HistoryIcon />,
};
const DEBOUNCE_MS = 250;

/** Answers to recent Songs queries, so backspacing, retyping a word or
 * reopening on the same query shows its results at once instead of paying
 * the debounce plus a Spotify round trip again. Only "ok" answers are kept,
 * for a few minutes (search results don't move fast), and the whole cache
 * drops on a Spotify connection change. */
const SONG_CACHE_TTL_MS = 5 * 60_000;
const SONG_CACHE_MAX = 80;
const songCache = new Map<string, { at: number; tracks: QueueTrack[] }>();
function cachedSongs(q: string, now: number): QueueTrack[] | null {
  const hit = songCache.get(q);
  if (!hit) return null;
  if (now - hit.at > SONG_CACHE_TTL_MS) {
    songCache.delete(q);
    return null;
  }
  return hit.tracks;
}
function rememberSongs(q: string, tracks: QueueTrack[], now: number): void {
  songCache.delete(q);
  songCache.set(q, { at: now, tracks });
  while (songCache.size > SONG_CACHE_MAX) {
    const oldest = songCache.keys().next().value;
    if (oldest === undefined) break;
    songCache.delete(oldest);
  }
}

/** Resolve-on-demand cache for resurfaced rows (the Queue.tsx uriCache
 * pattern) — successes only: the search window lives for the whole app
 * session, and caching a transient miss would permanently dead-row a pick.
 * Actions are user-paced, so an occasional re-miss can't storm. */
const uriCache = new Map<string, string>();
async function resolveUri(row: SearchRow): Promise<string | null> {
  if (row.uri) return row.uri;
  const hit = uriCache.get(row.key);
  if (hit) return hit;
  const uri = await commands.spotifyResolveUri(row.title, row.artist);
  if (uri) uriCache.set(row.key, uri);
  return uri;
}

/** The freshness clock for the empty state: three blocks a day (morning /
 * afternoon / evening, local time). Rotation is per day-PART now, not per day
 * — the picks feel curated and hold within a sitting, but the list has arcs
 * across the day. Still zero per-summon randomness (a shuffle read as a bug;
 * a dated pick reads as curation). Drives the history rotation.
 * The day component derives from LOCAL midnight to match the local hour
 * buckets — a raw epoch-day rolls at UTC midnight (4-5pm PT), which injected
 * a phantom mid-block reshuffle (quick-review catch, 2026-07-16). */
function blockSeed(now: number): number {
  const d = new Date(now);
  const localDay = Math.floor((now - d.getTimezoneOffset() * 60_000) / DAY_MS);
  const h = d.getHours();
  return localDay * 3 + (h < 12 ? 0 : h < 18 ? 1 : 2);
}

/** What the section has shown this day-block, so refreshes move on. */
const resurfaceShown = createShownMemory(browserStorage());
/** Rows in "Your playlists". With four history rows that is the 7×52 the
 * born-at-size window seats (search.rs). */
const PLAYLIST_PICKS = 3;

/** The "From your history" section: up to four resurfacing picks over the
 * whole local play log, each with a short reason label (lib/resurface).
 * The summon set (refreshN 0) is the block's stable, dated set; a refresh
 * excludes everything shown this block, so it brings songs not seen yet.
 * Returns the picks (rows without covers yet) and one cover lookup per row
 * (`art`, already started). */
async function computeResurfaced(
  now: number,
  refreshN = 0,
): Promise<{ rows: SearchRow[]; art: Promise<string | null>[] }> {
  const listens = await historyLog.sync();
  const played = aggregate(listens, now);

  const block = blockSeed(now);
  const shown = refreshN === 0 ? new Set<string>() : resurfaceShown.get(block);
  const seed = refreshN === 0 ? block : block * 1009 + shown.size + refreshN;
  let picks = pickResurfaced(played, now, { seed, exclude: shown });
  // A refresh that had to reuse a shown song has run through the candidates:
  // start a new cycle, picked afresh so the rows keep their real labels
  // instead of falling back to "Played before".
  if (picks.some((p) => shown.has(p.agg.key))) {
    resurfaceShown.clear();
    picks = pickResurfaced(played, now, { seed: seed + 1 });
  }
  resurfaceShown.add(
    block,
    picks.map((p) => p.agg.key),
  );

  const rows: SearchRow[] = picks.map((p) => ({
    key: p.agg.key,
    title: p.agg.title,
    artist: p.agg.artist,
    artUrl: null,
    track: null,
    uri: p.agg.uri,
    reason: p.reason,
  }));
  return { rows, art: picks.map((p) => artForHistory(p.agg)) };
}

/** Spotify covers found for history picks, kept across restarts (successes
 * only; lib/historyArt says why). */
const historyArtCache = createArtCache(browserStorage());
/** How long the history rows wait for their covers before landing without
 * the slow ones. A remembered cover answers in a few ms; a Spotify search
 * usually inside this, and a 429 can hold one for seconds. */
const HISTORY_ART_BUDGET_MS = 350;

/** Disk thumb first (captured while the widget was visible). Hidden listens
 * and eviction leave a null — fall back to a Spotify cover so Search does
 * not show the note glyph for a track the user has already heard. */
async function artForHistory(agg: Agg): Promise<string | null> {
  const thumb = await commands.historyThumbUrl(agg.key).catch(() => null);
  if (thumb) return thumb;
  const hit = historyArtCache.get(agg.key);
  if (hit) return hit;
  try {
    const res = await commands.spotifySearch(
      `track:${agg.title} artist:${agg.artist}`,
      1,
    );
    if (res.status !== "ok") return null;
    const art = res.tracks[0]?.art_url ?? null;
    if (art) historyArtCache.set(agg.key, art);
    return art;
  } catch {
    return null;
  }
}

/** The queued-row confirmation: one extra wash over the row (on top of the
 * selection) that holds, then fades — opacity only (.row-flash). Mounted for
 * the flash's 900ms; keyed by flash count so a second queue replays it. */
function RowFlash() {
  return <span aria-hidden className="row-flash pointer-events-none absolute inset-0 rounded-md bg-fg/10" />;
}

/** A ghost of one result row — shown where real rows will land while a fetch
 * runs (first search results, Library loading), so the wait fills its space
 * with the shape of the answer instead of a void. Geometry mirrors the real
 * row exactly (h-52, 32px thumb, gap-3 px-3.5, reason bar flush right → in-place
 * swap, zero shift); widths stagger so three read as content, not a grid.
 * Opacity-breathing only (.skeleton-pulse): the classic shimmer is a translate
 * sweep, and that motion vocabulary belongs to the waveform. The breathe is
 * delayed per COLUMN (thumb → text → reason), identical across rows, so the
 * crest reads as a left-to-right sweep — a per-ROW stagger read as
 * top-to-bottom (Thien, 2026-07-16). Visual-only (presentation + aria-hidden)
 * — rows landing are the AT-visible event, as before. */
const SKELETON_WIDTHS: readonly [string, string, string][] = [
  ["42%", "28%", "21%"],
  ["33%", "22%", "17%"],
  ["46%", "25%", "23%"],
  ["37%", "31%", "19%"],
  ["44%", "20%", "22%"],
];
/** The left→right feel knob: per-column delay into the 1300ms breathe.
 * Paired with the crest shape in skeleton-breathe — the two together set how
 * gently the light passes (crest widened 8/22→12/34 + delay 220→280 after
 * "too fast, cadence good" — Thien, 2026-07-16). */
const SKELETON_COL_DELAY_MS = 280;
function SkeletonRow({ index, reason = false }: { index: number; reason?: boolean }) {
  const [titleW, artistW, reasonW] = SKELETON_WIDTHS[index % SKELETON_WIDTHS.length];
  const col = (n: number) => ({ animationDelay: `${n * SKELETON_COL_DELAY_MS}ms` });
  return (
    <div role="presentation" aria-hidden className="flex h-[52px] items-center gap-3 px-3.5">
      {/* Thumb one tone brighter than the text bars — real rows are bright
          art beside muted text, and a single tone read as a flat gray grid. */}
      <span
        className="skeleton-pulse h-[32px] w-[32px] shrink-0 rounded-md bg-surface-2"
        style={col(0)}
      />
      <span className="flex min-w-0 flex-1 flex-col gap-[7px]">
        <span
          className="skeleton-pulse h-[10px] rounded-full bg-fg/5"
          style={{ width: titleW, ...col(1) }}
        />
        <span
          className="skeleton-pulse h-[8px] rounded-full bg-fg/5"
          style={{ width: artistW, ...col(1) }}
        />
      </span>
      {/* Only a wait for labeled rows promises a reason label — search
          results never carry one, so their ghosts must not either. */}
      {reason && (
        <span
          className="skeleton-pulse h-[8px] shrink-0 rounded-full bg-fg/5"
          style={{ width: reasonW, ...col(2) }}
        />
      )}
    </div>
  );
}

/** One elevated keycap for the search-row hint. The old inline glyphs
 * ("↵ play · ⇧↵ queue") sat in the same 11px muted run as their labels and
 * read as compressed noise — you couldn't tell what to press (Thien,
 * 2026-07-16). First cut was a cream neutral-inversion fill; Thien's live
 * verdicts shaped the rest: "needs to look a bit more elevated" (Raycast's
 * footer chips as the direction) → a RAISED dark key — fill one step above
 * the bar, hairline top light + soft drop shadow for keycap depth; then
 * "the icons are too cramped" → the UNICODE arrows were the problem (font
 * glyphs go mushy at 11px), so the keys draw their own stroke SVGs in the
 * house icon language (1.5 stroke, round caps — the search glyph's
 * grammar) inside a slightly wider chip. Never accent. A one-off because
 * these are single GLYPH caps, not chord strings (Keycaps.tsx). */
function HintKey({ children }: { children: React.ReactNode }) {
  return (
    <kbd className="inline-flex h-[18px] min-w-[20px] items-center justify-center rounded-[5px] border border-border/[0.08] bg-fg/[0.09] px-[3px] not-italic text-fg/90 shadow-[0_1px_2px_rgb(0_0_0/0.35),inset_0_1px_0_rgb(var(--fg)/0.07)]">
      {children}
    </kbd>
  );
}

type HintKeyName = "enter" | "shift" | "esc" | "pin";
/** The hint run for Library and History: Raycast's footer grammar, as in
 * the Songs row — verb first, then its key(s), hairlines between groups. */
function SectionHints({ verbs }: { verbs: [string, HintKeyName][] }) {
  const keys = (k: HintKeyName) =>
    k === "enter" ? (
      <HintKey>
        <EnterKeyIcon />
      </HintKey>
    ) : k === "shift" ? (
      <span className="flex items-center gap-[3px]">
        <HintKey>
          <ShiftKeyIcon />
        </HintKey>
        <HintKey>
          <EnterKeyIcon />
        </HintKey>
      </span>
    ) : k === "pin" ? (
      <span className="flex items-center gap-[3px]">
        <HintKey>
          <span className="px-[2px] text-[10.5px] leading-none">Ctrl</span>
        </HintKey>
        <HintKey>
          <span className="text-[10.5px] leading-none">P</span>
        </HintKey>
      </span>
    ) : (
      <HintKey>
        <span className="px-[2px] text-[10.5px] leading-none">Esc</span>
      </HintKey>
    );
  const spoken: Record<HintKeyName, string> = {
    enter: "Enter",
    shift: "Shift+Enter",
    esc: "Escape",
    pin: "Control+P",
  };
  return (
    <>
      <span className="sr-only">
        {verbs.map(([verb, k]) => `${spoken[k]} ${verb === "back" ? "goes back" : `${verb}s`}.`).join(" ")}
      </span>
      <span aria-hidden className="flex shrink-0 items-center gap-2 text-[11px] text-muted/85">
        {verbs.map(([verb, k], i) => (
          <Fragment key={verb}>
            {i > 0 && <span className="h-3 w-px bg-border/10" />}
            <span className="flex items-center gap-1.5">
              {verb}
              {keys(k)}
            </span>
          </Fragment>
        ))}
      </span>
    </>
  );
}

export default function Search() {
  const [query, setQuery] = useState("");
  const [results, setResults] = useState<QueueTrack[] | null>(null);
  const [searching, setSearching] = useState(false);
  const [searchStatus, setSearchStatus] = useState<"ok" | "disconnected" | "offline">("ok");
  const [resurfaced, setResurfaced] = useState<SearchRow[]>([]);
  // The refresh number the current rows landed with (0 = summon/mount). >0
  // keys a remount + .row-swap-in ripple so a pull visibly re-presents the
  // set — next to the skeleton's visible wait, history's instant swap read
  // as "nothing happened". Summon fills stay plain by construction.
  const [swapTick, setSwapTick] = useState(0);
  const [selected, setSelected] = useState(0);
  const [note, setNote] = useState<string | null>(null);
  const [flashKeys, setFlashKeys] = useState<ReadonlySet<string>>(new Set());
  // Bumped per flash so queueing the same row again replays its flash.
  const [flashSeq, setFlashSeq] = useState(0);
  const spotify = useSpotifyStatus();
  // Playlist context uris pinned to "Your playlists" (library.rs), re-read
  // on every summon.
  const [pins, setPins] = useState<string[]>([]);
  const inputRef = useRef<HTMLInputElement>(null);
  const searchGen = useRef(0);
  // Bumped per empty-state refresh so a slow history read from a prior
  // summon can't land over a newer one.
  const resurfaceGen = useRef(0);
  // Pull-to-refresh (Up at the top slot): a monotonic offset that rotates the
  // history picks to a fresh set. Reset to 0 on each summon.
  const refreshCount = useRef(0);
  const noteTimer = useRef<number | null>(null);
  const flashTimers = useRef(new Map<string, number>());
  const busy = useRef(false);
  // Hover only steals the selection on a REAL pointer move (>3px): the
  // search window spawns near the cursor, and a hand resting on the mouse must
  // not snap keyboard navigation back to whatever row it happens to cover
  // (quick-review catch).
  const lastMouse = useRef<{ x: number; y: number } | null>(null);
  // Hidden at launch (search.rs create-once-hidden). Empty-state fetches wait
  // for the first search-shown. The browser mock never fires that event (the
  // page is already the shown window), so the mock starts already-shown.
  const shownRef = useRef(!IN_TAURI);
  // The same, as state: the Songs section's playlists load the library, and
  // a window nobody summoned yet must not hit Spotify at launch.
  const [everShown, setEverShown] = useState(!IN_TAURI);

  // ---- sections: Songs | Library | History ----
  const [section, setSection] = useState<SearchSection>(INITIAL_SECTION);
  const sectionRef = useRef(section);
  sectionRef.current = section;
  // One filter per section, so Tab never throws a Songs query away.
  const [libQuery, setLibQuery] = useState("");
  const [histQuery, setHistQuery] = useState("");
  const [drillQuery, setDrillQuery] = useState("");
  // The playlist (or Liked Songs) open inside Library; Esc goes back.
  const [opened, setOpened] = useState<OpenTarget | null>(null);
  // The Library selection to restore on the way back out.
  const libReturn = useRef(0);
  // Bumped when the input should refocus and select-all (summon, section switch).
  const [focusTick, setFocusTick] = useState(0);
  const listRef = useRef<HTMLDivElement>(null);
  const [histRender, setHistRender] = useState(HISTORY_RENDER_STEP);

  const hasQuery = query.trim().length > 0;
  // "Your playlists" in the Songs empty state reads the same cached library.
  const songsHome = section === "songs" && !hasQuery && everShown;
  const lib = useLibrary((section === "library" || songsHome) && spotify.connected);
  const openedTracks = useOpenedTracks(opened, lib);
  const pub = usePublicPlaylists(libQuery, section === "library" && !opened && spotify.connected);
  const history = useHistoryList(section === "history");
  // A typed filter searches every play: walk the rest of the log (a local
  // read, 200 a page) instead of matching only the pages scrolled so far.
  // Re-checked as pages land, so a scroll page in flight doesn't strand it.
  const histFiltering = section === "history" && histQuery.trim() !== "";
  const histLoaded = history.entries.length;
  useEffect(() => {
    if (histFiltering && histLoaded > 0) history.loadAll();
  }, [histFiltering, histLoaded, history.loadAll]);
  const nowCtx = useNowContext((section === "library" || songsHome) && spotify.connected, focusTick);
  const libItems: Item[] = useMemo(() => {
    if (section !== "library") return [];
    return opened
      ? drillItems(opened, openedTracks.tracks, drillQuery, nowCtx)
      : libraryItems(lib, libQuery, pub.playlists, nowCtx);
  }, [section, opened, openedTracks.tracks, drillQuery, lib, libQuery, pub.playlists, nowCtx]);
  // History gets its own memo: sharing one with Library made every arrow
  // press rebuild (and re-format the play time of) every history row,
  // because a Library input changes identity on each render.
  const histItems: Item[] = useMemo(
    () =>
      section === "history"
        ? historyItems(history.entries, histQuery, Date.now(), history.exhausted)
        : [],
    [section, history.entries, histQuery, history.exhausted],
  );
  const items = section === "history" ? histItems : libItems;
  const shownItems = section === "history" ? items.slice(0, histRender) : items;
  const thumbs = useHistoryThumbs(
    section === "history" ? shownItems.map((it) => it.thumbKey ?? "").filter(Boolean) : [],
  );
  const drilling = section === "library" && opened !== null;

  const goSection = useCallback((next: SearchSection) => {
    setSection(next);
    setSelected(0);
    setHistRender(HISTORY_RENDER_STEP);
    setFocusTick((t) => t + 1);
  }, []);
  // A summon hotkey while the window is up: its own section toggles it
  // away, another section switches (search.rs toggle).
  useEffect(
    () =>
      onSearchSection((next) => {
        if (next === sectionRef.current) commands.searchHide();
        else {
          setOpened(null);
          goSection(next);
        }
      }),
    [goSection],
  );
  useEffect(() => {
    if (focusTick === 0) return;
    inputRef.current?.focus();
    inputRef.current?.select();
  }, [focusTick]);
  // A new filter restarts the selection at the top (the first song when a
  // playlist is open; its Play button is the slot above).
  useEffect(() => {
    setSelected(opened ? 1 : 0);
    setHistRender(HISTORY_RENDER_STEP);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [libQuery, histQuery, drillQuery]);

  const showNote = (msg: string, holdMs = 2400) => {
    setNote(msg);
    if (noteTimer.current !== null) window.clearTimeout(noteTimer.current);
    noteTimer.current = window.setTimeout(() => setNote(null), holdMs);
  };

  const flash = (key: string) => {
    setFlashSeq((n) => n + 1);
    setFlashKeys((s) => new Set(s).add(key));
    const prev = flashTimers.current.get(key);
    if (prev !== undefined) window.clearTimeout(prev);
    flashTimers.current.set(
      key,
      window.setTimeout(() => {
        flashTimers.current.delete(key);
        setFlashKeys((s) => {
          const next = new Set(s);
          next.delete(key);
          return next;
        });
      }, 900),
    );
  };
  useEffect(
    () => () => {
      flashTimers.current.forEach((t) => window.clearTimeout(t));
      if (noteTimer.current !== null) window.clearTimeout(noteTimer.current);
    },
    [],
  );

  // Debounced, latest-wins search.
  useEffect(() => {
    const q = query.trim();
    if (!q) {
      setResults(null);
      setSearching(false);
      setSearchStatus("ok");
      return;
    }
    const hit = cachedSongs(q, Date.now());
    if (hit) {
      // Supersede any slower answer still in flight for an older query.
      searchGen.current += 1;
      setSearching(false);
      setSearchStatus("ok");
      setResults(hit);
      setSelected(0);
      return;
    }
    setSearching(true);
    const t = window.setTimeout(() => {
      const gen = ++searchGen.current;
      void commands.spotifySearch(q, RESULT_LIMIT).then((r) => {
        if (r.status === "ok") rememberSongs(q, r.tracks, Date.now());
        if (gen !== searchGen.current) return;
        setSearching(false);
        setSearchStatus(r.status);
        setResults(r.tracks);
        setSelected(0);
      });
    }, DEBOUNCE_MS);
    return () => window.clearTimeout(t);
  }, [query]);
  // A connect, disconnect or account switch changes what search can see.
  useEffect(() => {
    songCache.clear();
  }, [spotify.connected]);

  // The empty state's history rows (local; covers that answer inside the
  // budget land with them). "Your playlists" renders from the library cache
  // and the pins, so it needs no fetch here.
  const refreshEmptyState = useCallback(async (refreshN = 0) => {
    const now = Date.now();
    const gen = ++resurfaceGen.current;
    const { rows: bare, art } = await computeResurfaced(now, refreshN);
    if (gen !== resurfaceGen.current) return;
    // Covers that answer inside the budget land with their rows; a slow one
    // fills its thumb in place when it arrives.
    const arts = await withinBudget(art, HISTORY_ART_BUDGET_MS, null);
    if (gen !== resurfaceGen.current) return;
    const rows = bare.map((r, i) => ({ ...r, artUrl: arts[i] }));
    art.forEach((p, i) => {
      if (arts[i] !== null) return;
      void p
        .then((url) => {
          if (!url || gen !== resurfaceGen.current) return;
          setResurfaced((cur) => cur.map((r) => (r.key === rows[i].key && r.artUrl === null ? { ...r, artUrl: url } : r)));
        })
        .catch(() => {});
    });
    // One commit: the rows and the swap tick (= the refresh number, so
    // summon/mount resets it and renders plain).
    setResurfaced(rows);
    setSwapTick(refreshN);
  }, []);

  // The stored pins have been read: until then `pins` is a placeholder,
  // and saving a toggle of it would wipe every stored pin.
  const pinsLoaded = useRef(false);
  const loadPins = useCallback(() => {
    void commands
      .pinnedPlaylists()
      .then((stored) => {
        pinsLoaded.current = true;
        setPins(stored);
      })
      .catch(() => {});
  }, []);
  /** Pin or unpin a playlist. Optimistic, then the stored list wins. */
  const flipPin = (t: OpenTarget) => {
    const flip = (current: string[]) => {
      const was = current.some((u) => pinKey(u) === pinKey(t.uri));
      const next = togglePin(current, t.uri);
      setPins(next);
      showNote(was ? `Unpinned · ${t.name}` : `Pinned to Songs · ${t.name}`);
      void commands
        .setPinnedPlaylists(next)
        .then(setPins)
        .catch(() => {
          showNote("Couldn't save that pin");
          loadPins();
        });
    };
    if (pinsLoaded.current) {
      flip(pins);
      return;
    }
    void commands
      .pinnedPlaylists()
      .then((stored) => {
        pinsLoaded.current = true;
        flip(stored);
      })
      .catch(() => showNote("Couldn't save that pin"));
  };

  // Summon signal: refocus, select-all the stale query, fresh empty state.
  useEffect(
    () =>
      onSearchShown((next) => {
        shownRef.current = true;
        setEverShown(true);
        // Every summon starts at the top of its section, outside any
        // opened playlist.
        setOpened(null);
        goSection(next);
        inputRef.current?.focus();
        inputRef.current?.select();
        setNote(null);
        setSelected(0);
        // Every summon starts from the curated set; a pull-refresh advances
        // from there.
        refreshCount.current = 0;
        void refreshEmptyState(0);
        loadPins();
      }),
    [refreshEmptyState, goSection, loadPins],
  );
  // Prefs' Erase history: drop the cached log and what was shown, so the
  // section can't keep resurfacing erased listens.
  useEffect(
    () =>
      onHistoryCleared(() => {
        historyLog.reset();
        resurfaceShown.clear();
        historyArtCache.clear();
        if (shownRef.current) void refreshEmptyState(0);
      }),
    [refreshEmptyState],
  );
  // After the first show, a Spotify connect flip refills the empty state
  // without waiting for the next summon. Skip while still hidden so a
  // launch-time status seed does not scan history for a window nobody
  // summoned.
  useEffect(() => {
    inputRef.current?.focus();
    if (!shownRef.current) return;
    refreshCount.current = 0;
    void refreshEmptyState(0);
    loadPins();
  }, [refreshEmptyState, loadPins, spotify.connected]);

  // Row-source flips (typing the first char, clearing) restart selection at
  // the top — without this the RAW selected can sit past the new list and
  // ArrowUp reads as dead until it walks back into range. The swap tick
  // resets with it: after a pull, a type-then-clear round trip re-showed the
  // SAME rows through the pull ripple — replayed motion for content that
  // didn't change (unlicensed; the ripple is pull feedback only).
  useEffect(() => {
    setSelected(0);
    setSwapTick(0);
  }, [hasQuery]);

  const rows: SearchRow[] = hasQuery ? (results ?? []).map(trackRow) : resurfaced;
  // "Your playlists" follows the history rows in the same keyboard list.
  const picks: Item[] = useMemo(
    () => (songsHome && spotify.connected ? playlistPickItems(lib, pins, nowCtx, PLAYLIST_PICKS) : []),
    [songsHome, spotify.connected, lib, pins, nowCtx],
  );
  const pinSet = useMemo(() => new Set(pins.map(pinKey)), [pins]);
  // The list the keys walk: Songs' rows then its playlists, or the
  // section's items (an opened playlist's Play button is slot 0, its songs
  // follow).
  const listLen =
    section === "songs"
      ? rows.length + picks.length
      : drilling
        ? shownItems.length + 1
        : shownItems.length;
  const sel = Math.min(selected, Math.max(listLen - 1, 0));
  const itemAt = (i: number): Item | "play" | undefined =>
    section === "songs"
      ? picks[i - rows.length]
      : drilling
        ? i === 0
          ? "play"
          : shownItems[i - 1]
        : shownItems[i];
  const selItem = itemAt(sel);
  /** The playlist Ctrl+P would pin at the selection, if any. */
  const pinTarget =
    selItem && selItem !== "play" && selItem.open && !drilling && lib.status === "ok" && pinnable(lib, selItem.open)
      ? selItem.open
      : null;
  // Keep the keyboard selection on screen in the long lists.
  useEffect(() => {
    if (section === "songs") return;
    document.getElementById(`search-opt-${sel}`)?.scrollIntoView({ block: "nearest" });
  }, [sel, section]);

  const playRow = async (row: SearchRow) => {
    // Double-press / slow resolve: tell the user instead of a dead click.
    if (busy.current) {
      showNote("Still working…");
      return;
    }
    busy.current = true;
    try {
      // Resolve BEFORE dismissing — it's one fast search for un-enriched
      // history rows (instant for search results), and "couldn't find it"
      // still has a surface to land on.
      const uri = await resolveUri(row);
      if (!uri) {
        showNote("Couldn't find it on Spotify");
        return;
      }
      // Await the jump WHILE Search is still open. Dismissing first and
      // ignoring the status (the old light-exit path) swallowed no_device /
      // busy / diverged — the click felt dead. Hide only when playback
      // actually started; keep the note seat for failures.
      let status: string;
      try {
        status = await commands.playNow(uri);
      } catch {
        showNote("Spotify unreachable");
        return;
      }
      const fail = playNowNote(status);
      if (fail) {
        showNote(fail);
        return;
      }
      setQuery("");
      setNote(null);
      commands.searchHide();
    } finally {
      busy.current = false;
    }
  };

  const queueRow = async (row: SearchRow) => {
    // Same one-write-at-a-time gate as playRow: a held Shift+Enter
    // key-repeats, and upnext_add has no dedupe (quick-review catch).
    if (busy.current) {
      showNote("Still working…");
      return;
    }
    busy.current = true;
    try {
      const uri = await resolveUri(row);
      if (!uri) {
        showNote("Couldn't find it on Spotify");
        return;
      }
      try {
        commands.upnextAdd(
          row.track ?? {
            uri,
            title: row.title,
            artist: row.artist,
            album: "",
            duration_ms: 0,
            art_url: row.artUrl,
          },
        );
      } catch {
        showNote("Couldn't queue that");
        return;
      }
      flash(row.key);
      showNote(`Queued · ${row.title}`);
    } finally {
      busy.current = false;
    }
  };

  // Disconnected → an in-place Connect button (below); connected-but-offline
  // still narrates. `gated` blocks Enter-to-play and hides the ↵/⇧↵ hint.
  const offline = spotify.connected && searchStatus === "offline";
  const gated = !spotify.connected || offline;

  const songsKeyDown = (e: React.KeyboardEvent) => {
    if (e.key === "Escape") {
      e.preventDefault();
      commands.searchHide();
    } else if (e.key === "ArrowDown") {
      // Step from the CLAMPED position — the raw state can sit past a
      // shrunken list, where stepping it would strand the highlight.
      e.preventDefault();
      setSelected(Math.min(sel + 1, Math.max(listLen - 1, 0)));
    } else if (e.key === "ArrowUp") {
      e.preventDefault();
      // Pull-to-refresh: Up while ALREADY at the top slot rolls a fresh set
      // (the phone gesture). Only in the empty state, with rows to replace,
      // and never while a fetch is in flight (would answer "busy"). No
      // toast: the skeleton wait + the row-swap ripple ARE the refresh
      // narration — the "Fresh picks" caption was double-speak (Thien,
      // 2026-07-17).
      if (!hasQuery && sel === 0 && !gated && rows.length > 0) {
        refreshCount.current += 1;
        void refreshEmptyState(refreshCount.current);
        return;
      }
      setSelected(Math.max(sel - 1, 0));
    } else if (e.key === "Enter" && sel >= rows.length && picks[sel - rows.length] && !gated) {
      e.preventDefault();
      if (e.repeat) return;
      activate(sel, e.shiftKey);
    } else if (e.key === "Enter" && rows[sel] && !gated) {
      e.preventDefault();
      // A HELD Enter/Shift+Enter key-repeats, and the busy gate frees in a
      // microtask (resolveUri resolves synchronously for enriched rows)
      // before the next repeat keydown — so a repeat slips the gate and
      // upnext_add, which has no dedupe, double-queues (audit A6-5). One
      // physical press = one action: ignore auto-repeat outright. The play
      // path dismisses on its first fire, but a held repeat still reached
      // playNow twice before the hide landed — this covers both verbs.
      if (e.repeat) return;
      if (e.shiftKey) void queueRow(rows[sel]);
      else void playRow(rows[sel]);
    }
  };

  // ---- Library / History verbs ----

  /** Play a playlist (or Liked Songs) as the new context, optionally from
   * one of its songs. Same one-at-a-time gate and stay-open-on-failure as
   * playRow. */
  const playContext = async (contextUri: string, offsetUri?: string) => {
    if (busy.current) {
      showNote("Still working…");
      return;
    }
    busy.current = true;
    try {
      let status: string;
      try {
        status = await commands.playContext(contextUri, offsetUri);
      } catch {
        showNote("Spotify unreachable");
        return;
      }
      const fail = playNowNote(status);
      if (fail) {
        showNote(fail);
        return;
      }
      setNote(null);
      commands.searchHide();
    } finally {
      busy.current = false;
    }
  };
  const playTarget = (t: OpenTarget) => {
    // Liked Songs plays as the account's collection context, which needs
    // the account id the library load returned.
    if (t.kind === "liked" && !lib.userId) {
      showNote("Couldn't start Liked Songs");
      return;
    }
    void playContext(t.uri);
  };
  const openTarget = (t: OpenTarget) => {
    // Opened from "Your playlists" in Songs: it opens inside Library, and
    // Esc lands on the top of the Library list.
    if (section !== "library") {
      goSection("library");
      libReturn.current = 0;
    } else libReturn.current = sel;
    setOpened(t);
    setDrillQuery("");
    setSelected(1);
  };
  const closeTarget = () => {
    setOpened(null);
    setSelected(libReturn.current);
    setFocusTick((n) => n + 1);
  };
  /** Enter (or a click) on slot `i`; `shift` = Shift+Enter. */
  const activate = (i: number, shift: boolean) => {
    if (!spotify.connected) {
      showNote("Connect Spotify to play");
      return;
    }
    const it = itemAt(i);
    if (!it) return;
    if (it === "play") {
      if (opened) playTarget(opened);
      return;
    }
    if (it.open) {
      if (shift) playTarget(it.open);
      else openTarget(it.open);
      return;
    }
    if (!it.song) return;
    if (shift) void queueRow(it.song);
    else if (it.context && it.song.uri) {
      if (it.context.endsWith(":collection") && !lib.userId) void playRow(it.song);
      else void playContext(it.context, it.song.uri);
    } else void playRow(it.song);
  };

  const sectionKeyDown = (e: React.KeyboardEvent) => {
    if (e.key === "Escape") {
      e.preventDefault();
      if (drilling) closeTarget();
      else commands.searchHide();
    } else if (e.key === "ArrowDown") {
      e.preventDefault();
      const next = Math.min(sel + 1, Math.max(listLen - 1, 0));
      setSelected(next);
      if (section === "history" && next >= histRender - 5) {
        if (histRender < items.length) setHistRender((r) => r + HISTORY_RENDER_STEP);
        else history.loadMore();
      }
    } else if (e.key === "ArrowUp") {
      e.preventDefault();
      setSelected(Math.max(sel - 1, 0));
    } else if (e.key === "Enter" && listLen > 0) {
      e.preventDefault();
      // One physical press = one action (see the Songs handler).
      if (e.repeat) return;
      activate(sel, e.shiftKey);
    }
  };

  const onKeyDown = (e: React.KeyboardEvent) => {
    // Ctrl+P pins the selected playlist to Songs. Always swallowed: in the
    // webview it would otherwise open the print dialog.
    if ((e.ctrlKey || e.metaKey) && !e.altKey && e.key.toLowerCase() === "p") {
      e.preventDefault();
      if (!e.repeat && pinTarget) flipPin(pinTarget);
      return;
    }
    // Tab walks the section strip (Shift+Tab backwards), like Raycast. The
    // input is the pane's only focus stop, so nothing else wants Tab.
    if (e.key === "Tab" && !e.ctrlKey && !e.altKey && !e.metaKey) {
      e.preventDefault();
      goSection(nextSection(section, e.shiftKey ? -1 : 1));
      return;
    }
    if (section === "songs") songsKeyDown(e);
    else sectionKeyDown(e);
  };

  const onListScroll = () => {
    if (section !== "history") return;
    const el = listRef.current;
    if (!el || el.scrollTop + el.clientHeight < el.scrollHeight - 160) return;
    if (histRender < items.length) setHistRender((r) => r + HISTORY_RENDER_STEP);
    else history.loadMore();
  };

  // The input belongs to the current section's filter.
  const inputValue =
    section === "songs" ? query : section === "history" ? histQuery : drilling ? drillQuery : libQuery;
  const setInput = (v: string) => {
    if (section === "songs") setQuery(v);
    else if (section === "history") setHistQuery(v);
    else if (drilling) setDrillQuery(v);
    else setLibQuery(v);
  };
  const placeholder =
    section === "songs"
      ? "Play something…"
      : section === "history"
        ? "What did you play?"
        : opened
          ? `Filter ${opened.name}…`
          : "Find a playlist…";
  const inputLabel =
    section === "songs"
      ? "Search Spotify"
      : section === "history"
        ? "Search your history"
        : opened
          ? `Filter ${opened.name}`
          : "Find a playlist";

  // ---- Library / History rendering ----

  /** Hints on a selected playlist: open, play, and pin when it can be. */
  const pinVerbs: [string, HintKeyName][] = [
    ["open", "enter"],
    ["play", "shift"],
    ...(pinTarget ? [[pinSet.has(pinKey(pinTarget.uri)) ? "unpin" : "pin", "pin"] as [string, HintKeyName]] : []),
  ];

  const hoverSelect = (i: number) => (e: React.MouseEvent) => {
    const prev = lastMouse.current;
    lastMouse.current = { x: e.clientX, y: e.clientY };
    if (prev && Math.abs(prev.x - e.clientX) + Math.abs(prev.y - e.clientY) < 3) return;
    if (prev) setSelected(i);
  };
  const prose = (text: string) => (
    <p className="m-0 px-3.5 py-2.5 text-[13px] text-muted">{text}</p>
  );
  const sectionHeader = (text: string) => (
    <p
      role="presentation"
      className="m-0 px-3.5 pb-1.5 pt-2 text-[11px] uppercase tracking-widest text-muted"
    >
      {text}
    </p>
  );
  /** One Library / History row — the Songs row's exact geometry. History
   * draws its own sticky day headers (`inlineHeader` false) and keeps rows
   * clear of them when the selection scrolls into view. */
  const renderItem = (it: Item, slot: number, inlineHeader = true) => {
    const art = it.artUrl ?? (it.thumbKey ? (thumbs.get(it.thumbKey) ?? null) : null);
    return (
      <Fragment key={it.key}>
        {inlineHeader && it.header && sectionHeader(it.header)}
        <div
          id={`search-opt-${slot}`}
          role="option"
          aria-selected={slot === sel}
          onMouseMove={hoverSelect(slot)}
          onClick={(e) => activate(slot, e.shiftKey)}
          // Selection snaps (no transition): arrows move it many times a
          // second, and a fade made the highlight trail the key.
          className={`relative flex h-[52px] shrink-0 cursor-pointer select-none items-center gap-3 rounded-md px-3.5 ${
            inlineHeader ? "" : "scroll-mt-[31px]"
          } ${slot === sel ? "bg-fg/10" : ""}`}
        >
          {it.song && flashKeys.has(it.song.key) && <RowFlash key={flashSeq} />}
          {it.tile ? <ItemTile tile={it.tile} url={art} size={32} /> : <RowThumb url={art} size={32} />}
          <span className="flex min-w-0 flex-1 flex-col">
            <span className="truncate text-[14px] font-medium leading-5 text-fg">{it.title}</span>
            {it.subtitle && <span className="truncate text-[12px] leading-4 text-muted">{it.subtitle}</span>}
          </span>
          {it.right && (
            <span
              className={`max-w-[45%] shrink-0 truncate text-right text-[11px] tabular-nums ${
                it.rightActive ? "font-medium text-fg" : "text-muted/85"
              }`}
            >
              {it.right}
            </span>
          )}
          {pinSlot(it, slot)}
        </div>
      </Fragment>
    );
  };
  /** The pin toggle on a pinnable playlist row: always shown (filled) once
   * pinned, and on the selected row to offer it. A fixed slot, so a row's
   * label doesn't shift when the selection reaches it. */
  const pinSlot = (it: Item, slot: number) => {
    const t = it.open;
    if (!t || drilling || lib.status !== "ok" || !pinnable(lib, t)) return null;
    const pinned = pinSet.has(pinKey(t.uri));
    const label = pinned ? `Unpin ${t.name} from Songs` : `Pin ${t.name} to Songs`;
    return (
      <button
        type="button"
        tabIndex={-1}
        aria-label={label}
        title={`${label} (Ctrl+P)`}
        onClick={(e) => {
          e.stopPropagation();
          flipPin(t);
        }}
        className={`-mr-1.5 grid h-6 w-6 shrink-0 place-items-center rounded-md [transition:color_140ms_var(--ease-out-tk),background-color_140ms_var(--ease-out-tk)] hover:bg-fg/10 hover:text-fg ${
          pinned ? "text-fg/80" : slot === sel ? "text-muted" : "invisible"
        }`}
      >
        <PinIcon filled={pinned} />
      </button>
    );
  };
  const skeletons = (n: number) =>
    Array.from({ length: n }, (_, i) => <SkeletonRow key={`sk${i}`} index={i} />);

  const renderDrill = (t: OpenTarget) => (
    <div id="search-list" role="listbox" aria-label={t.name}>
      {/* Where you are, in the slot "Your library" held: the input alone
          (showing the playlist's name) read like a filter that its songs
          failed. "Library" is the visible back, same as Esc. */}
      <p
        role="presentation"
        className="m-0 flex min-w-0 items-center gap-1.5 px-3.5 pb-1.5 pt-2 text-[11px] uppercase tracking-widest text-muted"
      >
        <button
          type="button"
          tabIndex={-1}
          onClick={closeTarget}
          aria-label="Back to Library"
          className="inline-flex shrink-0 items-center gap-1 uppercase tracking-widest text-muted [transition:color_140ms_var(--ease-out-tk)] hover:text-fg"
        >
          <BackIcon />
          Library
        </button>
        <span aria-hidden="true">/</span>
        <span className="truncate">{t.name}</span>
      </p>
      {/* The opened playlist: identity + Play. Slot 0, so Up from the first
          song reaches Play and Enter there plays the whole thing. */}
      <div
        id="search-opt-0"
        role="option"
        aria-selected={sel === 0}
        aria-label={`Play ${t.name}`}
        onMouseMove={hoverSelect(0)}
        className="flex items-center gap-3 px-3.5 pb-2.5 pt-1.5"
      >
        <ItemTile tile={t.kind === "liked" ? "liked" : "playlist"} url={t.artUrl} size={48} />
        <span className="flex min-w-0 flex-1 flex-col">
          <span className="truncate text-[16px] font-medium leading-[22px] text-fg">{t.name}</span>
          {(t.subtitle || isPlayingTarget(t, nowCtx)) && (
            <span className="truncate text-[12px] leading-4 text-muted">
              {[t.subtitle, isPlayingTarget(t, nowCtx) ? "Playing" : ""].filter(Boolean).join(" · ")}
            </span>
          )}
        </span>
        <button
          type="button"
          tabIndex={-1}
          onClick={() => activate(0, false)}
          // Outlined until selected: a filled button out-shouted the
          // selected song row, which is what Enter actually plays.
          // No transition: Up/Down select it, so it snaps like a row.
          className={`inline-flex h-[26px] shrink-0 items-center gap-1.5 rounded-md pl-2 pr-2.5 text-[12px] font-medium ring-1 ring-inset ${
            sel === 0 ? "bg-fg/20 text-fg ring-transparent" : "text-muted ring-fg/15 hover:bg-fg/10 hover:text-fg"
          }`}
        >
          <PlayIcon />
          Play
        </button>
      </div>
      {openedTracks.status === "loading" ? (
        skeletons(6)
      ) : openedTracks.status === "restricted" ? (
        // Spotify (February 2026) lists songs only for playlists the user
        // owns or collaborates on; playback of the whole playlist still works.
        <p className="m-0 px-3.5 py-2 text-[13px] leading-5 text-muted">
          Spotify only shares the songs of playlists you own or collaborate on. Play still works.
        </p>
      ) : openedTracks.status === "offline" ? (
        prose("Spotify unreachable")
      ) : shownItems.length === 0 ? (
        prose(drillQuery.trim() ? "No songs here match" : "This playlist is empty")
      ) : (
        shownItems.map((it, i) => renderItem(it, i + 1))
      )}
    </div>
  );

  const renderLibrary = () => {
    if (!spotify.connected) {
      return (
        <div className="flex flex-col items-start gap-1.5 px-3.5 py-2.5">
          <SpotifyConnectButton />
          <p className="m-0 text-[12px] text-muted/85">Connect Spotify to see your playlists and Liked Songs.</p>
        </div>
      );
    }
    if (lib.status === "needs_reconnect") {
      return (
        <div className="flex flex-col items-start gap-1.5 px-3.5 py-2.5">
          <ReconnectButton />
          <p className="m-0 text-[12px] text-muted/85">
            Reconnect once so Palette can read your playlists and Liked Songs.
          </p>
        </div>
      );
    }
    if (lib.status === "offline") return prose("Spotify unreachable");
    if (lib.status !== "ok") return skeletons(7);
    if (opened) return renderDrill(opened);
    const q = libQuery.trim();
    const hasPublicHeader = items.some((it) => it.header === "Playlists on Spotify");
    return (
      <div id="search-list" role="listbox" aria-label="Your library">
        {shownItems.map((it, i) => renderItem(it, i))}
        {q && pub.pending && !hasPublicHeader && (
          <>
            {sectionHeader("Playlists on Spotify")}
            <p className="m-0 px-3.5 py-2 text-[12px] text-muted/85">Searching Spotify…</p>
          </>
        )}
        {q && !pub.pending && items.length === 0 && prose("Nothing in your library or on Spotify matches")}
      </div>
    );
  };

  const renderHistory = () => {
    if (history.entries.length === 0) {
      return prose("Songs you play will gather here.");
    }
    if (shownItems.length === 0)
      return prose(history.filling ? "Searching your history…" : "Nothing in your history matches");
    // One block per day, so its header sticks to the top while that day
    // scrolls by and the next day's header pushes it off: deep in History
    // the time alone didn't say which day you were in (Thien, 2026-11-06).
    const days: { label: string; summary: string | null; rows: { it: Item; slot: number }[] }[] = [];
    shownItems.forEach((it, slot) => {
      if (it.header || days.length === 0)
        days.push({ label: it.header ?? "", summary: it.headerRight ?? null, rows: [] });
      days[days.length - 1].rows.push({ it, slot });
    });
    return (
      <div id="search-list" role="listbox" aria-label="History">
        {days.map((day) => (
          <div key={day.rows[0].it.key} role="group" aria-label={day.label}>
            {/* Sticky, opaque (the card's own surface) so rows pass under
                it. -top-1.5 cancels the list's p-1.5, so it pins flush to
                the list's top edge with no sliver of row showing above. */}
            <p
              role="presentation"
              className="sticky -top-1.5 z-10 m-0 flex items-baseline justify-between gap-3 bg-surface px-3.5 pb-1.5 pt-2 text-[11px] text-muted"
            >
              <span className="uppercase tracking-widest">{day.label}</span>
              {/* What that day added up to, under the play-time column. A
                  day still cut off at the page edge shows nothing yet. */}
              {day.summary && (
                <span
                  title="Time you actually listened. A skipped song counts only the part you heard."
                  className="shrink-0 tabular-nums text-muted/85"
                >
                  {day.summary}
                </span>
              )}
            </p>
            {day.rows.map(({ it, slot }) => renderItem(it, slot, false))}
          </div>
        ))}
      </div>
    );
  };

  return (
    // The window is transparent and fixed-size; the p-3 gutter gives the
    // shell's shadow room. A click on the gutter (outside the shell)
    // dismisses — the fixed window's unused area must never read as dead.
    <div
      className="flex h-screen w-screen flex-col p-3"
      onMouseDown={(e) => {
        if (e.target === e.currentTarget) commands.searchHide();
      }}
      onKeyDown={onKeyDown}
    >
      {/* The queue popover's shadow recipe (App.tsx) — not a third invented
          elevation; it also stays inside the 12px gutter, the transparent-
          window clip budget the card shadow once overflowed. */}
      <div
        // Keep focus in the input: the root onKeyDown (Esc/arrows/Enter) lives
        // on a non-focusable div, so a mousedown on non-interactive panel
        // content moves focus to <body> and the pane goes keyboard-dead until
        // the next click (audit A6-9). preventDefault suppresses the focus
        // shift without touching click, so row clicks still play and the input
        // keeps its native caret/selection.
        onMouseDown={(e) => {
          if (e.target !== inputRef.current) e.preventDefault();
        }}
        className="flex min-h-0 flex-1 flex-col overflow-hidden rounded-xl border border-border/10 bg-surface shadow-xl shadow-black/40"
      >
        {/* Opaque text plane inside the rounded card, so the pane's text
            gets ClearType in this transparent window (index.css). */}
        <div className="text-plane flex min-h-0 flex-1 flex-col">
        {/* Search row — the search's one verb. */}
        <div className="flex items-center gap-3 px-5 pb-3 pt-4">
          <span className={searching ? "text-fg" : "text-muted"}>
            <SearchIcon />
          </span>
          <input
            ref={inputRef}
            value={inputValue}
            onChange={(e) => setInput(e.target.value)}
            placeholder={placeholder}
            aria-label={inputLabel}
            role="combobox"
            aria-expanded={listLen > 0}
            aria-controls="search-list"
            aria-activedescendant={listLen > 0 ? `search-opt-${sel}` : undefined}
            spellCheck={false}
            autoCorrect="off"
            autoComplete="off"
            // focus-visible:outline-none out-specificities index.css's global
            // accent focus ring — it's built for 28px buttons, and on a bare
            // full-width input it rendered as a square orange bar (Thien's
            // live feedback). The caret is this input's focus signal; it is
            // the pane's only focusable element.
            className="search-input min-w-0 flex-1 bg-transparent text-[18px] text-fg outline-none placeholder:text-muted focus-visible:[outline:none]"
          />
          {section !== "songs" && spotify.connected && listLen > 0 && (
            <SectionHints
              verbs={
                drilling
                  ? [["play", "enter"], ["queue", "shift"], ["back", "esc"]]
                  : selItem && selItem !== "play" && selItem.open
                    ? pinVerbs
                    : [["play", "enter"], ["queue", "shift"]]
              }
            />
          )}
          {section === "songs" && !gated && selItem && selItem !== "play" && (
            <SectionHints verbs={pinVerbs} />
          )}
          {section === "songs" && !gated && !selItem && (
            <>
              {/* AT mirror: the visual chips are glyph soup to a reader
                  ("return symbol upwards arrow…") — hide them and say it in
                  words, the skeletons' aria-hidden pattern. */}
              <span className="sr-only">
                Enter plays. Shift+Enter queues.
                {!hasQuery && rows.length > 0 ? " Up arrow brings other songs from your history." : ""}
              </span>
              <span aria-hidden className="flex shrink-0 items-center gap-2 text-[11px] text-muted/85">
              {/* "↑ more" only when there ARE rows to re-roll — the Up guard
                  requires rows, and an empty-history user was being promised
                  a no-op (quick-review catch). Raycast's footer grammar:
                  verb label first, then its key(s); groups separated by a
                  hairline, not middots. */}
              <span className="flex items-center gap-1.5">
                play
                <HintKey><EnterKeyIcon /></HintKey>
              </span>
              <span className="h-3 w-px bg-border/10" />
              <span className="flex items-center gap-1.5">
                queue
                <span className="flex items-center gap-[3px]">
                  <HintKey><ShiftKeyIcon /></HintKey>
                  <HintKey><EnterKeyIcon /></HintKey>
                </span>
              </span>
              {!hasQuery && rows.length > 0 && (
                <>
                  <span className="h-3 w-px bg-border/10" />
                  <span className="flex items-center gap-1.5">
                    more
                    <HintKey><UpKeyIcon /></HintKey>
                  </span>
                </>
              )}
              </span>
            </>
          )}
        </div>

        {/* The section strip: what the window is finding. Tab walks it.
            pl-3.5 lines the tab glyphs up with the magnifier; pr-5 matches
            the input row so "next section" ends on the same edge as the
            play/queue hints above it. */}
        <div
          role="tablist"
          aria-label="Search sections"
          className="flex items-center gap-0.5 border-b border-border/10 pb-2.5 pl-3.5 pr-5"
        >
          {SECTIONS.map((sec) => (
            <button
              key={sec}
              type="button"
              role="tab"
              // The input stays the pane's only focus stop (panel mousedown
              // keeps focus there); Tab is the strip's key.
              tabIndex={-1}
              aria-selected={sec === section}
              onClick={() => {
                if (sec === section && drilling) closeTarget();
                else if (sec !== section) goSection(sec);
              }}
              // No transition: Tab flips the active tab, so it snaps like
              // the row selection.
              className={`inline-flex h-[26px] items-center gap-1.5 rounded-md pl-2 pr-2.5 text-[12.5px] font-medium ${
                sec === section ? "bg-fg/10 text-fg" : "text-muted hover:text-fg"
              }`}
            >
              {SECTION_GLYPH[sec]()}
              {SECTION_LABEL[sec]}
            </button>
          ))}
          <span aria-hidden className="ml-auto flex items-center gap-1.5 text-[11px] text-muted/85">
            next section
            <HintKey>
              <TabKeyIcon />
            </HintKey>
          </span>
        </div>

        {/* AT mirror of the states the visuals paint for sighted users (the
            skeletons are aria-hidden): search-in-flight — a status the old
            "Searching…" text used to provide (quick-review a11y catch,
            2026-07-16). */}
        <span role="status" className="sr-only">
          {section === "library"
            ? lib.status === "loading"
              ? "Loading your library"
              : libQuery.trim() && pub.pending
                ? "Searching Spotify playlists"
                : ""
            : section === "history"
              ? ""
              : hasQuery && searching && rows.length === 0
                ? "Searching Spotify"
                : ""}
        </span>

        {/* One left line for the whole pane: the list container's p-1.5 (6px)
            plus px-3.5 (14px) lands rows, headers, prose, and skeletons on
            the SAME 20px inset as the search row's px-5 glyph — the input's
            magnifier, section labels, and row thumbs share one vertical
            line (the alignment sweep, 2026-07-16). */}
        <div
          ref={listRef}
          onScroll={onListScroll}
          className="flex min-h-0 flex-1 flex-col overflow-y-auto p-1.5 [scrollbar-width:none]"
        >
          {section === "library" ? (
            renderLibrary()
          ) : section === "history" ? (
            renderHistory()
          ) : !spotify.connected ? (
            <div className="flex flex-col items-start gap-1.5 px-3.5 py-2.5">
              <SpotifyConnectButton />
              <p className="m-0 text-[12px] text-muted/85">Connect Spotify to search and play.</p>
            </div>
          ) : offline ? (
            <p className="m-0 px-3.5 py-2.5 text-[13px] text-muted">Spotify unreachable</p>
          ) : (
            <>
              {!hasQuery && rows.length === 0 && picks.length === 0 && (
                <p className="m-0 px-3.5 py-2.5 text-[13px] text-muted">
                  Type to search Spotify — tracks you play will gather here.
                </p>
              )}
              {/* First results still in flight — ghost rows (the glyph in the
                  search row tints too), at
                  the count results actually land with (3 ghosts → 8 rows was
                  a vertical jump), and reason-less like real result rows. */}
              {hasQuery &&
                searching &&
                rows.length === 0 &&
                Array.from({ length: RESULT_LIMIT }, (_, i) => (
                  <SkeletonRow key={i} index={i} />
                ))}
              {hasQuery && !searching && rows.length === 0 && (
                <p className="m-0 px-3.5 py-2.5 text-[13px] text-muted">No matches on Spotify</p>
              )}
              <div
                id="search-list"
                role="listbox"
                aria-label={hasQuery ? "Search results" : "From your history and your playlists"}
              >
                {rows.map((row, i) => {
                  // Section headers ride INSIDE the flat list so keyboard nav
                  // spans both sections with one index; presentation role so a
                  // reader skips them as options.
                  const header = !hasQuery && i === 0 && resurfaced.length > 0 ? "From your history" : null;
                  return (
                    // The tick prefix remounts the SET on a pull so the ripple
                    // is uniform (partially-animating rows read as a bug, and
                    // a class flip on survivors would replay anyway); headers
                    // remount too but carry no animation — chrome holds still.
                    <Fragment key={`${swapTick}:${row.key}`}>
                      {header && (
                        <p
                          role="presentation"
                          className="m-0 px-3.5 pb-1.5 pt-2 text-[11px] uppercase tracking-widest text-muted"
                        >
                          {header}
                        </p>
                      )}
                  <div
                    id={`search-opt-${i}`}
                    role="option"
                    aria-selected={i === sel}
                    onMouseMove={(e) => {
                      const prev = lastMouse.current;
                      lastMouse.current = { x: e.clientX, y: e.clientY };
                      if (prev && Math.abs(prev.x - e.clientX) + Math.abs(prev.y - e.clientY) < 3) return;
                      if (prev) setSelected(i);
                    }}
                    // Shift queues, as Shift+Enter does and as a click on a
                    // Library or History row already did.
                    onClick={(e) => void (e.shiftKey ? queueRow(row) : playRow(row))}
                    // Selection snaps, as in renderItem: no trailing fade
                    // behind the arrow keys.
                    className={`relative flex h-[52px] cursor-pointer select-none items-center gap-3 rounded-md px-3.5 ${
                      i === sel ? "bg-fg/10" : ""
                    } ${!hasQuery && swapTick > 0 ? "row-swap-in" : ""}`}
                    style={!hasQuery && swapTick > 0 ? { animationDelay: `${i * 20}ms` } : undefined}
                  >
                    {flashKeys.has(row.key) && <RowFlash key={flashSeq} />}
                    <RowThumb url={row.artUrl} size={32} />
                    <span className="flex min-w-0 flex-1 flex-col">
                      <span className="truncate text-[14px] font-medium leading-5 text-fg">{row.title}</span>
                      <span className="truncate text-[12px] leading-4 text-muted">{row.artist}</span>
                    </span>
                    {/* Why, flush right — keeps the empty state at 7×52 so the
                        born-at-size window seats every row (search.rs H=586).
                        Native title carries the full string when the label is
                        clipped; stacking it under identity blew past six rows. */}
                    {row.reason ? (
                      <span
                        title={row.reason}
                        className="max-w-[45%] shrink-0 truncate text-right text-[11px] text-muted/85"
                      >
                        {row.reason}
                      </span>
                    ) : null}
                  </div>
                    </Fragment>
                  );
                })}
                {/* "Your playlists": pinned, then recently played. Rendered
                    like Library's rows (Enter opens, Shift+Enter plays). */}
                {picks.map((it, j) => renderItem(it, rows.length + j))}
              </div>
            </>
          )}
        </div>

        {/* Quiet feedback line — the search's toast. */}
        <p aria-live="polite" className="m-0 min-h-[30px] border-t border-border/10 px-5 py-1.5 text-[12px] leading-[18px] text-muted">
          {note}
        </p>
        </div>
      </div>
    </div>
  );
}
