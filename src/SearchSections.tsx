/*
 * The search window's Library and History sections (Search.tsx owns the
 * shell, the input, the keys and Songs). Split by intent (design board
 * "1 · Split by intent", 2026-11): the queue button answers "what plays
 * next"; Search answers "find me something" and holds Songs, Library and
 * History.
 *
 * Library = Liked Songs, the user's playlists, then the ones they follow.
 * Loaded ONCE per app session (library.rs), cached in this realm and
 * filtered locally on every keystroke; public "Playlists on Spotify" come
 * from a debounced playlist search below. Enter on a playlist opens its songs
 * in the same window (Play in the header); Shift+Enter plays it outright.
 *
 * History = the local play log (history.rs history_page), newest first,
 * grouped by day with play times.
 *
 * Monochrome like the rest of this window (Search.tsx header): the design
 * board tinted the active tab icon, the Liked Songs tile and the playing row
 * with the song accent; this window renders no now-playing identity, so
 * those stay neutral.
 */
import { useCallback, useEffect, useRef, useState } from "react";
import { commands, onHistoryCleared, onSpotifyStatus } from "./lib/backend";
import { useCrispArt } from "./lib/crispArt";
import {
  filterRanked,
  fmtDuration,
  dayTotals,
  daySummary,
  groupByDay,
  likedContext,
  matchRank,
  matchSongs,
  norm,
  playlistPicks,
  playlistSubtitle,
  playTime,
  restOfLog,
  songCount,
  sortRecent,
} from "./lib/searchLibrary";
import { createHistoryLog } from "./lib/resurface";
import type { HistoryEntry, NowContext, PlaylistSummary, QueueTrack } from "./types";
import { HeartIcon, LibraryIcon } from "./icons/searchIcons";

/** One playable song row (Songs, Library songs, History). */
export interface SearchRow {
  key: string;
  title: string;
  artist: string;
  artUrl: string | null;
  /** Full track when it came from Spotify; history rows resolve on demand. */
  track: QueueTrack | null;
  uri: string | null;
  /** Why a resurfaced row is here — rendered on the row. Unlabeled, the
   * picks read as a bug ("why these two? why did one change?") — Thien's
   * live feedback, 2026-07-12. */
  reason?: string;
}

export function trackRow(t: QueueTrack): SearchRow {
  return { key: t.uri, title: t.title, artist: t.artist, artUrl: t.art_url, track: t, uri: t.uri };
}

/** Something Enter can open: Liked Songs or a playlist. */
export interface OpenTarget {
  kind: "liked" | "playlist";
  /** Playback context. */
  uri: string;
  /** Playlist id ("" for Liked Songs). */
  id: string;
  name: string;
  subtitle: string;
  artUrl: string | null;
  /** Spotify lists the songs (Liked Songs, owned or collaborative). */
  readable: boolean;
}

/** One row of the Library / drill-in / History lists. */
export interface Item {
  key: string;
  /** A section header rendered above this row. */
  header?: string | null;
  /** History: the day's "14 songs · 52 min", right side of its header. */
  headerRight?: string | null;
  title: string;
  subtitle: string;
  artUrl: string | null;
  /** Placeholder tile when there's no art. */
  tile?: "liked" | "playlist";
  right?: string;
  /** The right label marks what's playing ("Playing" / "Now"): brighter
   * text, never accent. */
  rightActive?: boolean;
  /** History rows: the thumb-cache key their art resolves through
   * (useHistoryThumbs), looked up at render. */
  thumbKey?: string;
  song?: SearchRow;
  /** Song inside a playlist: Enter plays it in this context. */
  context?: string;
  open?: OpenTarget;
}

// ---- library cache (lives as long as the window: the whole app session) ----

type LibStatus = "idle" | "loading" | "ok" | "needs_reconnect" | "offline" | "disconnected";

export interface Library {
  status: LibStatus;
  userId: string;
  playlists: PlaylistSummary[];
  /** Context uris from recently played, newest first. */
  recent: string[];
  /** null until Liked Songs land (it loads after the playlists). */
  liked: QueueTrack[] | null;
  likedTotal: number | null;
  /** The Liked Songs load failed (the playlists may still be fine). */
  likedFailed: boolean;
  loadedAt: number;
}

