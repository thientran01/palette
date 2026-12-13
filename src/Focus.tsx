/*
 * Focus mode (design "B1") — the fullscreen now-playing takeover, in its
 * own webview window (src-tauri/src/focus.rs; opened from the expanded
 * view's expand bracket, closed by Esc / the collapse control / Alt-F4).
 *
 * Composition: "SOUNDBOARD" (the 3-design/3-judge panel's winner,
 * 2026-07-12), RETUNED 2026-07-14 after Thien's live verdicts on two
 * cuts: the original 1170×150 horizon band matched the progress bar's
 * width and read as a second timeline; PR #102's answer (a small wave in
 * the song block) was too small and off to the side. The keeper: the
 * three-band Soundboard skeleton with a SMALLER instrument — upper room
 * (identity column vertically centered on the lyric anchor + receding
 * lyric lines; the fallback centers the same stack), then the horizon
 * (room Waveform, now 19 capsules at 780×100 (⅔ the console) — clearly narrower than
 * the console), then the console. The horizon + console live OUTSIDE
 * the upper-room swap so they never remount: the horizon survives every
 * track change and rides straight through it (its announce ladder was
 * removed 2026-07-23 — the collapse-to-one-dot read as a full reset at
 * room scale; the title fade is the room's track-change beat), staying
 * the room's one now-playing pulse. The upper room carries NO other Waveform
 * (SeparatorDot only): one reactive surface per view. Grafts: art at
 * ~560px (The Hang), the asymmetric deep-bottom lyric mask (The Hang),
 * the reserved lyrics-status caption slot (Gatefold), one-stack-two-seats
 * with an opacity crossfade (The Hang).
 *
 * Track-change grammar: lyricsLive flips false for the fetch interlude
 * on EVERY track change (the key-mismatch gate in lyricsKeyOf's doc
 * comment), so the active seat always exits through the fallback and
 * remounts — per-track state (title fade, lyric panel) resets for free.
 * Anything that must SURVIVE a track change (the riding horizon)
 * must live outside the swap; nothing keyed inside a seat does.
 *
 * Realm notes: own onNowPlaying → posClock.ingest loop (posClock is
 * per-realm), own lyric fetch (disk cache makes the second fetch ~free),
 * own art + accent extraction (each window owns its document's --accent),
 * own initReactive vote (seeded from the persisted pref, same path as
 * main). The media loop and the audio capture gate are widened
 * backend-side to keep feeding this window while the main widget hides
 * behind it.
 */
import { useCallback, useEffect, useRef, useState, type CSSProperties } from "react";
import { AnimatePresence, motion, useReducedMotion } from "motion/react";
import { MorphIcon } from "./icons/MorphIcon";
import { LyricSyncStatus } from "./LyricSyncStatus";
import { lyricLineCount } from "./lib/syncCheck";
import { useKaraokePreference } from "./lib/karaokePreference";
import { LineMenu, type LineTarget } from "./WidgetMenu";
import { hasWordSync } from "./lib/lineFix";
import {
  commands,
  onFocusShown,
  onNowPlaying,
  onSpotifyJump,
  onSpotifyJumpCancel,
} from "./lib/backend";
import { useArt, useArtAccent } from "./lib/artAccent";
import { useFullCover } from "./lib/fullCover";
import { VOCAL_LEAD_MS } from "./lib/lrc";
import * as posClock from "./lib/posClock";
import { initReactive } from "./lib/reactive";
import { DUR, EASE, SLIDE_REST, slideX } from "./lib/tokens";
import { DeviceTag } from "./DeviceTag";
import { LyricsPanel, lyricsKeyOf, lyricsVerdictOf, useLyrics, useSeatHold } from "./LyricsPanel";
import { useCredits } from "./Credits";
import { initTrackDir, SLIDE_PX, SLIDE_SETTLE_MS, takeTrackDir } from "./lib/trackDir";
import { trackIdOf } from "./lib/trackId";
import {
  armSuppression,
  clearSuppression,
  isAnnounceSuppressed,
  QueuePanel,
  useSpotifyDevice,
  useSpotifyStatus,
} from "./Queue";
import { ProgressBar, Transport } from "./Transport";
import { SeparatorDot, Waveform } from "./Waveform";
import { Soundfield } from "./Soundfield";
import { Marquee, MarqueeGroup } from "./Marquee";
import { IN_TAURI, type NowPlaying, type SpotifyDevice } from "./types";

/** How long the "No synced lyrics" caption stays before fading out — the
 * expanded view's rule (App.tsx NO_LYRICS_CAPTION_MS, kept in step): it's an
 * answer to "where are the lyrics", and once read it shouldn't sit under the
 * metadata forever. The reserved slot keeps its height, so nothing moves. */
const NO_LYRICS_CAPTION_MS = 4000;

/** The .view-off fade (index.css) — the lyric column stays mounted this long
 * after the queue opens so it can fade instead of blinking out. */
const VIEW_OFF_MS = 120;

/** How a lyric column that mounts arrives, decided once at mount (a class
 * that changed later would restart its animation): the once-per-takeover
 * entrance brings its own cascade; a remount from closing the queue takes the
 * peer-view swap's view-in; any other plain arrival (lyrics resolving into a
 * HELD split) gets the fast title-in beat — the seat's own crossfade no
 * longer covers the resolve, which lands after it. */
