/*
 * The cover-colored backgrounds (lib/soundfield.ts has the looks and the
 * reasoning): Focus mode's room, and the widget's tinted surface in every size
 * (given a `box`, the shell's place in the window). This component turns a
 * cover into one still image and hangs it behind the room or the shell:
 *
 * - Painted once per cover on a canvas that never enters the page, then
 *   handed over as an image. Not a live canvas behind the room: a canvas is
 *   its own GPU layer, and every line of text over it would be split into a
 *   transparent layer and lose ClearType (index.css .text-plane). As a plain
 *   background it paints into the room's own opaque layer.
 * - The lyric column sits on an opaque text plane (for ClearType) that
 *   would hide the field, so it paints copies of it (<FieldCopies />,
 *   placed by lib/fieldAlign.ts), and so do its edge fades.
 * - Every copy, the room's own two included, shows one of two image slots
 *   and reads that slot's on/off and stacking order from CSS variables on
 *   <html> (index.css .sf-copy). A new cover fills the idle slot and turns it on;
 *   all copies cross-fade in the same style pass, so the plane never shows
 *   as a box mid-swap. The old slot is cleared after.
 * - Nothing paints while the window is hidden (a warm focus window mounts
 *   hidden; lib/windowShown.ts, since a hidden Tauri page can't tell). A
 *   change behind a hidden window paints on the next show.
 * - A resize, a theme flip or "True black" repaints in place, no fade.
 * - The light theme gets no field: its ink is dark, and the field is dark.
 */
import { useEffect, useLayoutEffect, useRef, useSyncExternalStore, type RefObject } from "react";
import { alignToWindow, type WindowAlign } from "./lib/fieldAlign";
import { extractAccent } from "./lib/palette";
import { focusLayout, paintField, paintWash, parseRgb, WASH_LOOK, type Box, type Rgb } from "./lib/soundfield";
import { isWindowShown, onWindowShown } from "./lib/windowShown";
import { DUR } from "./lib/tokens";

/** The cross-fade between two covers' fields (index.css .sf-copy runs it
 * at --transition-duration-4; this is when the old slot may be cleared). */
const FADE_MS = DUR[4];
/** A first paint this soon after mount rides the room's own 200ms arrival
 * instead of fading in on top of it. */
const ARRIVAL_MS = 150;
const MAX_DPR = 2;

function readSurface(): Rgb {
  const raw = getComputedStyle(document.documentElement).getPropertyValue("--surface").trim();
  const p = raw.split(/\s+/).map(Number);
  return p.length === 3 && p.every(Number.isFinite) ? [p[0], p[1], p[2]] : [20, 18, 16];
}

const isLight = ([r, g, b]: Rgb) => (r + g + b) / 3 > 128;

/** Decode a cover (null if it can't be read). */
async function loadCover(url: string): Promise<HTMLImageElement | null> {
  const img = new Image();
  img.src = url;
  try {
    await img.decode();
    return img.naturalWidth > 0 ? img : null;
  } catch {
    return null;
  }
}

/** Paint a field and return it as a decoded object URL (null on failure). */
async function fieldImage(cover: HTMLImageElement, surface: Rgb, w: number, h: number): Promise<string | null> {
  const dpr = Math.min(window.devicePixelRatio || 1, MAX_DPR);
  const c = document.createElement("canvas");
  c.width = Math.max(1, Math.round(w * dpr));
  c.height = Math.max(1, Math.round(h * dpr));
  const ctx = c.getContext("2d", { alpha: false });
  if (!ctx) return null;
  paintField(ctx, focusLayout(w, h), cover, surface, dpr);
  return encode(c);
}

/** A painted canvas as a decoded object URL (null on failure). JPEG: the
 * grain makes a PNG several MB and slow to encode, and WebP encodes no
 * faster. toBlob encodes in the page's idle time, so it never holds up a
 * frame; the field just lands a beat after the cover. */
async function encode(c: HTMLCanvasElement): Promise<string | null> {
  const blob = await new Promise<Blob | null>((r) => c.toBlob(r, "image/jpeg", 0.9));
  c.width = 0;
  c.height = 0;
  if (!blob) return null;
  const url = URL.createObjectURL(blob);
  // Decode before it's shown, so the swap never shows a blank frame.
  const img = new Image();
  img.src = url;
  try {
    await img.decode();
  } catch {
    URL.revokeObjectURL(url);
    return null;
  }
  return url;
}

/** Paint the widget's background for the whole window and return it as a
 * decoded object URL (null on failure). */