const EMPTY_LIB: Library = {
  status: "idle",
  userId: "",
  playlists: [],
  recent: [],
  liked: null,
  likedTotal: null,
  likedFailed: false,
  loadedAt: 0,
};
/** A Library opened after this long since the last load refreshes in the
 * background (the cached list keeps showing meanwhile). */
const LIB_TTL_MS = 30 * 60_000;

let libCache: Library = EMPTY_LIB;
/** Songs of opened playlists ("ok" and "restricted" answers only — a
 * transient miss must not pin a dead playlist for the session). */
const playlistCache = new Map<string, { status: "ok" | "restricted"; tracks: QueueTrack[] }>();

/** The cached library, loaded on first activation (and refreshed past the
 * TTL). A Spotify connection change (connect, the scope reconnect,
 * disconnect) drops the cache — the grant behind it changed. */
export function useLibrary(active: boolean): Library {
  const [lib, setLib] = useState<Library>(libCache);
  const loading = useRef(false);
  const activeRef = useRef(active);
  activeRef.current = active;

  const load = useCallback(async () => {
    if (loading.current) return;
    if (libCache.status === "ok" && Date.now() - libCache.loadedAt < LIB_TTL_MS) {
      setLib(libCache);
      return;
    }
    loading.current = true;
    if (libCache.status !== "ok") {
      libCache = { ...EMPTY_LIB, status: "loading" };
      setLib(libCache);
    }
    try {
      // Both start now; playlists land first so the list paints before a
      // big Liked Songs walk finishes.
      const likedP = commands.spotifyLiked();
      // Settled even on the early returns below (no unhandled rejection).
      likedP.catch(() => {});
      const l = await commands.spotifyLibrary();
      const kept = libCache.status === "ok" ? libCache : null;
      if (l.status !== "ok" && kept) {
        // A failed background refresh keeps the list the user is looking at.
        loading.current = false;
        return;
      }
      libCache = {
        status: l.status,
        userId: l.user_id,
        playlists: l.playlists,
        recent: l.recent_contexts ?? [],
        liked: kept?.liked ?? null,
        likedTotal: kept?.likedTotal ?? null,
        likedFailed: false,
        loadedAt: Date.now(),
      };
      setLib(libCache);
      if (l.status !== "ok") return;
      const liked = await likedP.catch(() => null);
      libCache =
        liked?.status === "ok"
          ? { ...libCache, liked: liked.tracks, likedTotal: liked.total ?? liked.tracks.length }
          : { ...libCache, likedFailed: libCache.liked === null };
      setLib(libCache);
    } catch {
      if (libCache.status !== "ok") {
        libCache = { ...EMPTY_LIB, status: "offline" };
        setLib(libCache);
      }
    } finally {
      loading.current = false;
    }
  }, []);

  useEffect(() => {
    if (active) void load();
  }, [active, load]);

  // The first status callback is the seed, not a change.
  const seenStatus = useRef<boolean | null>(null);
  useEffect(
    () =>
      onSpotifyStatus((s) => {
        const first = seenStatus.current === null;
        seenStatus.current = s.connected;
        // Every event after the seed counts, even connected → connected: a
        // re-consent while already connected IS the scope reconnect.
        if (first) return;
        libCache = EMPTY_LIB;
        playlistCache.clear();
        setLib(libCache);
        if (activeRef.current && s.connected) void load();
      }),
    [load],
  );
  return lib;
}

/** Songs for an opened target: Liked Songs from the cache, a playlist from
 * playlistCache or a fetch. */
export function useOpenedTracks(
  target: OpenTarget | null,
  lib: Library,
): { status: "loading" | "ok" | "restricted" | "offline"; tracks: QueueTrack[] } {
  const [state, setState] = useState<{
    id: string;
    status: "loading" | "ok" | "restricted" | "offline";
    tracks: QueueTrack[];
  }>({ id: "", status: "loading", tracks: [] });
  const id = target?.kind === "playlist" ? target.id : "";
  useEffect(() => {
    if (!id) return;
    const hit = playlistCache.get(id);
    if (hit) {
      setState({ id, ...hit });
      return;
    }
    let alive = true;
    setState({ id, status: "loading", tracks: [] });
    void commands
      .spotifyPlaylistTracks(id)
      .then((r) => {
        if (!alive) return;
        if (r.status === "ok" || r.status === "restricted") {
          const entry = { status: r.status, tracks: r.tracks };
          playlistCache.set(id, entry);
          setState({ id, ...entry });
        } else {
          setState({ id, status: "offline", tracks: [] });
        }
      })
      .catch(() => {
        if (alive) setState({ id, status: "offline", tracks: [] });
      });
    return () => {
      alive = false;
    };
  }, [id]);
  if (!target) return { status: "loading", tracks: [] };
  if (target.kind === "liked") {
    if (lib.liked) return { status: "ok", tracks: lib.liked };
    return { status: lib.likedFailed ? "offline" : "loading", tracks: [] };
  }
  if (!target.readable) return { status: "restricted", tracks: [] };
  return state.id === id ? state : { status: "loading", tracks: [] };
}

