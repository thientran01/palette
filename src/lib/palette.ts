/*
 * Album-art accent extraction. House rule (Phantom-style restraint): the
 * extracted color retints the ACCENT layer only — progress fill, separator,
 * waveform, lyric break dots — never the neutral chrome or lyric text.
 *
 * Pipeline: downscale to 24×24 on a canvas → score pixels for "vibrancy"
 * (saturated, mid-lightness) into hue buckets → weighted-average the winning
 * bucket → adjust lightness until it clears CONTRAST_FLOOR against the
 * current surface. When the art has no meaningful vibrant mass (white, black,
 * or gray-dominant covers), fall back to the cover's overall TONE, saturation-
 * capped — a monochrome cover gets a muted matching accent, not the house
 * coral clashing beside it.
 */

const SAMPLE = 24;
const HUE_BUCKETS = 12;
const CONTRAST_FLOOR = 3.0;
/**
 * The winning hue bucket must carry this much vibrancy mass (≈ a few percent
 * of the 576 samples at typical saturation) before it may retint the accent.
 * Below it the cover reads as neutral overall — a handful of colorful pixels
 * (speckles, stickers, a small logo) shouldn't pick a loud accent whose hue
 * is effectively arbitrary.
 */
const MIN_VIBRANT_SCORE = 8;
/** Saturation cap for the tone fallback — neutral covers get MUTED accents. */
const TONE_MAX_SATURATION = 0.3;
/**
 * The tone fallback needs a real sample: a sliver of opaque pixels on an
 * otherwise transparent image is no more representative than the speckles the
 * vibrant gate screens out. Below this fraction of the 24×24 grid, resolve
 * null instead.
 */
const MIN_OPAQUE_FRACTION = 0.1;

function srgbChannel(c: number): number {
  const s = c / 255;
  return s <= 0.04045 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
}

function luminance(r: number, g: number, b: number): number {
  return 0.2126 * srgbChannel(r) + 0.7152 * srgbChannel(g) + 0.0722 * srgbChannel(b);
}

export function contrast(rgb1: [number, number, number], rgb2: [number, number, number]): number {
  const l1 = luminance(...rgb1);
  const l2 = luminance(...rgb2);
  return (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05);
}

export function rgbToHsl(r: number, g: number, b: number): [number, number, number] {
  const rn = r / 255;
  const gn = g / 255;
  const bn = b / 255;
  const max = Math.max(rn, gn, bn);
  const min = Math.min(rn, gn, bn);
  const l = (max + min) / 2;
  if (max === min) return [0, 0, l];
  const d = max - min;
  const s = l > 0.5 ? d / (2 - max - min) : d / (max + min);
  let h: number;
  if (max === rn) h = ((gn - bn) / d + (gn < bn ? 6 : 0)) / 6;
  else if (max === gn) h = ((bn - rn) / d + 2) / 6;
  else h = ((rn - gn) / d + 4) / 6;
  return [h, s, l];
}

export function hslToRgb(h: number, s: number, l: number): [number, number, number] {
  if (s === 0) {
    const v = Math.round(l * 255);
    return [v, v, v];
  }
  const q = l < 0.5 ? l * (1 + s) : l + s - l * s;
  const p = 2 * l - q;
  const channel = (t: number): number => {
    let tn = t;
    if (tn < 0) tn += 1;
    if (tn > 1) tn -= 1;
    if (tn < 1 / 6) return p + (q - p) * 6 * tn;
    if (tn < 1 / 2) return q;
    if (tn < 2 / 3) return p + (q - p) * (2 / 3 - tn) * 6;
    return p;
  };
  return [Math.round(channel(h + 1 / 3) * 255), Math.round(channel(h) * 255), Math.round(channel(h - 1 / 3) * 255)];
}

/** Nudge lightness (toward the surface's opposite) until the contrast floor holds. */
function ensureContrast(
  rgb: [number, number, number],
  surface: [number, number, number],
): [number, number, number] {
  let [h, s, l] = rgbToHsl(...rgb);
  const lightenTarget = luminance(...surface) < 0.5;
  let out = rgb;
  for (let i = 0; i < 20 && contrast(out, surface) < CONTRAST_FLOOR; i++) {
    l = lightenTarget ? Math.min(l + 0.04, 0.95) : Math.max(l - 0.04, 0.05);
    out = hslToRgb(h, s, l);
  }
  return out;
}