function LyricArrival({
  entrance,
  afterQueue,
  children,
}: {
  entrance: boolean;
  afterQueue: boolean;
  children: React.ReactNode;
}) {
  const [arrival] = useState(() =>
    entrance ? "" : afterQueue ? "view-in" : "animate-[caption-in_90ms_var(--ease-out-tk)_both]",
  );
  return <div className={`flex min-h-0 min-w-0 flex-1 flex-col ${arrival}`}>{children}</div>;
}

/** Identity fields — the same re-render gate App.tsx uses (position lives
 * in posClock, never in React state). */
const IDENTITY_FIELDS = [
  "app_id",
  "player",
  "title",
  "artist",
  "album",
  "status",
  "duration_ms",
  "can_seek",
  "art_id",
] as const satisfies readonly (keyof NowPlaying)[];

function sameIdentity(a: NowPlaying | null, b: NowPlaying): boolean {
  return a !== null && IDENTITY_FIELDS.every((k) => a[k] === b[k]);
}

// useArt / useArtAccent live in src/lib/artAccent.ts (one copy for all
// three realms — each window's own listener still owns its own document's
// --accent; the main widget's extraction doesn't reach here).

/** How long the room's cover fades from one song's art to the next. The
 * same rung as the soundfield behind it (index.css .sf-copy), so the cover
 * and the room change color together. It used to swap in a frame (Thien,
 * 2026-12-12: "it also just blinks in place"). */
const COVER_XFADE_MS = DUR[5];
/** How long the last cover holds when the cover goes missing. On a skip the
 * new song's art is briefly unknown; holding the old one until it lands
 * turns glyph-then-cover into one cross-fade. A song with no art falls to
 * the glyph after this. */
const COVER_HOLD_MS = 1500;

/** `url`, except a missing cover keeps the last one for COVER_HOLD_MS. */
function useHeldCover(url: string | null): string | null {
  const [held, setHeld] = useState(url);
  useEffect(() => {
    if (url) {
      setHeld(url);
      return;
    }
    const t = window.setTimeout(() => setHeld(null), COVER_HOLD_MS);
    return () => window.clearTimeout(t);
  }, [url]);
  return url ?? held;
}

/** The room's cover: a new cover fades in over the one it replaces (App.tsx
 * Art's grammar, at the room's slower rung). Broken art (a CDN 403/404, or
 * AM's lagged first read) degrades to the note glyph — App and the queue
 * rows already do this; the fullscreen room showed the ~560px broken-image
 * icon otherwise (audit A6-7). Failure is keyed to the url itself
 * (RowThumb's pattern), so a new url simply stops matching and retries. */
function FocusArt({ url }: { url: string | null }) {
  const [failed, setFailed] = useState<string | null>(null);
  const usable = url !== null && url !== failed ? url : null;
  const [settled, setSettled] = useState(usable);
  useEffect(() => {
    if (usable === settled) return;
    if (usable === null) {
      // Nothing to fade toward: fall to the glyph plain.
      setSettled(null);
      return;
    }
    const t = window.setTimeout(() => setSettled(usable), COVER_XFADE_MS);
    return () => window.clearTimeout(t);
  }, [usable, settled]);
  const incoming = usable !== null && usable !== settled ? usable : null;
  return (
    <div className="art-edge grid aspect-square w-full place-items-center overflow-hidden rounded-3xl bg-surface-2 text-muted">
      {settled ? (
        <img
          src={settled}
          alt=""
          className="h-full w-full object-cover"
          draggable={false}
          onError={() => setFailed(settled)}
        />
      ) : (
        <MorphIcon name="note" size={44} />
      )}
      {incoming && (
        <img
          key={incoming}
          src={incoming}
          alt=""
          draggable={false}
          onError={() => setFailed(incoming)}
          className="absolute inset-0 h-full w-full object-cover"
          style={{ animation: `caption-in ${COVER_XFADE_MS}ms var(--ease-out-tk) both` }}
        />
      )}
    </div>
  );
}

/** The identity stack: art + metadata + the reserved lyrics-status caption
 * slot (the Gatefold graft — the block never reflows when the state
 * resolves). One stack, two seats: the lyrics room seats it left, the
 * fallback room centers the same markup (The Hang's rule; the rooms swap
 * by opacity crossfade, the art never slides). */
