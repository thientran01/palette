/*
 * Focus mode's "soundfield" background (Thien, 2026-12-10, from a mockup):
 * a deep multi-stop gradient from the cover's colors, thin matte contour
 * lines in two corners, and two translucent ribbons of fine lines, darkened
 * behind the lyric column so the lines keep their contrast.
 *
 * Still, not animated: AGENTS.md allows nothing to move ambiently but the
 * waveform bars and the resting pulse. So it is drawn once per cover (and
 * again on a resize or theme change) and costs nothing between songs.
 *
 * This module is the pure part: colors, layout, geometry and the draw.
 * src/Soundfield.tsx owns the canvases, the crossfade and the hidden-window
 * pause.
 */
import { hslToRgb, rgbToHsl, type Rgb, type Swatches } from "./palette";

/** The colors one field is painted with, already tamed to the room. */
export interface FieldColors {
  /** The deep fill everything sits on. */
  base: Rgb;
  /** Upper left, behind the art (the cover's strongest hue). */
  a: Rgb;
  /** Right side, past the lyrics (the second hue). */
  b: Rgb;
  /** Bottom right (the third hue). */
  c: Rgb;
  /** Contour and ribbon ink, light and soft. */
  inkA: Rgb;
  inkB: Rgb;
}

/** Glow lightness. Kept low so the brightest point of the field stays far
 * below the lyric ink (measured in the PR: ≥ 10:1 behind the lyric column). */
const GLOW_L = 0.34;
/** Saturation window for the glows: matte, never neon, never gray mud. */
const GLOW_S_MIN = 0.22;
const GLOW_S_MAX = 0.5;
/** A neutral cover (no vibrant hue) gets a near-gray field in its own tone. */
const NEUTRAL_S_MAX = 0.12;
const BASE_L = 0.09;
const BASE_S_MAX = 0.4;
const INK_L = 0.7;
const INK_S_MAX = 0.4;

const clamp = (v: number, lo: number, hi: number) => Math.min(hi, Math.max(lo, v));

function retone(rgb: Rgb, l: number, sMin: number, sMax: number, hueShift = 0): Rgb {
  const [h, s] = rgbToHsl(...rgb);
  return hslToRgb((h + hueShift + 1) % 1, clamp(s, sMin, sMax), l);
}

function mix(a: Rgb, b: Rgb, t: number): Rgb {
  return [
    Math.round(a[0] + (b[0] - a[0]) * t),
    Math.round(a[1] + (b[1] - a[1]) * t),
    Math.round(a[2] + (b[2] - a[2]) * t),
  ];
}

/** Tame a cover's swatches into the field's colors. `surface` is the
 * room's --surface: the base leans toward it, so "True black" deepens the
 * whole field. A cover with fewer than three hues borrows neighbours of
 * its strongest one (±30°), so a one-color cover still gets depth. */
export function fieldColors(sw: Swatches, surface: Rgb): FieldColors {
  const neutral = sw.hues.length === 0;
  const first = sw.hues[0] ?? sw.tone;
  const sMin = neutral ? 0 : GLOW_S_MIN;
  const sMax = neutral ? NEUTRAL_S_MAX : GLOW_S_MAX;
  const a = retone(first, GLOW_L, sMin, sMax);
  const b = sw.hues[1]
    ? retone(sw.hues[1], GLOW_L, sMin, sMax)
    : retone(first, GLOW_L - 0.03, sMin, sMax * 0.85, neutral ? 0 : 1 / 12);
  const c = sw.hues[2]
    ? retone(sw.hues[2], GLOW_L - 0.04, sMin, sMax)
    : retone(first, GLOW_L - 0.06, sMin, sMax * 0.8, neutral ? 0 : -1 / 12);
  const baseTint = retone(sw.hues[0] ?? sw.tone, BASE_L, 0, neutral ? NEUTRAL_S_MAX : BASE_S_MAX);
  return {
    base: mix(surface, baseTint, 0.8),
    a,
    b,
    c,
    inkA: retone(first, INK_L, 0, neutral ? NEUTRAL_S_MAX : INK_S_MAX),
    inkB: retone(sw.hues[1] ?? first, INK_L, 0, neutral ? NEUTRAL_S_MAX : INK_S_MAX),
  };
}

