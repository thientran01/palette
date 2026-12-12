/*
 * Focus mode's album-art background: the cover itself, scaled so all of it
 * fits the window's height, blurred until only its colors are left, then
 * dimmed so the room still reads as a dark room (Thien, 2026-12-11, "A:
 * blurred cover"). It first overshot the window's width, which showed only
 * the middle slice of the cover; Thien: "it's zoomed in too much".
 *
 * An earlier cut (PR #272's first version) drew a gradient from 2–3
 * picked colors with contour lines and line ribbons; Thien found the lines
 * read as "a large fingerprint" and single picked hues looked strange on
 * some covers (a yellow balloon on white became olive). The blurred cover
 * keeps every color the art actually has, in roughly where they sit.
 *
 * Still, not animated: AGENTS.md allows nothing to move ambiently but the
 * waveform bars and the resting pulse. It is painted once per cover (and
 * again on a resize or theme change) and costs nothing between songs.
 *
 * This module is the pure part: layout, the dimming budget and the paint.
 * src/Soundfield.tsx owns the image slots, the cross-fade and the
 * hidden-window pause.
 */
export type Rgb = [number, number, number];

/** Where the room's pieces sit, in CSS px — mirrors Focus.tsx's --art and
 * --stack-top so the shading lands on the lyric column. */
export interface FieldLayout {
  w: number;
  h: number;
  art: number;
  lyric: { x0: number; x1: number; y0: number; y1: number };
}

export function focusLayout(w: number, h: number): FieldLayout {
  const art = Math.max(0, Math.min(560, 0.46 * h, h - 660, 0.4 * w - 390));
  const stackTop = 0.5 * h - art / 2 - 73;
  // px-[10%] and gap-[7%] (of the padded row's width) in the split seat.
  const x0 = 0.1 * w + art + 0.07 * 0.8 * w;
  return {
    w,
    h,
    art,
    lyric: { x0, x1: 0.9 * w, y0: 0.05 * h, y1: Math.max(stackTop + art, 0.5 * h) },
  };
}

/** The cover is sampled this small before it's scaled up: the blur only
 * has to smooth a 24×24 grid, which is what keeps it cheap. */
export const SAMPLE = 24;
/** Blur radius as a share of the window's long side. Thien picked this
 * between 3.5% (colors only) and 1.2% (shapes read too clearly). */
export const BLUR = 0.022;
/** Saturation boost before dimming: dimming alone turns colors to mud. */
export const SATURATE = 1.7;
/** Multiply by this gray: a pure white cover lands at this channel value. */
export const DIM = 70;
/** Then lean this far toward --surface, so True black deepens the room. */
export const SURFACE_MIX = 0.35;

/** The brightest any pixel of the field can be before the lyric shading,
 * per channel: a 255 channel after the dim, mixed toward the surface. */
export function brightestChannel(surface: number): number {
  return DIM * (1 - SURFACE_MIX) + surface * SURFACE_MIX;
}