async function washImage(
  cover: HTMLImageElement,
  accent: Rgb | null,
  surface: Rgb,
  w: number,
  h: number,
  box: Box,
): Promise<string | null> {
  const dpr = Math.min(window.devicePixelRatio || 1, MAX_DPR);
  const c = document.createElement("canvas");
  c.width = Math.max(1, Math.round(w * dpr));
  c.height = Math.max(1, Math.round(h * dpr));
  const ctx = c.getContext("2d", { alpha: false });
  if (!ctx) return null;
  paintWash(ctx, w, h, box, cover, accent, surface, dpr);
  return encode(c);
}

/** Keep `ref`'s window position published for the copies inside it
 * (lib/fieldAlign.ts), and follow it frame by frame for a moment whenever
 * `followKey` changes (the widget's shell gliding to a new mode or corner). */
function useWindowAlign(ref: RefObject<HTMLElement | null>, followKey: string | undefined): void {
  const align = useRef<WindowAlign | null>(null);
  useLayoutEffect(() => {
    if (!ref.current) return;
    const a = alignToWindow(ref.current);
    align.current = a;
    return () => {
      a.stop();
      align.current = null;
    };
  }, [ref]);
  useLayoutEffect(() => {
    align.current?.follow(FOLLOW_MS);
  }, [followKey]);
}
/** The widget shell's mode glide is 200ms; a corner change rides the same. */
const FOLLOW_MS = 500;

/** A field layer for any element the shell's own copy can't show through
 * (the pill's hover scrim): fills its parent, under its content. */
export function FieldLayer({ followKey }: { followKey?: string }) {
  const ref = useRef<HTMLDivElement>(null);
  useWindowAlign(ref, followKey);
  return (
    <div ref={ref} aria-hidden className="pointer-events-none absolute inset-0 -z-10 isolate overflow-hidden">
      <FieldCopies />
    </div>
  );
}

/** The two slots' current images, shared by every FieldCopies. */
let slots: readonly [string | null, string | null] = [null, null];
const slotSubs = new Set<() => void>();
function setSlot(i: number, url: string | null): void {
  slots = i === 0 ? [url, slots[1]] : [slots[0], url];
  for (const cb of slotSubs) cb();
}
function subscribeSlots(cb: () => void): () => void {
  slotSubs.add(cb);
  return () => {
    slotSubs.delete(cb);
  };
}
const getSlots = () => slots;

/** The two image slots, for a surface that must show the field through an
 * opaque backing (the lyric plane and its edge fades), and for the room.
 *
 * Images, not CSS backgrounds, for `decoding="sync"`: the lyric plane is
 * built fresh on every skip, and Chromium's compositor decodes a big
 * background image on its own time and paints the layer without it until
 * then. On Thien's PC that left the plane a flat dark box behind the new
 * lyrics on every song change (2026-12-11). A sync image is decoded as the
 * layer is drawn, so it never shows without its picture. */
export function FieldCopies() {
  const [a, b] = useSyncExternalStore(subscribeSlots, getSlots, getSlots);
  return (
    <>
      {a && <img aria-hidden alt="" draggable={false} decoding="sync" className="sf-copy" data-sf="0" src={a} />}
      {b && <img aria-hidden alt="" draggable={false} decoding="sync" className="sf-copy" data-sf="1" src={b} />}
    </>
  );
}

/** `box`: the widget's wash for a shell at that box in the window; leave it
 * out for the Focus room's field. `followKey` changes when the element
 * holding this starts to move (the widget's mode or corner). */
