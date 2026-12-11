/*
 * Focus mode's album-art background: the cover itself, blown up past the
 * window and blurred until only its colors are left, then dimmed so the
 * room still reads as a dark room (Thien, 2026-12-11, "A: blurred cover").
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
 * has to smooth a 16×16 grid, which is what keeps it cheap. */
export const SAMPLE = 16;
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

  // The cover, tiny, then blown up past the window's long side and blurred.
  const small = document.createElement("canvas");
  small.width = SAMPLE;
  small.height = SAMPLE;
  const sx = small.getContext("2d")!;
  sx.imageSmoothingQuality = "high";
  sx.drawImage(cover, 0, 0, SAMPLE, SAMPLE);
  const side = Math.max(w, h) * 1.15;
  ctx.filter = `blur(${Math.round(Math.max(w, h) * 0.035)}px) saturate(${SATURATE})`;
  ctx.imageSmoothingQuality = "high";
  ctx.drawImage(small, (w - side) / 2, (h - side) / 2, side, side);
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