function IdentityStack({
  np,
  artUrl,
  caption,
  captionExpired,
  centered,
  device,
  dx = 0,
  art = true,
}: {
  np: NowPlaying;
  artUrl: string | null;
  /** false: hold the cover's place empty (the split room draws its cover
   * on a layer of its own that doesn't ride the seat's slide; see
   * SplitCover). */
  art?: boolean;
  caption: string | null;
  /** The miss caption answers once, then leaves (the expanded view's
   * grammar) — when true the span fades out but stays mounted so the
   * reserved slot's height never moves; aria-hidden goes with it. */
  captionExpired: boolean;
  centered: boolean;
  /** Non-PC playback device (or null) — the "Playing on <device>" tag under
   * the metadata; the room horizon is at rest because the audio is
   * elsewhere. Already gated to a live Spotify session. */
  device: SpotifyDevice | null;
  /** Track-change slide offset for the keyed metadata block (the CENTERED
   * room, where no seat remount carries direction — the split seat slides
   * as a whole plane and passes 0 so motion never doubles up). Art stays
   * static here; only the split's plane carries it. */
  dx?: number;
}) {
  const align = centered ? "items-center text-center" : "items-start text-left";
  return (
    // Width = var(--art), defined ONCE on each seat in Focus's return
    // (both seats set it identically) — the seats' stack-top math, this
    // width, and the lyric column's bottom-alignment all derive from the
    // same value, which is what makes the aligned edges exact.
    <div className={`flex w-(--art) flex-col ${align}`}>
      {art ? <FocusArt url={artUrl} /> : <div aria-hidden className="aspect-square w-full" />}
      {/* Keyed per track: the metadata remounts with the title beat (fast
          and plain — directional when dx says the room saw a skip). */}
      <div
        key={`${np.title}|${np.artist}`}
        className={`${dx !== 0 ? "track-in" : "title-in"} mt-8 w-full min-w-0`}
        style={dx !== 0 ? ({ "--track-dx": `${dx}px` } as CSSProperties) : undefined}
      >
        <MarqueeGroup>
          <Marquee className="text-[40px] font-medium leading-tight text-fg">{np.title}</Marquee>
          <Marquee className="mt-1 text-[22px] leading-7 text-muted">
            {np.artist}
            {np.album && <SeparatorDot />}
            {np.album}
          </Marquee>
        </MarqueeGroup>
        {device && (
          <div className="mt-2">
            {/* size="lg" — DeviceTag's real room-scale knob; a className
                text-[15px] override silently lost to the component's own
                text-[11px] (conflicting-utility order is load-order). */}
            <DeviceTag device={device} playing={np.status === "playing"} showName size="lg" />
          </div>
        )}
      </div>
      {/* Reserved slot — "Finding lyrics…" answers the wait, the miss stays
          quiet, and the fixed height means resolution never moves the art. */}
      <p className="mt-1 h-7 w-full truncate text-[17px] leading-7 text-muted/85">
        {caption && (
          <span
            key={caption}
            aria-hidden={captionExpired || undefined}
            className={`inline-block ${
              captionExpired
                ? "animate-[caption-out_260ms_var(--ease-out-tk)_both]"
                : `animate-[caption-in_200ms_var(--ease-out-tk)_both] ${
                    caption === "Finding lyrics…" ? "[animation-delay:400ms]" : ""
                  }`
            }`}
          >
            {caption}
          </span>
        )}
      </p>
    </div>
  );
}