/** Read the current `--surface` channels ("20 18 16") off the document root. */
function currentSurface(): [number, number, number] {
  const raw = getComputedStyle(document.documentElement).getPropertyValue("--surface").trim();
  const parts = raw.split(/\s+/).map(Number);
  if (parts.length === 3 && parts.every((n) => Number.isFinite(n))) {
    return [parts[0], parts[1], parts[2]];
  }
  return [20, 18, 16];
}

/**
 * Extract an accent from an image URL. Resolves to "r g b" channel string for
 * the --accent CSS var: the dominant vibrant hue when the cover has real
 * chroma, otherwise a saturation-capped average tone (white cover → soft
 * cream, black cover → subtle gray). Resolves null only when the image is
 * unusable (decode failure, effectively transparent) — callers keep the house
 * accent for that and for the no-art state.
 */
export function extractAccent(url: string): Promise<string | null> {
  return new Promise((resolve) => {
    const img = new Image();
    img.onload = () => {
      const canvas = document.createElement("canvas");
      canvas.width = SAMPLE;
      canvas.height = SAMPLE;
      const ctx = canvas.getContext("2d", { willReadFrequently: true });
      if (!ctx) {
        resolve(null);
        return;
      }
      let data: Uint8ClampedArray;
      try {
        // drawImage throws InvalidStateError for zero-dimension decodes —
        // keep it inside the guard so the promise always resolves.
        ctx.drawImage(img, 0, 0, SAMPLE, SAMPLE);
        data = ctx.getImageData(0, 0, SAMPLE, SAMPLE).data;
      } catch {
        resolve(null);
        return;
      }
      const buckets = Array.from({ length: HUE_BUCKETS }, () => ({ score: 0, r: 0, g: 0, b: 0 }));
      let toneR = 0;
      let toneG = 0;
      let toneB = 0;
      let opaque = 0;
      for (let i = 0; i < data.length; i += 4) {
        const [r, g, b, a] = [data[i], data[i + 1], data[i + 2], data[i + 3]];
        if (a < 200) continue;
        opaque++;
        toneR += r;
        toneG += g;
        toneB += b;
        const [h, s, l] = rgbToHsl(r, g, b);
        // Vibrancy: saturated and mid-lightness; near-black/white contribute ~0.
        const score = s * s * (1 - Math.abs(l - 0.5) * 2);
        if (score <= 0.02) continue;
        const bucket = buckets[Math.min(Math.floor(h * HUE_BUCKETS), HUE_BUCKETS - 1)];
        bucket.score += score;
        bucket.r += r * score;
        bucket.g += g * score;
        bucket.b += b * score;
      }
      const best = buckets.reduce((a, b) => (b.score > a.score ? b : a));
      if (best.score >= MIN_VIBRANT_SCORE) {
        const rgb: [number, number, number] = [
          Math.round(best.r / best.score),
          Math.round(best.g / best.score),
          Math.round(best.b / best.score),
        ];
        resolve(ensureContrast(rgb, currentSurface()).join(" "));
        return;
      }
      // Neutral-dominant cover: no hue earned the accent, so match the
      // cover's overall tone instead — muted by the saturation cap, readable
      // via the contrast floor.
      if (opaque < SAMPLE * SAMPLE * MIN_OPAQUE_FRACTION) {
        resolve(null);
        return;
      }
      const [h, s, l] = rgbToHsl(toneR / opaque, toneG / opaque, toneB / opaque);
      const toned = hslToRgb(h, Math.min(s, TONE_MAX_SATURATION), l);
      resolve(ensureContrast(toned, currentSurface()).join(" "));
    };
    img.onerror = () => resolve(null);
    img.src = url;
  });
}

export type Rgb = [number, number, number];