// ---- what's playing ----

/** A fresh currently-playing read whenever the section opens or the window
 * is summoned (`tick`), so the "Playing" labels follow changes made in the
 * Spotify app too. */
export function useNowContext(active: boolean, tick: number): NowContext | null {
  const [now, setNow] = useState<NowContext | null>(null);
  useEffect(() => {
    if (!active) return;
    let alive = true;
    void commands
      .spotifyNowContext()
      .then((n) => {
        if (alive) setNow(n);
      })
      .catch(() => {});
    return () => {
      alive = false;
    };
  }, [active, tick]);
  return now;
}

/** Whether `target` is the context Spotify is playing. Liked Songs can come
 * back as any `…:collection` spelling. */
export function isPlayingTarget(target: { uri: string; kind?: string }, now: NowContext | null): boolean {
  const ctx = now?.context_uri;
  if (!ctx) return false;
  if (target.uri.endsWith(":collection")) return ctx.endsWith(":collection");
  return ctx === target.uri;
}

// ---- public playlist search ----

const PUBLIC_DEBOUNCE_MS = 300;
const PUBLIC_LIMIT = 5;

/** Debounced, latest-wins "Playlists on Spotify" for a non-empty query. */
export function usePublicPlaylists(
  query: string,
  active: boolean,
): { pending: boolean; playlists: PlaylistSummary[] } {
  const [res, setRes] = useState<{ q: string; playlists: PlaylistSummary[] }>({ q: "", playlists: [] });
  const gen = useRef(0);
  const q = query.trim();
  useEffect(() => {
    if (!active || !q) return;
    const t = window.setTimeout(() => {
      const g = ++gen.current;
      void commands
        .spotifySearchPlaylists(q, PUBLIC_LIMIT)
        .then((r) => {
          if (g === gen.current) setRes({ q, playlists: r.status === "ok" ? r.playlists : [] });
        })
        .catch(() => {
          if (g === gen.current) setRes({ q, playlists: [] });
        });
    }, PUBLIC_DEBOUNCE_MS);
    return () => window.clearTimeout(t);
  }, [q, active]);
  if (!q) return { pending: false, playlists: [] };
  return res.q === q ? { pending: false, playlists: res.playlists } : { pending: true, playlists: [] };
}

// ---- item builders ----

const LIKED_NAME = "Liked Songs";
/** Library songs shown under a filter (the playlists are the point). */
const SONG_MATCHES = 6;

function likedTarget(lib: Library): OpenTarget {
  return {
    kind: "liked",
    uri: likedContext(lib.userId),
    id: "",
    name: LIKED_NAME,
    subtitle:
      lib.likedTotal !== null ? songCount(lib.likedTotal) : lib.likedFailed ? "" : "Loading…",
    artUrl: null,
    readable: true,
  };
}

function playlistTarget(p: PlaylistSummary, ownedByMe: boolean): OpenTarget {
  return {
    kind: "playlist",
    uri: p.uri,
    id: p.id,
    name: p.name,
    subtitle: playlistSubtitle(p, ownedByMe),
    artUrl: p.art_url,
    readable: p.mine,
  };
}

function targetItem(t: OpenTarget, right?: string): Item {
  return {
    key: t.uri,
    title: t.name,
    subtitle: t.subtitle,
    artUrl: t.artUrl,
    tile: t.kind === "liked" ? "liked" : "playlist",
    right,
    open: t,
  };
}

/** Whether `t` can be pinned: Liked Songs, or a playlist in the library
 * (a public search hit would vanish from the pins the next time it loads). */
export function pinnable(lib: Library, t: OpenTarget): boolean {
  return t.kind === "liked" || lib.playlists.some((p) => p.uri === t.uri);
}

/** The Songs section's "Your playlists" rows (searchLibrary.playlistPicks):
 * pinned first, then recently played, the playing one marked. */
