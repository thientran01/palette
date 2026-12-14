/*
 * Focus mode's album-art background (lib/soundfield.ts has the look and
 * the reasoning). This component turns a cover into one still image and
 * hangs it behind the room:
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
import { useEffect, useRef, useSyncExternalStore } from "react";
import { focusLayout, paintField, type Rgb } from "./lib/soundfield";
import { isWindowShown, onWindowShown } from "./lib/windowShown";
import { DUR } from "./lib/tokens";

/** The cross-fade between two covers' fields (index.css .sf-copy runs it
 * at --transition-duration-5; this is when the old slot may be cleared). */
const FADE_MS = DUR[5];
/** A first paint this soon after mount rides the room's own 200ms arrival
 * instead of fading in on top of it. */
const ARRIVAL_MS = 150;
const MAX_DPR = 2;
/** How long the field holds the last cover when the cover goes missing.
 * On a skip the cover is briefly unknown (the new song's art is still being
 * read), and fading the field out then meant the lyric plane, rebuilt for
 * the new song at that moment, mounted its copies already at "off" while
 * the room's own copies were still fading: a flat dark box behind the new
 * lyrics on every song change (Thien, 2026-12-11). Holding the old field
 * until the new cover arrives cross-fades straight from one to the other;
 * a song with truly no cover fades out after this. */
const NO_ART_HOLD_MS = 6000;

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
  // JPEG: the grain makes a PNG several MB and slow to encode, and WebP
  // encodes no faster. toBlob encodes in the page's idle time, so it never
  // holds up a frame; the field just lands a beat after the cover.
  const blob = await new Promise<Blob | null>((r) => c.toBlob(r, "image/jpeg", 0.9));
  c.width = 0;
  c.height = 0;
  if (!blob) return null;
  // A blob: URL, which the app's Content-Security-Policy (tauri.conf.json
  // img-src) has to allow. The dev build is served by Vite with no policy,
  // so a missing blob: only shows in a release: 1.0.18 shipped with the
  // room plain because of it.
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

export function Soundfield({ artUrl }: { artUrl: string | null }) {
  const setArt = useRef<(url: string | null) => void>(() => {});
  const wrap = useRef<HTMLDivElement>(null);

  useEffect(() => {
    const el = wrap.current;
    if (!el) return;
    const root = document.documentElement;
    const urls: (string | null)[] = [null, null];
    const mountedAt = performance.now();
    let front = -1;
    let cover: HTMLImageElement | null = null;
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

    let flipFrame = 0;
    /** A slot is waiting to turn on (`front` names it, still off). */
    let flipping = false;
    const show = (url: string, swap: boolean) => {
      window.clearTimeout(fadeTimer);
      cancelAnimationFrame(flipFrame);
      if (flipping) {
        // The last cover never got to fade in: the one still showing is
        // the other slot, so that's the one to fade from.
        flipping = false;
        front = 1 - front;
      }
      root.setAttribute("data-soundfield", "");
      if (front >= 0 && !swap) {
        // In place: same slot, new pixels.
        setImage(front, url);
        return;
      }
      const prev = front;
      const next = prev < 0 ? 0 : 1 - prev;
      front = next;
      if (prev < 0 && performance.now() - mountedAt <= ARRIVAL_MS) {
        // Rides the room's own arrival: no fade of its own.
        instant();
        setImage(next, url);
        root.style.setProperty(`--sf${next}-z`, "-1");
        root.style.setProperty(`--sf${1 - next}-z`, "-2");
        setOn(next, true);
        return;
      }
      // The incoming slot starts off and on top (a quick second skip can
      // find it still on with an older cover: drop it without a fade, which
      // only uncovers the current one). Its <img> copies mount with the new
      // picture at opacity 0, and only after a frame has drawn them there
      // does the slot turn on, so every copy runs the cross-fade. Turning it
      // on in the same pass as the picture arrived mounted the copies
      // straight at 1: the cover swap blinked (Thien, 2026-12-12).
      if (urls[next]) instant();
      setOn(next, false);
      setImage(next, url);
      root.style.setProperty(`--sf${next}-z`, "-1");
      root.style.setProperty(`--sf${1 - next}-z`, "-2");
      flipping = true;
      flipFrame = requestAnimationFrame(() => {
        flipFrame = requestAnimationFrame(() => {
          flipping = false;
          root.removeAttribute("data-sf-instant");
          setOn(next, true);
          if (prev < 0) return;
          fadeTimer = window.setTimeout(() => {
            setOn(prev, false);
            setImage(prev, null);
          }, FADE_MS + 40);
        });
      });
    };

    const hide = () => {
      job++;
      if (front < 0) return;
      window.clearTimeout(fadeTimer);
      cancelAnimationFrame(flipFrame);
      flipping = false;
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
      void fieldImage(cover, surface, el.clientWidth, el.clientHeight).then((url) => {
        if (token !== job) {
          if (url) URL.revokeObjectURL(url);
          return;
        }
        if (url) show(url, swap || front < 0);
        else hide();
      });
    };

    let artToken = 0;
    let holdTimer = 0;
    setArt.current = (url) => {
      const token = ++artToken;
      window.clearTimeout(holdTimer);
      if (!url) {
        // Hold the last field through a song change's cover gap (see
        // NO_ART_HOLD_MS) and only fade out if no cover turns up.
        holdTimer = window.setTimeout(() => {
          if (token !== artToken) return;
          cover = null;
          render(true);
        }, NO_ART_HOLD_MS);
        return;
      }
      void loadCover(url).then((img) => {
        if (token !== artToken) return;
        cover = img;
        render(true);
      });
    };

    const offShown = onWindowShown(() => {
      if (isWindowShown() && dirty) render(false);
    });
    // Observing reports the current size once; only a real change repaints.
    let size = `${el.clientWidth}x${el.clientHeight}`;
    const ro = new ResizeObserver(() => {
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
      window.clearTimeout(holdTimer);
      setArt.current = () => {};
      offShown();
      ro.disconnect();
      mo.disconnect();
      window.clearTimeout(fadeTimer);
      window.clearTimeout(resizeTimer);
      cancelAnimationFrame(instantFrame);
      cancelAnimationFrame(flipFrame);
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

  return (
    <div ref={wrap} aria-hidden className="pointer-events-none absolute inset-0 -z-10 isolate">
      <FieldCopies />
    </div>
  );
}