export function Soundfield({
  artUrl,
  box,
  followKey,
}: {
  artUrl: string | null;
  box?: Box;
  followKey?: string;
}) {
  const setArt = useRef<(url: string | null) => void>(() => {});
  const repaint = useRef<() => void>(() => {});
  const wrap = useRef<HTMLDivElement>(null);
  const boxRef = useRef(box);
  boxRef.current = box;
  useWindowAlign(wrap, followKey);

  useEffect(() => {
    const el = wrap.current;
    if (!el) return;
    const root = document.documentElement;
    const urls: (string | null)[] = [null, null];
    const mountedAt = performance.now();
    let front = -1;
    let cover: HTMLImageElement | null = null;
    /** The song's accent (lib/palette.ts, the same one artAccent.ts sets on
     * --accent), for the widget's two-tone gradient. */
    let accent: Rgb | null = null;
    let dirty = false;
    let fadeTimer = 0;
    let resizeTimer = 0;
    let instantFrame = 0;
    let job = 0;

    const setImage = (i: number, url: string | null) => {
      const old = urls[i];
      urls[i] = url;
      setSlot(i, url);
      if (old && old !== url) URL.revokeObjectURL(old);
    };
    const setOn = (i: number, on: boolean) => root.style.setProperty(`--sf${i}-on`, on ? "1" : "0");
    /** Apply the next variable changes with no transition (index.css). */
    const instant = () => {
      root.setAttribute("data-sf-instant", "");
      cancelAnimationFrame(instantFrame);
      instantFrame = requestAnimationFrame(() => {
        instantFrame = requestAnimationFrame(() => root.removeAttribute("data-sf-instant"));
      });
    };

    const show = (url: string, swap: boolean) => {
      window.clearTimeout(fadeTimer);
      root.setAttribute("data-soundfield", "");
      if (front >= 0 && !swap) {
        // In place: same slot, new pixels.
        setImage(front, url);
        return;
      }
      const prev = front;
      const next = prev < 0 ? 0 : 1 - prev;
      front = next;
      if (prev < 0 && performance.now() - mountedAt <= ARRIVAL_MS) instant();
      setImage(next, url);
      root.style.setProperty(`--sf${next}-z`, "-1");
      root.style.setProperty(`--sf${1 - next}-z`, "-2");
      setOn(next, true);
      if (prev < 0) return;
      fadeTimer = window.setTimeout(() => {
        setOn(prev, false);
        setImage(prev, null);
      }, FADE_MS + 40);
    };

    const hide = () => {
      job++;
      if (front < 0) return;
      window.clearTimeout(fadeTimer);
      front = -1;
      setOn(0, false);
      setOn(1, false);
      fadeTimer = window.setTimeout(() => {
        setImage(0, null);
        setImage(1, null);
        root.removeAttribute("data-soundfield");
      }, FADE_MS + 40);
    };

    /** `swap`: a new cover (cross-fade); otherwise repaint in place. */
    const render = (swap: boolean) => {
      if (!isWindowShown()) {
        dirty = true;
        return;
      }
      dirty = false;
      const surface = readSurface();
      if (!cover || isLight(surface)) {
        hide();
        return;
      }
      const token = ++job;
      const washBox = boxRef.current;
      const painted = washBox
        ? washImage(cover, accent, surface, window.innerWidth, window.innerHeight, washBox)
        : fieldImage(cover, surface, el.clientWidth, el.clientHeight);
      void painted.then((url) => {
        if (token !== job) {
          if (url) URL.revokeObjectURL(url);
          return;
        }
        if (url) show(url, swap || front < 0);
        else hide();
      });
    };

    let artToken = 0;
    setArt.current = (url) => {
      const token = ++artToken;
      if (!url) {
        cover = null;
        accent = null;
        render(true);
        return;
      }
      // Only the widget's gradient and tint need the accent.
      const wantAccent = boxRef.current !== undefined && WASH_LOOK !== "bleed";
      void Promise.all([loadCover(url), wantAccent ? extractAccent(url) : null]).then(([img, rgb]) => {
        if (token !== artToken) return;
        cover = img;
        accent = parseRgb(rgb);
        render(true);
      });
    };

    repaint.current = () => render(true);
    const offShown = onWindowShown(() => {
      if (isWindowShown() && dirty) render(false);
    });
    // Observing reports the current size once; only a real change repaints.
    let size = `${el.clientWidth}x${el.clientHeight}`;
    const ro = new ResizeObserver(() => {
      // The widget's wash is painted for the window, which never resizes;
      // its shell gliding between modes repaints through `box` instead.
      if (boxRef.current) return;
      const next = `${el.clientWidth}x${el.clientHeight}`;
      if (next === size) return;
      size = next;
      window.clearTimeout(resizeTimer);
      resizeTimer = window.setTimeout(() => render(false), 120);
    });
    ro.observe(el);
    // Theme and "True black" both live on <html> attributes and re-point
    // --surface, which the field's base and shading are mixed from.
    const mo = new MutationObserver(() => render(false));
    mo.observe(root, { attributes: true, attributeFilter: ["data-theme", "data-true-black"] });

    return () => {
      job++;
      artToken++;
      setArt.current = () => {};
      repaint.current = () => {};
      offShown();
      ro.disconnect();
      mo.disconnect();
      window.clearTimeout(fadeTimer);
      window.clearTimeout(resizeTimer);
      cancelAnimationFrame(instantFrame);
      setImage(0, null);
      setImage(1, null);
      for (const k of ["--sf0-on", "--sf1-on", "--sf0-z", "--sf1-z"]) root.style.removeProperty(k);
      root.removeAttribute("data-soundfield");
      root.removeAttribute("data-sf-instant");
    };
  }, []);

  useEffect(() => {
    setArt.current(artUrl);
  }, [artUrl]);

  // A new mode or corner moves the cover's center: cross-fade to it.
  const boxKey = box ? `${box.x},${box.y},${box.w},${box.h}` : "";
  const firstBox = useRef(true);
  useEffect(() => {
    if (firstBox.current) {
      firstBox.current = false;
      return;
    }
    repaint.current();
  }, [boxKey]);

  return (
    <div ref={wrap} aria-hidden className="pointer-events-none absolute inset-0 -z-10 isolate">
      <FieldCopies />
    </div>
  );
}