/** Where the room's pieces sit, in CSS px — mirrors Focus.tsx's --art and
 * --stack-top so the darkening lands on the lyric column. */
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

/** Small seeded PRNG (mulberry32): the same cover always draws the same
 * field, and a different cover moves the contours and ribbons a little. */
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

export function seedOf(sw: Swatches): number {
  let h = 2166136261;
  for (const c of [sw.tone, ...sw.hues]) {
    for (const v of c) h = Math.imul(h ^ v, 16777619);
  }
  return h >>> 0;
}

/** One ribbon: a bundle of fine lines that spread and pinch along x, which
 * reads as a twisting band. */
export interface Ribbon {
  xs: number;
  xe: number;
  /** Center line runs from y0 to y1, plus a slow wave of `amp`. */
  y0: number;
  y1: number;
  amp: number;
  freq: number;
  phase: number;
  /** Full spread of the bundle where it is widest. */
  spread: number;
  twist: number;
  twistPhase: number;
  lines: number;
  /** Peak line opacity, and where along the ribbon (0..1) it peaks. */
  alpha: number;
  peakAt: number;
  /** Line opacity at each end, as a share of the peak. */
  startA: number;
  endA: number;
}

/** y of line `t` (0..1 across the bundle) at progress `u` (0..1 along it). */
export function ribbonY(r: Ribbon, u: number, t: number): number {
  const center = r.y0 + (r.y1 - r.y0) * u + r.amp * Math.sin(Math.PI * 2 * r.freq * u + r.phase);
  const spread = r.spread * Math.sin(Math.PI * 2 * r.twist * u + r.twistPhase);
  // A little bow across the bundle so the edge lines don't run parallel.
  const bow = 0.18 * r.spread * (t - 0.5) * (t - 0.5) * Math.sin(Math.PI * 2 * u + r.phase);
  return center + (t - 0.5) * spread + bow;
}

export function focusRibbons(l: FieldLayout, rand: () => number): Ribbon[] {
  const { w, h } = l;
  const j = (span: number) => (rand() - 0.5) * span;
  return [
    {
      // Left: enters off-screen, passes behind the art, fades out before
      // the lyric column.
      xs: -0.06 * w,
      xe: Math.min(l.lyric.x0, 0.45 * w),
      y0: (0.5 + j(0.06)) * h,
      y1: (0.44 + j(0.06)) * h,
      amp: 0.04 * h,
      freq: 0.9 + j(0.3),
      phase: rand() * Math.PI * 2,
      spread: 0.11 * h,
      twist: 0.8 + j(0.3),
      twistPhase: rand() * Math.PI * 2,
      lines: 40,
      alpha: 0.22,
      peakAt: 0.3,
      startA: 0.6,
      endA: 0,
    },
    {
      // Right: rises under the lyrics' far end and leaves past the edge.
      xs: 0.46 * w,
      xe: 1.05 * w,
      y0: (0.64 + j(0.06)) * h,
      y1: (0.46 + j(0.08)) * h,
      amp: 0.05 * h,
      freq: 1.2 + j(0.3),
      phase: rand() * Math.PI * 2,
      spread: 0.15 * h,
      twist: 1.05 + j(0.3),
      twistPhase: rand() * Math.PI * 2,
      lines: 48,
      alpha: 0.3,
      peakAt: 0.7,
      startA: 0,
      endA: 0.5,
    },
  ];
}

/** One family of contour lines: closed rings around a center, each a little
 * wobbled, with the wobble drifting ring to ring like a terrain map. */
export interface Contours {
  cx: number;
  cy: number;
  rMin: number;
  rMax: number;
  step: number;
  phases: [number, number, number];
  alpha: number;
}