export default function Focus() {
  const karaoke = useKaraokePreference();
  const [np, setNp] = useState<NowPlaying | null>(null);
  // Track-change slide direction — the room's own copy of App's ledger
  // consumption (each window's trackDir module is its own instance; the
  // hotkey "track-nudge" event reaches both).
  const [trackDir, setTrackDir] = useState<1 | -1>(1);
  const lastTrackKey = useRef<string | null>(null);
  // The settled slide epoch — App's rule: one perceived change per
  // SLIDE_SETTLE_MS, so GSMTC's piecemeal field flaps can't remount the
  // seat mid-slide (the "held back by a rope" rubber-band, 2026-07-23).
  const [slideEpoch, setSlideEpoch] = useState(0);
  const epochAt = useRef(0);
  useEffect(
    () =>
      onNowPlaying((next) => {
        if (!posClock.ingest(next)) return;
        // track→track consumes; vanish/appear RESETS to forward and still
        // CLEARS the note (a new session can't inherit the last skip's -1,
        // and a stranded note can't misdirect a later advance — App's rule).
        // Song identity (lib/trackId.ts): a late duration is not a skip.
        const nextKey = trackIdOf(next);
        if (nextKey !== lastTrackKey.current) {
          const noted = takeTrackDir();
          setTrackDir(nextKey !== null && lastTrackKey.current !== null ? noted : 1);
          lastTrackKey.current = nextKey;
          const now = performance.now();
          if (now - epochAt.current > SLIDE_SETTLE_MS) {
            epochAt.current = now;
            setSlideEpoch((e) => e + 1);
          }
        }
        setNp((prev) => (sameIdentity(prev, next) ? prev : next));
      }),
    [],
  );
  useEffect(() => initTrackDir(), []);
  const artUrl = useArt(np?.art_id ?? null);
  useArtAccent(artUrl);
  // Spotify's 640px cover when connected (lib/fullCover); the accent above
  // keeps reading the GSMTC cover, a local data URL.
  const coverUrl = useHeldCover(useFullCover(np, artUrl));
  const lyrics = useLyrics(np);
  const credits = useCredits(np);
  useEffect(() => initReactive(), []);
  const reducedMotion = useReducedMotion();
  const spotify = useSpotifyStatus();
  // Non-PC playback device (or null), gated to a live Spotify session — the
  // "Playing on <device>" tag; the room's horizon/waveform rests because the
  // audio is elsewhere.
  const activeDevice = useSpotifyDevice();
  const remoteDevice: SpotifyDevice | null =
    activeDevice && np?.player === "spotify" ? activeDevice : null;
  // Jump-intermediate suppression, exactly the pill's wiring (App.tsx): a
  // play_now jump flickers through intermediates that must not announce —
  // the target's arrival announces once, normally. Since the horizon's
  // visual announce ladder was removed (2026-07-23: its collapse-to-one-dot
  // read as a full reset at room scale), the AT live region below is this
  // window's one announcing surface.
  const announceSuppressed = isAnnounceSuppressed(np);
  useEffect(() => onSpotifyJump(armSuppression), []);
  useEffect(() => onSpotifyJumpCancel(clearSuppression), []);
  // The track-change AT announcement (App.tsx's wiring, own realm — each
  // webview owns its live regions): the room's visual layer is aria-hidden,
  // so identity changes reach AT only through this text. Ref-gated (the
  // first identity after open seeds silently — the takeover opened ON this
  // track) and suppression-held; the jump landing announces once.
  const [announceText, setAnnounceText] = useState("");
  const announcedKey = useRef<string | null>(null);
  useEffect(() => {
    const key = trackIdOf(np);
    if (!np || !key || key === announcedKey.current || announceSuppressed) return;
    const first = announcedKey.current === null;
    announcedKey.current = key;
    if (first) return;
    setAnnounceText(np.artist ? `${np.title} — ${np.artist}` : np.title);
  }, [np, announceSuppressed]);
  // Warm-on-intent (focus.rs): this realm may mount HIDDEN — pre-created
  // when the widget entered expanded — and show seconds later, or never
  // (cooled). The arrival choreography (.room-in, the lyric cascade) is
  // mount-driven, so an unguarded warm mount would play it invisibly and
  // the takeover would SHOW already at rest. The room therefore keys on
  // this phase: "focus-shown" (paired with the focus_shown seed, because a
  // cold open's emit fires before this listener exists) remounts the room
  // at show, replaying the mount-driven arrival exactly as a cold open
  // does. Monotonic pending → warming → arrived; each window is shown at
  // most once (destroy-on-close), so arrived is terminal. A mock realm
  // (plain browser, /?window=focus) is born arrived — no window system.
  const [phase, setPhase] = useState<"pending" | "warming" | "arrived">(
    IN_TAURI ? "pending" : "arrived",
  );
  useEffect(() => {
    if (!IN_TAURI) return;
    const un = onFocusShown(() => {
      // A track change while warming wrote announce text into a hidden live
      // region; the remounted region must not speak it at show — entering
      // the room "opened ON this track" and seeds silently.
      setAnnounceText("");
      setPhase("arrived");
    });
    void commands.focusShown().then((shown) => {
      setPhase((p) => (p === "pending" ? (shown ? "arrived" : "warming") : p));
    });
    return un;
  }, []);
  // The room's queue/history surface — same QueuePanel at room scale, this
  // realm's own open bit (the widget's queueOpen is another window's state).
  // Closed when no session, like the widget (the toggle that opens it is
  // hidden then too).
  const [queueOpen, setQueueOpen] = useState(false);

  // Esc peels one layer: the queue panel first, then the room.
  const queueOpenRef = useRef(queueOpen);
  queueOpenRef.current = queueOpen;
  // The lyric column outlives a queue open by its 120ms view-off fade, then
  // unmounts (see the column below). queueClosedAt marks a close so the
  // remount takes the swap's view-in arrival, not the resolve beat.
  const [lyricsAway, setLyricsAway] = useState(queueOpen);
  const queueClosedAt = useRef<number | null>(null);
  useEffect(() => {
    if (!queueOpen) {
      if (lyricsAway) queueClosedAt.current = performance.now();
      setLyricsAway(false);
      return;
    }
    const t = window.setTimeout(() => setLyricsAway(true), VIEW_OFF_MS);
    return () => window.clearTimeout(t);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [queueOpen]);
  const queueClosedRecently = () =>
    queueClosedAt.current !== null && performance.now() - queueClosedAt.current < 400;
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      if (queueOpenRef.current) setQueueOpen(false);
      else commands.focusClose();
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, []);

  const seekable = !!np?.can_seek;
  const playing = np?.status === "playing";
  // Right-click on a lyric line: fix it by hand (lib/lineFix.ts).
  const [lineMenu, setLineMenu] = useState<{ x: number; y: number; target: LineTarget } | null>(null);
  const closeLineMenu = useCallback(() => setLineMenu(null), []);
  const onContextMenu = (e: React.MouseEvent) => {
    e.preventDefault();
    const row = (e.target as HTMLElement).closest?.("[data-lyric]");
    if (!row || !np || !karaoke || lyrics.status !== "synced" || lyrics.key !== lyricsKeyOf(np)) return;
    const line = lyrics.lines[Number(row.getAttribute("data-lyric"))];
    if (!line || line.end !== undefined || line.words?.[0]?.timing === "phrase" || !hasWordSync(lyrics.lines)) return;
    setLineMenu({ x: e.clientX, y: e.clientY, target: { song: np, line, seekable } });
  };
  const lyricsLive =
    lyrics.status === "synced" && np !== null && lyrics.key === lyricsKeyOf(np);
  // What the state says about THIS track (stale verdicts read as pending) +
  // the verdict-gated hold — the room's seat rule matches the expanded
  // view's: the interlude never moves the surface, only verdicts do.
  const verdict = lyricsVerdictOf(np, lyrics);
  const hold = useSeatHold(np, verdict);
  const nothing = !np || np.player === "none";
  useEffect(() => {
    if (nothing) setQueueOpen(false);
  }, [nothing]);

  // The arrival cascade is earned ONCE per takeover: the first lyrics mount
  // after open plays it (the user summoned the room and waited on window
  // creation — or waited on the fetch); later remounts (track changes) swap
  // plain per the continuity rule.
  const entranceSpent = useRef(false);
  const entrance = lyricsLive && !entranceSpent.current;
  useEffect(() => {
    // Queue-gated spend: the panel doesn't mount while the queue owns the
    // column, and a resolve behind it must not burn the cascade unseen —
    // the user's first actual sighting (queue close) earns it instead.
    // Arrival-gated too: lyrics resolving into a WARMED (hidden) realm must
    // not burn it either — the show's remount replays the cascade, and this
    // spend fires on the first visible commit, like a cold open's.
    if (phase === "arrived" && lyricsLive && !queueOpen) entranceSpent.current = true;
  }, [phase, lyricsLive, queueOpen]);

  const caption = lyricsLive
    ? null
    : verdict === "pending"
      ? "Finding lyrics…"
      : verdict === "offline"
        ? "Lyrics unavailable — offline"
        : np && np.player !== "none"
          ? "No synced lyrics"
          : null;

  // The miss caption answers once, then leaves (the expanded view's rule) —
  // the timer restarts per track and per verdict flip so a pending→none
  // resolve gets its full read window.
  const trackKey = lyricsKeyOf(np);
  const [captionExpired, setCaptionExpired] = useState(false);
  useEffect(() => {
    setCaptionExpired(false);
    // Both terminal non-synced states expire (the expanded view's gate,
    // App.tsx — this room's own rule comment claims to keep in step): the
    // offline caption used to sit under the metadata forever.
    if (verdict !== "none" && verdict !== "offline") return;
    const t = window.setTimeout(() => setCaptionExpired(true), NO_LYRICS_CAPTION_MS);
    return () => window.clearTimeout(t);
  }, [verdict, trackKey]);

  // The room's held seat: while the verdict is pending the composition holds
  // — a held split keeps the identity column + a quiet lyric column (the
  // per-track key still crossfades old split → new split, fast and plain)
  // instead of collapsing to the centered fallback and re-splitting a few
  // frames later. Initial false: a takeover opened mid-fetch starts centered,
  // preserving the once-per-takeover arrival.
  const splitRef = useRef(false);
  const split = queueOpen || (hold ? splitRef.current : lyricsLive);
  useEffect(() => {
    splitRef.current = split;
  });

  const swapTiming = {
    duration: reducedMotion ? 0 : DUR[3] / 1000,
    ease: [...EASE.out] as [number, number, number, number],
  };

  // The seat's track-change slide: only a split→split key change (a skip
  // while lyrics hold the room) drifts directionally — split⇄centered swaps
  // are COMPOSITION changes (a verdict, the queue), not skips, and keep the
  // plain opacity crossfade (dx 0). Computed per render so the entering
  // seat's variants and the exiting seat's `custom` both see the change.
  // split seats key on the settled EPOCH, not the raw track key — raw-key
  // flaps (GSMTC piecemeal fields) update the seat's content in place
  // instead of remounting it mid-slide.
  const seatKey = split ? `split:${slideEpoch}` : "centered";
  const prevSeatKey = useRef(seatKey);
  const seatDx =
    seatKey !== prevSeatKey.current &&
    seatKey.startsWith("split:") &&
    prevSeatKey.current.startsWith("split:") &&
    !announceSuppressed
      ? trackDir * SLIDE_PX.room
      : 0;
  useEffect(() => {
    prevSeatKey.current = seatKey;
  });
  // Track-change slides run two rungs faster (90/90 after the 2026-07-24
  // spam cut — App.tsx carries the reasoning) than the composition swaps,
  // which keep their pre-slide 200/140 feel: a skip is a thing you do
  // repeatedly, a composition change isn't. The dx-conditional transitions
  // below are what split them.
  const slideEase = [...EASE.out] as [number, number, number, number];
  const slideInT = { duration: reducedMotion ? 0 : DUR[1] / 1000, ease: slideEase };
  const slideOutT = { duration: reducedMotion ? 0 : DUR[1] / 1000, ease: slideEase };
  const compositionOutT = { duration: reducedMotion ? 0 : DUR[2] / 1000, ease: slideEase };
  // Transform strings, not `x`: compositor-run (lib/tokens.ts slideX).
  const seatVariants = {
    enter: (dx: number) => ({ opacity: 0, transform: slideX(dx) }),
    center: (dx: number) => ({
      opacity: 1,
      transform: slideX(0),
      transitionEnd: SLIDE_REST,
      transition: dx !== 0 ? slideInT : swapTiming,
    }),
    exit: (dx: number) => ({
      opacity: 0,
      transform: slideX(-dx),
      pointerEvents: "none" as const,
      transition: dx !== 0 ? slideOutT : compositionOutT,
    }),
  };

  // One IPC round trip of blank while the shown-or-warming answer is in
  // flight — the same bg-surface the pre-React window shows, so a COLD open
  // never flashes one un-choreographed frame of the room before the arrival
  // fade plays. Every hook above still runs, so the seeds (now-playing,
  // lyrics, art) are already warming behind it.
  if (phase === "pending") {
    return <div className="h-screen w-screen bg-surface" />;
  }

  return (
    // Opaque room, one 200ms opacity arrival for the whole surface — chrome
    // gets no theater; the lyrics cascade and the hero's own bloom are the
    // arrival's only choreography. Keyed on the arrival phase: a warmed
    // realm remounts the whole room at show ("focus-shown" → arrived), so
    // the mount-driven arrival plays exactly when the user first sees it.
    //
    // --art / --stack-top: the room's two layout constants, defined ONCE
    // here (every band derives from them — the identity seat, the lyric
    // box's edges, the horizon's centering). --art = the album's size:
    // 560px design size, 46vh so the square art leaves room on normal
    // monitors, 100vh-660px as the short-monitor guard, 40vw-390px as the
    // narrow-width guard (the identity column must end left of the
    // centered 780px horizon: 10vw + art ≤ (100vw-780)/2 → art ≤ 40vw-390
    // — width-correct at every vw; the earlier 50vw-582 form baked 10% of
    // exactly 1920 in as a 192px constant, breaking the invariant off-1920.
    // The metadata riding into the horizon's ROW is accepted per Thien's
    // Figma pass). --stack-top centers the identity STACK (art + 146px of
    // metadata) on the window's vertical midpoint (Thien's Figma verdict,
    // 2026-07-14: it lifts the art to meet the lyric cluster). Known,
    // accepted skew: the 146px metadata constant predates the DeviceTag
    // row (PR #109) — a remote-device session rides ~10px low.
    // --horizon-mb: the horizon's bottom margin, factored out so the
    // no-lyrics cluster can anchor off the SAME geometry (see its seat).
    <div
      key={phase}
      onContextMenu={onContextMenu}
      className="group/focus room-in relative isolate flex h-screen w-screen flex-col overflow-hidden bg-surface text-fg [--art:min(560px,46vh,100vh_-_660px,40vw_-_390px)] [--stack-top:calc(50vh_-_var(--art)/2_-_73px)] [--horizon-mb:calc((93vh_-_212px_-_var(--stack-top)_-_var(--art))/2)]"
    >
      {/* The cover-colored soundfield behind everything (Soundfield.tsx).
          It reads the same GSMTC cover as the accent. -z-10 inside this
          isolate root paints it over the room's bg-surface (still the
          fallback and the light theme's fill) and under every band. */}
      <Soundfield artUrl={artUrl} />
      {/* Corner exit: hover-revealed + the has-[:focus-visible] keyboard
          reveal (the widget's contract). The contract-bracket verb, going
          home. */}
      <div className="pointer-events-none absolute right-4 top-4 z-20 flex items-center gap-1 opacity-0 transition-opacity duration-2 ease-out-tk group-hover/focus:pointer-events-auto group-hover/focus:opacity-100 has-[:focus-visible]:pointer-events-auto has-[:focus-visible]:opacity-100 has-[[aria-expanded=true]]:pointer-events-auto has-[[aria-expanded=true]]:opacity-100">
        {/* Queue toggle hides with no session (the widget's rule — there is
            no queue surface to open over the resting pulse). */}
        {!nothing && (
          <button
            type="button"
            aria-label={queueOpen ? "Close queue" : "Open queue"}
            title={queueOpen ? "Close queue" : "Open queue"}
            aria-pressed={queueOpen}
            onClick={() => setQueueOpen((o) => !o)}
            className={`grid h-8 w-8 place-items-center rounded-md text-fg [transition:background-color_140ms_var(--ease-out-tk),scale_90ms_var(--ease-out-tk)] hover:bg-fg/10 active:scale-95 ${
              queueOpen ? "bg-fg/10" : ""
            }`}
          >
            <MorphIcon name="queue" size={15} dur={DUR[3]} ease={EASE.inOut} />
          </button>
        )}
        <button
          type="button"
          aria-label="Leave focus (Esc)"
          title="Leave focus (Esc)"
          onClick={() => commands.focusClose()}
          className="grid h-8 w-8 place-items-center rounded-md text-fg [transition:background-color_140ms_var(--ease-out-tk),scale_90ms_var(--ease-out-tk)] hover:bg-fg/10 active:scale-95"
        >
          <MorphIcon name="contract" size={15} dur={DUR[3]} ease={EASE.inOut} />
        </button>
      </div>

      {/* The AT announcement region — outside the upper-room swap (like the
          horizon) so track changes never remount it; sr-only, content set
          only on a real, unsuppressed identity change. */}
      <span className="sr-only" aria-live="polite">
        {announceText}
      </span>

      {/* Original lyric-column corner: right edge at 90vw, 4px above its
          11vh top. Keep it outside the content swap so queue keeps this seat.
          Session owns the mount so lyric fetches cannot dismiss an open library.
          Reveal over the lyrics/queue content as well as the trigger so the
          original seat is discoverable without exposing it over the whole room. */}
      {!nothing && (
        <div className="group/sync-trigger absolute right-[10%] top-[calc(11vh-32px)] z-30">
          <div className="pointer-events-none opacity-0 transition-opacity duration-2 ease-out-tk group-hover/sync-trigger:pointer-events-auto group-hover/sync-trigger:opacity-100 group-has-[[data-focus-content]:hover]/focus:pointer-events-auto group-has-[[data-focus-content]:hover]/focus:opacity-100 group-has-[[data-focus-content]_:focus-visible]/focus:pointer-events-auto group-has-[[data-focus-content]_:focus-visible]/focus:opacity-100 has-[:focus-visible]:pointer-events-auto has-[:focus-visible]:opacity-100 has-[[aria-expanded=true]]:pointer-events-auto has-[[aria-expanded=true]]:opacity-100">
            <LyricSyncStatus np={np} saved={lyrics.status === "synced" && lyrics.key === lyricsKeyOf(np) && lyrics.lines.some(l => l.words?.some(w => w.timing !== "phrase"))} lines={lyrics.status === "synced" && lyrics.key === lyricsKeyOf(np) ? lyricLineCount(lyrics.lines) : 0} />
          </div>
        </div>
      )}
      {nothing ? (
        <div className="grid h-full w-full place-items-center">
          <span className="resting-pulse block h-2 w-2 rounded-full bg-muted" aria-hidden />
        </div>
      ) : (
        <>
          {/* THE UPPER ROOM — the only region that swaps (one stack, two
              seats). Crossfade by opacity; the art never slides. Seats are
              keyed per track (split) / per view (centered): a held split
              rides the fetch interlude (see `split` above — the seat no
              longer collapses to centered while the verdict is pending), so
              a track change crossfades old split → new split via the
              per-track key, fast and plain, and the fast-resolve path can't
              have AnimatePresence recycle the exiting seat.
              An OPEN QUEUE also forces the split composition: the queue
              surface lives in the lyric column's seat (below), so the
              identity stack must hold the left seat even with no lyrics —
              keyed on the settled slide EPOCH (one bump per perceived
              change), which stays honest when the seat is queue- or
              hold-forced through the fetch interlude. */}
          <div className="relative min-h-0 flex-1">
            <AnimatePresence initial={false} custom={seatDx}>
              {split ? (
                <motion.div
                  key={seatKey}
                  custom={seatDx}
                  variants={seatVariants}
                  initial="enter"
                  animate="center"
                  exit="exit"
                  transition={swapTiming}
                  className="absolute inset-0 flex items-stretch gap-[7%] px-[10%]"
                >
                  {/* Seated on the root's --stack-top (see the root div's
                      comment for the full layout-constant story). */}
                  <div className="flex min-h-0 shrink-0 flex-col pt-(--stack-top)">
                    <IdentityStack
                      np={np}
                      artUrl={coverUrl}
                      caption={caption}
                      captionExpired={captionExpired}
                      centered={false}
                      device={remoteDevice}
                      art={false}
                    />
                  </div>
                  {/* The lyric column fills the room's right side, from the
                      top of the window down to the horizon (inset so the
                      fades finish clear of both), and fades out at
                      both edges (LyricsPanel SCALE.focus.mask). It used to
                      end on the art's bottom line (2026-07-14), which left
                      the lines in a short window over a dead band; Thien
                      asked for it to fill the side (2026-11-06). */}
                  <div data-focus-content className="flex min-h-0 min-w-0 flex-1 flex-col pb-[3vh] pt-[5vh]">
                    {/* Unmounted while the queue owns the column (not just
                        covered): the queue box is art-width, narrower than
                        this column, so live lyric lines would peek out past
                        its right edge — and a first-lyrics resolve behind
                        the cover would burn the once-per-takeover cascade
                        unseen (its spend is queue-gated below to match).
                        The unmount waits out the column's 120ms view-off
                        fade (lyricsAway), so opening the queue swaps like
                        expanded's layers instead of the lines blinking out.
                        Closing the queue mounts lyrics fresh (view-in); the
                        panel re-anchors itself. */}
                    {lyricsLive && !lyricsAway && (
                      <div
                        className={`flex min-h-0 min-w-0 flex-1 flex-col ${queueOpen ? "view-off" : "view-on"}`}
                      >
                      <LyricArrival entrance={entrance} afterQueue={queueClosedRecently()}>
                        <LyricsPanel
                          // A warmed room is hidden and remounts at show
                          // (the room is keyed on phase), so its letters would rise
                          // every frame for nobody while the widget sings
                          // the same song: plain lines until it arrives.
                          karaoke={karaoke && phase === "arrived"}
                          lines={lyrics.lines}
                          seekable={seekable}
                          leadMs={VOCAL_LEAD_MS[np.player]}
                          entrance={entrance}
                          scale="focus"
                          credits={credits}
                          durationMs={np.duration_ms}
                        />
                      </LyricArrival>
                      </div>
                    )}
                  </div>
                </motion.div>
              ) : (
                <motion.div
                  key={seatKey}
                  custom={seatDx}
                  variants={seatVariants}
                  initial="enter"
                  animate="center"
                  exit="exit"
                  transition={swapTiming}
                  className="absolute inset-0 flex items-end justify-center"
                >
                  {/* No-lyrics fallback: the identity stack is BOTTOM-anchored
                      to the horizon's top with a margin that seats the ARTIST
                      line equidistant from the wave and the console — not
                      pinned to --stack-top like the split view (that centers
                      the ART on the window midline, hanging the metadata +
                      caption ~146px below it, head-on into the horizon's band;
                      in split the metadata is far-left and the horizon
                      centered, so they clear — the collision is centered-only,
                      Thien's live catch 2026-07-17).

                      The seat anchors off the SAME geometry the horizon uses
                      (--horizon-mb): items-end pins the stack bottom to the
                      horizon top, and mb pushes it up by (--horizon-mb + 1vh),
                      mirroring the console's distance below the wave — then
                      MINUS the caption slot (mt-1 4px + h-7 28px = 32px) so
                      that reserved, usually-empty "No synced lyrics" line
                      drops out of the reckoning and the visible ARTIST line
                      lands on center — measured 139/141 @1080, 175/176 @1440
                      (Thien: "the wave's a bit low — the No synced lyrics
                      text"). The loading⇄synced crossfade already slides the
                      art center→left, so this rides the same opacity
                      crossfade, not a new "art slides" break. */}
                  <div className="mb-[calc(var(--horizon-mb)_+_1vh_-_32px)]">
                    <IdentityStack
                      np={np}
                      artUrl={coverUrl}
                      caption={caption}
                      captionExpired={captionExpired}
                      centered
                      device={remoteDevice}
                      dx={announceSuppressed ? 0 : trackDir * SLIDE_PX.content}
                    />
                  </div>
                </motion.div>
              )}
            </AnimatePresence>
            {/* The split room's cover, out of the seat: a skip slides the
                seat (title, artist, lyrics) while the cover holds still and
                fades to the new art when it lands, as the widget's cover
                does. Inside the seat it slid in still showing the old
                cover (the new one lands a beat after the title) and then
                swapped in place, which read as the slide getting stuck
                (Thien, 2026-12-12). Same box as the seat's empty cover
                slot; it fades with the seat on a composition change. */}
            <AnimatePresence initial={false}>
              {split && (
                <motion.div
                  key="split-cover"
                  aria-hidden
                  initial={{ opacity: 0 }}
                  animate={{ opacity: 1, transition: swapTiming }}
                  exit={{ opacity: 0, transition: compositionOutT }}
                  className="pointer-events-none absolute inset-0 flex items-stretch gap-[7%] px-[10%]"
                >
                  <div className="flex shrink-0 flex-col pt-(--stack-top)">
                    <div className="w-(--art)">
                      <FocusArt url={coverUrl} />
                    </div>
                  </div>
                </motion.div>
              )}
            </AnimatePresence>
          </div>

          {/* THE QUEUE — the room's setlist, seated AT THE LYRIC COLUMN'S
              LEFT EDGE (same px/gap flex row + --art spacer, same 11vh
              ladder top, same bottom on the art's bottom line). Identity
              holds the left seat (queue-forced split above). This is NOT
              the widget popover scaled up: max-w-[40rem] is a reading
              measure, independent of --art (art shrinks on short monitors;
              a setlist shouldn't) and independent of the lyric column's
              leftover width (full-column rows read as a sparse table —
              Thien, 2026-09-01). Void to the right is the room breathing,
              same as lyrics fading out. Opacity-only
              crossfade (in 200 / out 140, visibility deferred), inert when
              hidden, always MOUNTED so scroll + the history feed survive
              the toggle. No fill of its own since the soundfield
              (2026-12-10): an opaque box read as a slab over the field, and
              the lyrics it used to cover have unmounted by the time it's
              fully in (the view swap's 120ms out / 40ms-delayed in). */}
          <div className="pointer-events-none absolute inset-0 z-20 flex items-stretch gap-[7%] px-[10%]">
            <div className="w-(--art) shrink-0" />
            <div
              data-focus-content
              inert={!queueOpen}
              className={`pointer-events-auto mt-[11vh] flex h-[calc(var(--stack-top)_+_var(--art)_-_11vh)] min-w-0 max-w-[40rem] flex-1 flex-col ${
                queueOpen ? "view-on" : "view-off"
              }`}
            >
              <QueuePanel np={np} connected={spotify.connected} open={queueOpen} scale="room" />
            </div>
          </div>

          {/* THE HORIZON — the room's one living reactive surface, OUTSIDE
              the swap (never remounts, so it survives every track change
              and rides straight through it — the pill is hidden behind
              this takeover, so the horizon is the only now-playing pulse on
              screen). RESIZED 2026-07-14 (Thien's live verdict): the 1170px
              band matched the progress bar's width and read as a second
              timeline — now a 780×100 nineteen-capsule instrument (⅔ the
              console's width), clearly narrower than the console. Seated
              EQUIDISTANT between the lyric box's bottom edge (= the art's
              bottom line, --stack-top + --art) and the console's top
              (93vh − 92px: 92 = progress row 20 + mt-4 16 + transport 56;
              keep in sync with the console's classes). In this flex
              column only the bottom margin positions the box — the flex-1
              region above absorbs the rest — so mb = half the free space
              (Thien, 2026-07-14: "even" gaps both sides). */}
          <div className="mb-(--horizon-mb) flex shrink-0 items-center justify-center">
            <Waveform size="room" playing={np?.status === "playing"} />
          </div>

          {/* THE CONSOLE — persistent (a summoned takeover shows its
              required controls; the P3/P4 lesson is binding). Fixed below
              the horizon, so a view crossfade never moves it. */}
          <div className="mx-auto w-[1170px] max-w-[92vw] shrink-0 pb-[6vh] pt-[1vh]">
            <ProgressBar np={np} size="lg" />
            <div className="mt-4 flex items-center justify-center">
              <Transport np={np} seekable={seekable} playing={playing} room />
            </div>
          </div>
        </>
      )}
      {lineMenu && <LineMenu at={lineMenu} target={lineMenu.target} onClose={closeLineMenu} />}
    </div>
  );
}