export function playlistPickItems(
  lib: Library,
  pins: readonly string[],
  now: NowContext | null,
  max: number,
): Item[] {
  if (lib.status !== "ok") return [];
  const byUri = new Map(lib.playlists.map((p) => [p.uri, p]));
  const recent = now?.context_uri ? [now.context_uri, ...lib.recent] : lib.recent;
  const known = (uri: string) => uri.endsWith(":collection") || byUri.has(uri);
  const items = playlistPicks(pins, recent, known, max).map(({ uri, pinned }) => {
    const p = byUri.get(uri);
    const t = p ? playlistTarget(p, p.mine) : likedTarget(lib);
    return { ...targetItem(t, pinned ? "Pinned" : "Played recently"), key: `pick:${t.uri}` };
  });
  if (items.length) items[0].header = "Your playlists";
  return markPlaying(items, now);
}

/** The Library list. No query: Liked Songs, your playlists, then the ones
 * you follow. A query: matching library playlists and songs under "Your
 * library", then public playlists under "Playlists on Spotify". */
export function libraryItems(
  lib: Library,
  query: string,
  publicHits: PlaylistSummary[],
  now: NowContext | null = null,
): Item[] {
  if (lib.status !== "ok") return [];
  return markPlaying(libraryItemsBase(lib, query, publicHits, now), now);
}

/** "Playing" on the playlist Spotify is playing, over its usual label. */
function markPlaying(items: Item[], now: NowContext | null): Item[] {
  return items.map((it) =>
    it.open && isPlayingTarget(it.open, now) ? { ...it, right: "Playing", rightActive: true } : it,
  );
}

function libraryItemsBase(
  lib: Library,
  query: string,
  publicHits: PlaylistSummary[],
  now: NowContext | null,
): Item[] {
  const q = norm(query);
  // "Yours" = owned or collaborative (Spotify lists their songs); followed
  // playlists come after, labeled.
  // Recently played first within each group (Spotify's own order, roughly
  // newest playlist first, read as random — Thien, 2026-11-06).
  const own = sortRecent(lib.playlists.filter((p) => p.mine), lib.recent, now);
  const followed = sortRecent(lib.playlists.filter((p) => !p.mine), lib.recent, now);
  const ordered = [...own, ...followed];
  const items: Item[] = [];
  if (!q) {
    items.push(targetItem(likedTarget(lib)));
    own.forEach((p) => items.push(targetItem(playlistTarget(p, true))));
    followed.forEach((p) => items.push(targetItem(playlistTarget(p, false), "Following")));
  } else {
    if (matchRank(LIKED_NAME, q) !== null) items.push(targetItem(likedTarget(lib), "Playlist"));
    filterRanked(ordered, q, (p) => [p.name]).forEach((p) =>
      items.push(targetItem(playlistTarget(p, p.mine), "Playlist")),
    );
    const opened = ordered
      .map((p) => ({ name: p.name, tracks: playlistCache.get(p.id)?.tracks ?? [] }))
      .filter((p) => p.tracks.length > 0);
    matchSongs(lib.liked ?? [], opened, q, SONG_MATCHES).forEach((s) =>
      items.push({
        key: `song:${s.track.uri}`,
        title: s.track.title,
        subtitle: `${s.track.artist} · in ${s.from}`,
        artUrl: s.track.art_url,
        right: "Song",
        song: trackRow(s.track),
      }),
    );
  }
  if (items.length) items[0].header = "Your library";
  if (q) {
    const mineIds = new Set(lib.playlists.map((p) => p.id));
    const pub = publicHits
      .filter((p) => !mineIds.has(p.id))
      .map((p) => targetItem(playlistTarget(p, false), "Public"));
    if (pub.length) pub[0].header = "Playlists on Spotify";
    items.push(...pub);
  }
  return items;
}

/** An opened playlist's songs, filtered by the drill-in query. */
export function drillItems(
  target: OpenTarget,
  tracks: QueueTrack[],
  query: string,
  now: NowContext | null = null,
): Item[] {
  const q = query.trim();
  const list = q ? filterRanked(tracks, q, (t) => [t.title, t.artist]) : tracks;
  const nowUri = now?.track_uri ?? null;
  return list.map((t, i) => ({
    // Playlists can hold the same song twice; the index keeps keys unique.
    key: `${i}:${t.uri}`,
    title: t.title,
    subtitle: t.artist,
    artUrl: t.art_url,
    right: t.uri === nowUri ? "Now" : fmtDuration(t.duration_ms),
    rightActive: t.uri === nowUri,
    song: trackRow(t),
    context: target.uri,
  }));
}