export function contourRadius(c: Contours, r: number, theta: number): number {
  const [p1, p2, p3] = c.phases;
  return (
    r *
    (1 +
      0.07 * Math.sin(3 * theta + p1 + r * 0.006) +
      0.04 * Math.sin(5 * theta + p2 - r * 0.004) +
      0.02 * Math.sin(8 * theta + p3 + r * 0.009))
  );
}

export function focusContours(l: FieldLayout, rand: () => number): Contours[] {
  const { w, h } = l;
  const phases = (): [number, number, number] => [
    rand() * Math.PI * 2,
    rand() * Math.PI * 2,
    rand() * Math.PI * 2,
  ];
  return [
    {
      cx: (1.0 + (rand() - 0.5) * 0.06) * w,
      cy: (0.04 + (rand() - 0.5) * 0.06) * h,
      rMin: 30,
      rMax: 0.75 * h,
      step: 10,
      phases: phases(),
      alpha: 0.15,
    },
    {
      cx: (0.0 + (rand() - 0.5) * 0.06) * w,
      cy: (1.0 + (rand() - 0.5) * 0.06) * h,
      rMin: 30,
      rMax: 0.6 * h,
      step: 10,
      phases: phases(),
      alpha: 0.13,
    },
  ];
}

const rgba = (c: Rgb, a: number) => `rgba(${c[0]},${c[1]},${c[2]},${a})`;

function glow(ctx: CanvasRenderingContext2D, x: number, y: number, r: number, c: Rgb, a: number): void {
  const g = ctx.createRadialGradient(x, y, 0, x, y, r);
  g.addColorStop(0, rgba(c, a));
  g.addColorStop(0.45, rgba(c, a * 0.5));
  g.addColorStop(1, rgba(c, 0));
  ctx.fillStyle = g;
  ctx.fillRect(0, 0, ctx.canvas.width, ctx.canvas.height);
}

function drawContours(ctx: CanvasRenderingContext2D, c: Contours, ink: Rgb): void {
  ctx.lineWidth = 1;
  for (let r = c.rMin; r <= c.rMax; r += c.step) {
    const fade = 1 - (r - c.rMin) / (c.rMax - c.rMin);
    ctx.strokeStyle = rgba(ink, c.alpha * Math.pow(fade, 0.6));
    const steps = Math.round(clamp(r * 0.3, 48, 260));
    ctx.beginPath();
    for (let i = 0; i <= steps; i++) {
      const th = (i / steps) * Math.PI * 2;
      const rr = contourRadius(c, r, th);
      const x = c.cx + rr * Math.cos(th);
      const y = c.cy + rr * Math.sin(th);
      if (i === 0) ctx.moveTo(x, y);
      else ctx.lineTo(x, y);
    }
    ctx.stroke();
  }
}

function drawRibbon(ctx: CanvasRenderingContext2D, r: Ribbon, from: Rgb, to: Rgb): void {
  ctx.lineWidth = 1;
  const len = r.xe - r.xs;
  const samples = Math.max(24, Math.round(len / 6));
  for (let i = 0; i < r.lines; i++) {
    const t = i / (r.lines - 1);
    const ink = mix(from, to, t);
    // Lines toward the bundle's middle are a touch stronger: the band has
    // a body, and its edges dissolve.
    const body = r.alpha * (0.55 + 0.45 * Math.sin(Math.PI * t));
    const g = ctx.createLinearGradient(r.xs, 0, r.xe, 0);
    // Ease in and out of the peak: where the bundle pinches near an end,
    // every line stacks on one point and a straight ramp leaves a bright
    // knot there.
    const easeA = (end: number) => body * (end + (1 - end) * 0.2);
    g.addColorStop(0, rgba(ink, body * r.startA));
    g.addColorStop(r.peakAt / 2, rgba(ink, easeA(r.startA)));
    g.addColorStop(r.peakAt, rgba(ink, body));
    g.addColorStop((1 + r.peakAt) / 2, rgba(ink, easeA(r.endA)));
    g.addColorStop(1, rgba(ink, body * r.endA));
    ctx.strokeStyle = g;
    ctx.beginPath();
    for (let s = 0; s <= samples; s++) {
      const u = s / samples;
      const x = r.xs + u * len;
      const y = ribbonY(r, u, t);
      if (s === 0) ctx.moveTo(x, y);
      else ctx.lineTo(x, y);
    }
    ctx.stroke();
  }
}