/** Small seeded PRNG (mulberry32), for the fixed grain tile. */
export function rng(seed: number): () => number {
  let s = seed >>> 0;
  return () => {
    s = (s + 0x6d2b79f5) >>> 0;
    let t = s;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

const rgba = (c: Rgb, a: number) => `rgba(${c[0]},${c[1]},${c[2]},${a})`;

let grain: HTMLCanvasElement | null = null;
/** A tiny fixed noise tile laid over the field: dark gradients band in
 * 8-bit color, and the grain breaks the bands up. */
function grainTile(): HTMLCanvasElement {
  if (grain) return grain;
  const size = 128;
  const c = document.createElement("canvas");
  c.width = size;
  c.height = size;
  const ctx = c.getContext("2d")!;
  const img = ctx.createImageData(size, size);
  const rand = rng(0x5eed);
  for (let i = 0; i < img.data.length; i += 4) {
    const v = rand() < 0.5 ? 0 : 255;
    img.data[i] = v;
    img.data[i + 1] = v;
    img.data[i + 2] = v;
    img.data[i + 3] = Math.round(rand() * 12);
  }
  ctx.putImageData(img, 0, 0);
  grain = c;
  return c;
}

/** How big the cover is drawn, as a multiple of the window's short side:
 * 1 shows the whole cover top to bottom. */
export const COVER_SCALE = 1;

/** The cover at SAMPLE×SAMPLE, with its outermost row and column of cells
 * repeated `padX`/`padY` more times on each side. */
function extendEdges(cover: CanvasImageSource, padX: number, padY: number): HTMLCanvasElement {
  const small = document.createElement("canvas");
  small.width = SAMPLE;
  small.height = SAMPLE;
  const sx = small.getContext("2d")!;
  sx.imageSmoothingQuality = "high";
  sx.drawImage(cover, 0, 0, SAMPLE, SAMPLE);
  const c = document.createElement("canvas");
  c.width = SAMPLE + 2 * padX;
  c.height = SAMPLE + 2 * padY;
  const x = c.getContext("2d")!;
  x.imageSmoothingEnabled = false;
  const n = SAMPLE;
  x.drawImage(small, padX, padY);
  // Sides, then corners, each stretched from the one border row/column.
  x.drawImage(small, 0, 0, 1, n, 0, padY, padX, n);
  x.drawImage(small, n - 1, 0, 1, n, padX + n, padY, padX, n);
  x.drawImage(small, 0, 0, n, 1, padX, 0, n, padY);
  x.drawImage(small, 0, n - 1, n, 1, padX, padY + n, n, padY);
  x.drawImage(small, 0, 0, 1, 1, 0, 0, padX, padY);
  x.drawImage(small, n - 1, 0, 1, 1, padX + n, 0, padX, padY);
  x.drawImage(small, 0, n - 1, 1, 1, 0, padY + n, padX, padY);
  x.drawImage(small, n - 1, n - 1, 1, 1, padX + n, padY + n, padX, padY);
  return c;
}

/** Paint the field onto a canvas already sized to `l` × `dpr`. */
export function paintField(
  ctx: CanvasRenderingContext2D,
  l: FieldLayout,
  cover: CanvasImageSource,
  surface: Rgb,
  dpr: number,
): void {
  const { w, h } = l;
  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  ctx.globalCompositeOperation = "source-over";
  ctx.fillStyle = rgba(surface, 1);
  ctx.fillRect(0, 0, w, h);

  // The cover, tiny, then scaled up so the whole of it fits the window's
  // short side, and blurred. Past the cover's own edges its border colors
  // carry on out to the window's sides, so a wide window has no seam.
  const side = Math.min(w, h) * COVER_SCALE;
  const cell = side / SAMPLE;
  const padX = Math.max(0, Math.ceil((w - side) / 2 / cell) + 2);
  const padY = Math.max(0, Math.ceil((h - side) / 2 / cell) + 2);
  const big = extendEdges(cover, padX, padY);
  ctx.filter = `blur(${Math.round(Math.max(w, h) * BLUR)}px) saturate(${SATURATE})`;
  ctx.imageSmoothingQuality = "high";
  ctx.drawImage(
    big,
    (w - side) / 2 - padX * cell,
    (h - side) / 2 - padY * cell,
    side + 2 * padX * cell,
    side + 2 * padY * cell,
  );
  ctx.filter = "none";

  // Dim: multiply first, so a white cover still makes a dark room, then
  // lean toward the surface.
  ctx.globalCompositeOperation = "multiply";
  ctx.fillStyle = `rgb(${DIM},${DIM},${DIM})`;
  ctx.fillRect(0, 0, w, h);
  ctx.globalCompositeOperation = "source-over";
  ctx.fillStyle = rgba(surface, SURFACE_MIX);
  ctx.fillRect(0, 0, w, h);

  // Shade behind the lyric column: an ellipse over where the lines are
  // read, strongest on their left (where they start), feathered out.
  const { x0, x1, y0, y1 } = l.lyric;
  const colW = Math.max(1, x1 - x0);
  const colH = Math.max(1, y1 - y0);
  ctx.save();
  ctx.translate(x0 + colW * 0.38, y0 + colH * 0.5);
  ctx.scale(1, colH / colW);
  const shade = ctx.createRadialGradient(0, 0, 0, 0, 0, colW * 0.72);
  shade.addColorStop(0, rgba(surface, 0.55));
  shade.addColorStop(0.55, rgba(surface, 0.4));
  shade.addColorStop(1, rgba(surface, 0));
  ctx.fillStyle = shade;
  ctx.fillRect(-colW * 2, -colW * 2, colW * 4, colW * 4);
  ctx.restore();

  // Settle the console (progress + transport) and the window's edges.
  const foot = ctx.createLinearGradient(0, 0.74 * h, 0, h);
  foot.addColorStop(0, rgba(surface, 0));
  foot.addColorStop(1, rgba(surface, 0.5));
  ctx.fillStyle = foot;
  ctx.fillRect(0, 0.74 * h, w, 0.26 * h);
  const diag = Math.hypot(w, h);
  const vignette = ctx.createRadialGradient(w / 2, h / 2, diag * 0.28, w / 2, h / 2, diag * 0.62);
  vignette.addColorStop(0, rgba(surface, 0));
  vignette.addColorStop(1, rgba(surface, 0.5));
  ctx.fillStyle = vignette;
  ctx.fillRect(0, 0, w, h);

  ctx.fillStyle = ctx.createPattern(grainTile(), "repeat") ?? "transparent";
  ctx.fillRect(0, 0, w, h);
}

/*
 * The widget's background (pill, card and expanded). Three looks live
 * here; WASH_LOOK picks one. Thien is comparing them on his PC
 * (2026-12-12): the two-tone gradient, the art bleed (paintBleed) and the
 * tinted surface (paintTint).
 *
 * The two-tone gradient is not a picture. It runs corner to corner across the player, from the
 * cover's overall color (saturated a little so it doesn't go muddy) to the
 * song's accent, the same color the waveform, hairline and buttons use, so
 * the background and the accent layer read as one palette. Thien picked
 * this (2026-12-12, "Can i see 2") after the blurred cover looked strange at
 * these sizes. Tried before it: the blurred cover itself (still Focus mode's
 * look) and "just the color", a heavily blurred cover he found too dark.
 * It's painted for the whole never-resizing window with the gradient
 * spanning the shell's box for the current mode, so every copy (the shell's
 * own and the expanded lyric plane's) lines up by window position, like the
 * Focus room's.
 */

/** A box inside the window, in CSS px. `art`: where the album art sits in
 * it (center and side, window px), for the art bleed. */
export interface Box {
  x: number;
  y: number;
  w: number;
  h: number;
  art?: { x: number; y: number; size: number };
}

/** Which look the widget wears. "bleed": the cover spills out from behind
 * the album art and fades into the surface (option 1, 2026-12-12, "can i
 * see 1"). "twotone": the gradient below (option 2). "tint": the plain
 * surface nudged toward the song's accent, one flat color (option 3, "can
 * i see 3"). */
export const WASH_LOOK: "bleed" | "twotone" | "tint" = "tint";
/** How much of the accent the tinted surface takes. */
export const TINT_MIX = 0.16;

/** The house accent (index.css --accent) for covers with none. */
export const RESTING_ACCENT: Rgb = [168, 140, 250];
/** How far the cover's overall color is pushed from gray. */
export const WASH_SATURATE = 1.8;
/** Multiplied over the gradient, out of 255: darker than the room's DIM,
 * since flat color reads brighter than a picture at the same level. */
export const WASH_DIM = 95;
/** The surface mixed back over it. */
export const WASH_SURFACE_MIX = 0.3;

/** Push a color away from its own gray by `k`, clamped to 0–255. */
export function saturateRgb(c: Rgb, k: number): Rgb {
  const m = (c[0] + c[1] + c[2]) / 3;
  return c.map((v) => Math.round(Math.max(0, Math.min(255, m + (v - m) * k)))) as Rgb;
}

/** Parse a "r g b" channel string (the --accent format); null if malformed. */
export function parseRgb(s: string | null | undefined): Rgb | null {
  if (!s) return null;
  const n = s.trim().split(/\s+/).map(Number);
  return n.length === 3 && n.every((v) => Number.isFinite(v)) ? (n as Rgb) : null;
}

/** The cover's overall color: everything averaged to one pixel. */
function coverAverage(cover: CanvasImageSource): Rgb | null {
  const c = document.createElement("canvas");
  c.width = 1;
  c.height = 1;
  const x = c.getContext("2d", { willReadFrequently: true });
  if (!x) return null;
  try {
    x.imageSmoothingQuality = "high";
    x.drawImage(cover, 0, 0, 1, 1);
    const d = x.getImageData(0, 0, 1, 1).data;
    return [d[0], d[1], d[2]];
  } catch {
    return null;
  }
}

/** The two-tone gradient onto a canvas sized to (w, h) × `k`. */
function paintTwoTone(
  ctx: CanvasRenderingContext2D,
  w: number,
  h: number,
  box: Box,
  cover: CanvasImageSource,
  accent: Rgb | null,
  surface: Rgb,
  k: number,
): void {
  ctx.setTransform(1, 0, 0, 1, 0, 0);
  ctx.globalCompositeOperation = "source-over";
  const to = accent ?? RESTING_ACCENT;
  const avg = coverAverage(cover);
  const from = avg ? saturateRgb(avg, WASH_SATURATE) : to;

  const g = ctx.createLinearGradient(box.x * k, box.y * k, (box.x + box.w) * k, (box.y + box.h) * k);
  g.addColorStop(0, rgba(from, 1));
  g.addColorStop(1, rgba(to, 1));
  ctx.fillStyle = g;
  ctx.fillRect(0, 0, w * k, h * k);

  ctx.globalCompositeOperation = "multiply";
  ctx.fillStyle = `rgb(${WASH_DIM},${WASH_DIM},${WASH_DIM})`;
  ctx.fillRect(0, 0, w * k, h * k);
  ctx.globalCompositeOperation = "source-over";
  ctx.fillStyle = rgba(surface, WASH_SURFACE_MIX);
  ctx.fillRect(0, 0, w * k, h * k);
}

/** The art bleed: a sample this coarse, so only big color areas survive. */
export const BLEED_SAMPLE = 6;
/** The spill's side: this many art sides, or 1.2 × the shell's height. */
export const BLEED_SPREAD = 5;
/** Blur radius as a share of the spill's side. */
export const BLEED_BLUR = 0.18;
/** The darkening laid over the spill (a near-black at this alpha). */
export const BLEED_DARKEN = 0.5;
/** How much of the spill is left at each distance from the art, as a share
 * of the shell's long side: full at the art, gone by the far edge. */
const BLEED_FADE: [number, number][] = [
  [0, 1],
  [0.3, 0.75],
  [0.75, 0.12],
  [1, 0],
];

/** The art bleed onto a canvas sized to (w, h) × `k`. The cover is blurred
 * around the album art, so it reads as the art's own light spilling into
 * the player, and fades out with distance into the plain surface. */
function paintBleed(
  ctx: CanvasRenderingContext2D,
  w: number,
  h: number,
  box: Box,
  cover: CanvasImageSource,
  surface: Rgb,
  k: number,
): void {
  ctx.setTransform(1, 0, 0, 1, 0, 0);
  ctx.globalCompositeOperation = "source-over";
  ctx.fillStyle = rgba(surface, 1);
  ctx.fillRect(0, 0, w * k, h * k);

  // No art in this layout: center the spill on the shell's left end.
  const art = box.art ?? { x: box.x + box.h / 2, y: box.y + box.h / 2, size: box.h * 0.6 };

  const layer = document.createElement("canvas");
  layer.width = Math.max(1, Math.round(w * k));
  layer.height = Math.max(1, Math.round(h * k));
  const lx = layer.getContext("2d");
  if (!lx) return;
  lx.setTransform(k, 0, 0, k, 0, 0);

  const avg = coverAverage(cover);
  if (avg) {
    lx.fillStyle = rgba(avg, 1);
    lx.fillRect(0, 0, w, h);
  }
  const small = document.createElement("canvas");
  small.width = BLEED_SAMPLE;
  small.height = BLEED_SAMPLE;
  const sx = small.getContext("2d");
  if (sx) {
    sx.imageSmoothingQuality = "high";
    sx.drawImage(cover, 0, 0, BLEED_SAMPLE, BLEED_SAMPLE);
    const side = Math.max(art.size * BLEED_SPREAD, box.h * 1.2);
    // Filter lengths are in canvas pixels, so the radius is scaled by hand.
    lx.filter = `blur(${Math.max(1, Math.round(side * BLEED_BLUR * k))}px) saturate(1.6)`;
    lx.imageSmoothingQuality = "high";
    lx.drawImage(small, art.x - side / 2, art.y - side / 2, side, side);
    lx.filter = "none";
  }
  lx.globalCompositeOperation = "source-atop";
  lx.fillStyle = `rgba(14,12,10,${BLEED_DARKEN})`;
  lx.fillRect(0, 0, w, h);

  const reach = Math.max(box.w, box.h);
  const fade = lx.createRadialGradient(art.x, art.y, 0, art.x, art.y, reach);
  for (const [at, a] of BLEED_FADE) fade.addColorStop(at, `rgba(0,0,0,${a})`);
  lx.globalCompositeOperation = "destination-in";
  lx.fillStyle = fade;
  lx.fillRect(0, 0, w, h);

  ctx.drawImage(layer, 0, 0);
}

/** The tinted surface: the player's own surface with a little of the song's
 * accent mixed in, flat, so the chrome takes the song's color without any
 * picture or shape. */
function paintTint(
  ctx: CanvasRenderingContext2D,
  w: number,
  h: number,
  accent: Rgb | null,
  surface: Rgb,
  k: number,
): void {
  const a = accent ?? RESTING_ACCENT;
  const t = surface.map((v, i) => Math.round(v * (1 - TINT_MIX) + a[i] * TINT_MIX)) as Rgb;
  ctx.setTransform(1, 0, 0, 1, 0, 0);
  ctx.globalCompositeOperation = "source-over";
  ctx.fillStyle = rgba(t, 1);
  ctx.fillRect(0, 0, w * k, h * k);
}

/** Paint the widget's background onto a canvas sized to (w, h) × `k`
 * (device pixels), in the look WASH_LOOK names. */
export function paintWash(
  ctx: CanvasRenderingContext2D,
  w: number,
  h: number,
  box: Box,
  cover: CanvasImageSource,
  accent: Rgb | null,
  surface: Rgb,
  k: number,
): void {
  if (WASH_LOOK === "bleed") paintBleed(ctx, w, h, box, cover, surface, k);
  else if (WASH_LOOK === "tint") paintTint(ctx, w, h, accent, surface, k);
  else paintTwoTone(ctx, w, h, box, cover, accent, surface, k);
}