// ---- history ----

const HISTORY_PAGE = 200;

/** The whole play log, cached for this realm: read on the first summon (for
 * "From your history", Search.tsx) and topped up with new plays on each one
 * after. The History filter reuses it instead of walking the log again. */
export const historyLog = createHistoryLog((before, limit) => commands.historyPage(before, limit));


/** The play log, newest first: a fresh first page every time the section
 * opens (a local read), more pages on scroll. `loadAll` walks the rest of
 * the log so a typed filter searches every play, not just the pages loaded
 * so far; `filling` is true while that walk runs. */
export function useHistoryList(active: boolean): {
  entries: HistoryEntry[];
  loadMore: () => void;
  loadAll: () => void;
  exhausted: boolean;
  filling: boolean;
} {
  const [entries, setEntries] = useState<HistoryEntry[]>([]);
  const [exhausted, setExhausted] = useState(false);
  const [filling, setFilling] = useState(false);
  const gen = useRef(0);
  // One page request at a time (seed, loadMore and loadAll share it).
  const loading = useRef(false);
  // Updated as each page lands, not on render, so the next request never
  // re-reads a page from a stale cursor.
  const cursor = useRef<number | null>(null);
  const done = useRef(false);

  const land = (page: HistoryEntry[], reset: boolean) => {
    if (page.length) cursor.current = page[page.length - 1].started_at_ms;
    done.current = page.length < HISTORY_PAGE;
    setEntries((prev) => (reset ? page : [...prev, ...page]));
    setExhausted(done.current);
  };

  const seed = useCallback(() => {
    const g = ++gen.current;
    loading.current = true;
    cursor.current = null;
    done.current = false;
    setFilling(false);
    void commands
      .historyPage(null, HISTORY_PAGE)
      .then((page) => {
        if (g === gen.current) land(page, true);
      })
      .catch(() => {})
      .finally(() => {
        if (g === gen.current) loading.current = false;
      });
  }, []);

  const activeRef = useRef(active);
  activeRef.current = active;
  useEffect(() => {
    if (active) seed();
  }, [active, seed]);
  useEffect(
    () =>
      onHistoryCleared(() => {
        thumbCache.clear();
        if (activeRef.current) seed();
        else {
          gen.current += 1;
          cursor.current = null;
          done.current = false;
          setEntries([]);
        }
      }),
    [seed],
  );

  const loadMore = useCallback(() => {
    if (loading.current || done.current || cursor.current === null) return;
    const g = gen.current;
    loading.current = true;
    void commands
      .historyPage(cursor.current, HISTORY_PAGE)
      .then((page) => {
        if (g === gen.current) land(page, false);
      })
      .catch(() => {})
      .finally(() => {
        if (g === gen.current) loading.current = false;
      });
  }, []);

  // Mirror of `entries` for loadAll, which runs outside a render.
  const entriesRef = useRef(entries);
  entriesRef.current = entries;

  const loadAll = useCallback(() => {
    if (loading.current || done.current || cursor.current === null) return;
    const g = gen.current;
    loading.current = true;
    setFilling(true);
    void (async () => {
      try {
        // The cached whole log first: one commit instead of a page per
        // round trip. Walking 200 at a time re-filtered the growing list on
        // every page (about 0.8s of work for a one-letter filter on Thien's
        // 12,900 plays, against 23ms in one go).
        const all = await historyLog.syncEntries();
        if (g !== gen.current) return;
        const rest = restOfLog(all, entriesRef.current);
        if (rest) {
          setEntries((prev) => prev.concat(rest));
          done.current = true;
          setExhausted(true);
          return;
        }
        while (g === gen.current && !done.current && cursor.current !== null) {
          const page = await commands.historyPage(cursor.current, HISTORY_PAGE);
          if (g !== gen.current) return;
          land(page, false);
        }
      } catch {
        // A failed read leaves what loaded; the next keystroke retries.
      } finally {
        if (g === gen.current) {
          loading.current = false;
          setFilling(false);
        }
      }
    })();
  }, []);
  return { entries, loadMore, loadAll, exhausted, filling };
}

/** Thumb data URLs by history key (successes and misses both — a key's
 * thumb doesn't appear later in a way this list needs). */