let grain: HTMLCanvasElement | null = null;
/** A tiny fixed noise tile laid over the field: dark gradients band in
 * 8-bit color, and the grain breaks the bands up (the "matte" in the brief). */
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
    img.data[i + 3] = Math.round(rand() * 14);
  }
  ctx.putImageData(img, 0, 0);
  grain = c;
  return c;
}

/** Paint one field onto a canvas already sized to `l` × `dpr`. */
export function paintField(
  ctx: CanvasRenderingContext2D,
  l: FieldLayout,
  col: FieldColors,
  surface: Rgb,
  seed: number,
  dpr: number,
): void {
  const { w, h } = l;
  const rand = rng(seed);
  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  ctx.globalCompositeOperation = "source-over";
  ctx.fillStyle = rgba(col.base, 1);
  ctx.fillRect(0, 0, w, h);

  // The gradient: three soft glows in the cover's colors, plus an echo of
  // the first in the bottom-left corner.
  const big = Math.max(w, h);
  const j = (span: number) => (rand() - 0.5) * span;
  glow(ctx, (0.16 + j(0.06)) * w, (0.24 + j(0.08)) * h, 0.6 * big, col.a, 0.6);
  glow(ctx, (0.84 + j(0.06)) * w, (0.36 + j(0.1)) * h, 0.42 * big, col.b, 0.55);
  glow(ctx, (0.8 + j(0.08)) * w, (1.0 + j(0.06)) * h, 0.5 * big, col.c, 0.5);
  glow(ctx, (0.02 + j(0.04)) * w, (0.95 + j(0.04)) * h, 0.3 * big, col.a, 0.25);

  // Edges sink first, so the lines drawn next still read in the corners.
  const diag = Math.hypot(w, h);
  const vignette = ctx.createRadialGradient(w / 2, h / 2, diag * 0.3, w / 2, h / 2, diag * 0.62);
  vignette.addColorStop(0, rgba(surface, 0));
  vignette.addColorStop(1, rgba(surface, 0.45));
  ctx.fillStyle = vignette;
  ctx.fillRect(0, 0, w, h);

  const [tr, bl] = focusContours(l, rand);
  drawContours(ctx, tr, col.inkB);
  drawContours(ctx, bl, col.inkA);

  const [left, right] = focusRibbons(l, rand);
  drawRibbon(ctx, left, col.inkA, col.inkB);
  drawRibbon(ctx, right, col.inkB, col.inkA);

  // Darken behind the lyric column: an ellipse over where the lines are
  // read, strongest on their left (where they start), feathered out.
  const { x0, x1, y0, y1 } = l.lyric;
  const colW = Math.max(1, x1 - x0);
  const colH = Math.max(1, y1 - y0);
  const ex = x0 + colW * 0.38;
  const ey = y0 + colH * 0.5;
  ctx.save();
  ctx.translate(ex, ey);
  ctx.scale(1, colH / colW);
  const shade = ctx.createRadialGradient(0, 0, 0, 0, 0, colW * 0.72);
  shade.addColorStop(0, rgba(surface, 0.62));
  shade.addColorStop(0.55, rgba(surface, 0.45));
  shade.addColorStop(1, rgba(surface, 0));
  ctx.fillStyle = shade;
  ctx.fillRect(-colW * 2, -colW * 2, colW * 4, colW * 4);
  ctx.restore();

  // Settle the console (progress + transport).
  const foot = ctx.createLinearGradient(0, 0.74 * h, 0, h);
  foot.addColorStop(0, rgba(surface, 0));
  foot.addColorStop(1, rgba(surface, 0.5));
  ctx.fillStyle = foot;
  ctx.fillRect(0, 0.74 * h, w, 0.26 * h);

  ctx.fillStyle = ctx.createPattern(grainTile(), "repeat") ?? "transparent";
  ctx.fillRect(0, 0, w, h);
}