/** The cover's colors for Focus mode's soundfield background
 * (src/lib/soundfield.ts): its overall tone, plus up to three distinct
 * vibrant hues, strongest first. `hues` is empty for a neutral cover. */
export interface Swatches {
  tone: Rgb;
  hues: Rgb[];
}

/** A secondary hue must carry this share of the strongest hue's vibrancy
 * (and at least MIN_SECONDARY_SCORE) to join the swatches — enough mass to be
 * a color the eye actually finds in the cover, not a speckle. */
const SECONDARY_SHARE = 0.12;
const MIN_SECONDARY_SCORE = 2;
/** The strongest hue needs half the accent's floor: a background tint can
 * follow a cover that's only gently colored, where a loud accent shouldn't. */
const MIN_PRIMARY_SCORE = MIN_VIBRANT_SCORE / 2;
/** Picked hues sit at least this many 30° buckets apart, so the swatches
 * are different colors and not three shades of one. */
const MIN_BUCKET_GAP = 2;

/** Same vibrancy scoring as extractAccent, kept separate because the accent
 * has its own tuned gate and contrast rule. Pure, for tests. */
export function swatchesFromPixels(data: ArrayLike<number>): Swatches | null {
  const buckets = Array.from({ length: HUE_BUCKETS }, (_, i) => ({ i, score: 0, r: 0, g: 0, b: 0 }));
  let toneR = 0;
  let toneG = 0;
  let toneB = 0;
  let opaque = 0;
  for (let i = 0; i + 3 < data.length; i += 4) {
    const r = data[i];
    const g = data[i + 1];
    const b = data[i + 2];
    if (data[i + 3] < 200) continue;
    opaque++;
    toneR += r;
    toneG += g;
    toneB += b;
    const [h, s, l] = rgbToHsl(r, g, b);
    const score = s * s * (1 - Math.abs(l - 0.5) * 2);
    if (score <= 0.02) continue;
    const bucket = buckets[Math.min(Math.floor(h * HUE_BUCKETS), HUE_BUCKETS - 1)];
    bucket.score += score;
    bucket.r += r * score;
    bucket.g += g * score;
    bucket.b += b * score;
  }
  if (opaque === 0 || opaque < (data.length / 4) * MIN_OPAQUE_FRACTION) return null;
  const tone: Rgb = [
    Math.round(toneR / opaque),
    Math.round(toneG / opaque),
    Math.round(toneB / opaque),
  ];
  const ranked = [...buckets].sort((a, b) => b.score - a.score);
  const picked: typeof buckets = [];
  const top = ranked[0];
  if (top.score >= MIN_PRIMARY_SCORE) {
    const floor = Math.max(MIN_SECONDARY_SCORE, top.score * SECONDARY_SHARE);
    for (const b of ranked) {
      if (picked.length === 3) break;
      if (picked.length > 0 && b.score < floor) break;
      const gap = (a: number) => {
        const d = Math.abs(a - b.i);
        return Math.min(d, HUE_BUCKETS - d);
      };
      if (picked.every((p) => gap(p.i) >= MIN_BUCKET_GAP)) picked.push(b);
    }
  }
  const hues = picked.map(
    (b): Rgb => [Math.round(b.r / b.score), Math.round(b.g / b.score), Math.round(b.b / b.score)],
  );
  return { tone, hues };
}

/** Decode a cover and read its swatches; null when it can't be read. */
export function extractSwatches(url: string): Promise<Swatches | null> {
  return new Promise((resolve) => {
    const img = new Image();
    img.onload = () => {
      const canvas = document.createElement("canvas");
      canvas.width = SAMPLE;
      canvas.height = SAMPLE;
      const ctx = canvas.getContext("2d", { willReadFrequently: true });
      if (!ctx) {
        resolve(null);
        return;
      }
      try {
        ctx.drawImage(img, 0, 0, SAMPLE, SAMPLE);
        resolve(swatchesFromPixels(ctx.getImageData(0, 0, SAMPLE, SAMPLE).data));
      } catch {
        resolve(null);
      }
    };
    img.onerror = () => resolve(null);
    img.src = url;
  });
}