const thumbCache = new Map<string, string | null>();
/** history_thumb_urls reads at most this many keys per call. */
const THUMB_BATCH = 200;

/** Resolves thumbs for `keys` (the rendered rows only) and re-renders as
 * they land. */
export function useHistoryThumbs(keys: string[]): Map<string, string | null> {
  const [, setTick] = useState(0);
  const joined = keys.join("|");
  useEffect(() => {
    let alive = true;
    const missing = [...new Set(keys)].filter((k) => !thumbCache.has(k));
    if (!missing.length) return;
    // One round trip per 200 keys, not one per row.
    const batches: string[][] = [];
    for (let i = 0; i < missing.length; i += THUMB_BATCH) batches.push(missing.slice(i, i + THUMB_BATCH));
    void Promise.all(
      batches.map((batch) =>
        commands
          .historyThumbUrls(batch)
          .then((urls) => batch.forEach((k, i) => thumbCache.set(k, urls[i] ?? null)))
          .catch(() => batch.forEach((k) => thumbCache.set(k, null))),
      ),
    ).then(() => {
      if (alive) setTick((t) => t + 1);
    });
    return () => {
      alive = false;
    };
    // `joined` is the identity of `keys`.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [joined]);
  return thumbCache;
}

/** History rows: filtered by the query (kept chronological, so the day
 * headers stay true), grouped by day, the play time on the right. */
export function historyItems(
  entries: HistoryEntry[],
  query: string,
  now: number,
  complete: boolean,
): Item[] {
  const q = norm(query);
  const list = q
    ? entries.filter((e) => matchRank(e.title, q) !== null || matchRank(e.artist, q) !== null)
    : entries;
  const totals = dayTotals(list, now, complete);
  return groupByDay(list, now).map(({ entry, header }) => ({
    key: `${entry.key}:${entry.started_at_ms}`,
    header,
    headerRight: header && totals.has(header) ? daySummary(totals.get(header)!.count, totals.get(header)!.ms) : null,
    title: entry.title,
    subtitle: entry.artist,
    artUrl: null,
    thumbKey: entry.key,
    right: playTime(entry.started_at_ms),
    song: {
      key: entry.key,
      title: entry.title,
      artist: entry.artist,
      artUrl: null,
      track: null,
      uri: entry.spotify_uri,
    },
  }));
}

/** A tile for Liked Songs or a playlist without art — neutral, never accent. */
export function ItemTile({ tile, url, size }: { tile: "liked" | "playlist"; url: string | null; size: number }) {
  const [failed, setFailed] = useState<string | null>(null);
  const src = useCrispArt(url && url !== failed ? url : null, size);
  return (
    <span
      aria-hidden
      className={`art-edge grid shrink-0 place-items-center overflow-hidden bg-surface-2 ${
        tile === "liked" ? "text-fg" : "text-muted"
      }`}
      style={{ width: size, height: size, borderRadius: size >= 48 ? 8 : 6 }}
    >
      {url && url !== failed ? (
        <img
          src={src ?? url}
          alt=""
          className="h-full w-full object-cover"
          draggable={false}
          onError={() => setFailed(url)}
        />
      ) : tile === "liked" ? (
        // 2x on the 48px header tile: an integer scale keeps the edges
        // on whole pixels (icons/searchIcons).
        <HeartIcon scale={size >= 48 ? 2 : 1} />
      ) : (
        <LibraryIcon scale={size >= 48 ? 2 : 1} />
      )}
    </span>
  );
}

/** The scope reconnect: an in-place re-consent (start_connect works while
 * connected and replaces the grant). Neutral ghost button, the
 * SpotifyConnectButton recipe. */
export function ReconnectButton() {
  const [waiting, setWaiting] = useState(false);
  return (
    <button
      type="button"
      disabled={waiting}
      onClick={() => {
        setWaiting(true);
        commands.spotifyConnect();
      }}
      className="inline-flex h-[30px] shrink-0 items-center gap-1.5 whitespace-nowrap rounded-lg border border-border/[0.14] bg-fg/[0.05] px-3 text-[12px] font-medium text-fg [transition:background-color_var(--transition-duration-2)_var(--ease-out-tk)] hover:bg-fg/[0.08] disabled:opacity-60"
    >
      {waiting ? "Approve in the browser…" : "Reconnect Spotify"}
    </button>
  );
}
