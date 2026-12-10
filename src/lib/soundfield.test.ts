import { describe, expect, it } from "vitest";
import { contrast, rgbToHsl, swatchesFromPixels, type Rgb } from "./palette";
import { fieldColors, focusLayout, ribbonY, rng, seedOf, focusRibbons } from "./soundfield";

/** A 24×24 RGBA buffer filled from per-pixel colors. */
function pixels(colorAt: (i: number) => Rgb, alpha = 255): Uint8ClampedArray {
  const n = 24 * 24;
  const out = new Uint8ClampedArray(n * 4);
  for (let i = 0; i < n; i++) {
    const [r, g, b] = colorAt(i);
    out.set([r, g, b, alpha], i * 4);
  }
  return out;
}

const hueOf = (c: Rgb) => rgbToHsl(...c)[0] * 360;
const SURFACE: Rgb = [20, 18, 16];
const FG: Rgb = [245, 239, 230];

describe("swatchesFromPixels", () => {
  it("finds two distinct hues, strongest first", () => {
    // 2/3 blue, 1/3 copper.
    const sw = swatchesFromPixels(pixels((i) => (i % 3 === 0 ? [200, 110, 60] : [50, 110, 200])))!;
    expect(sw.hues).toHaveLength(2);
    expect(hueOf(sw.hues[0])).toBeGreaterThan(200);
    expect(hueOf(sw.hues[0])).toBeLessThan(230);
    expect(hueOf(sw.hues[1])).toBeLessThan(40);
  });

  it("keeps neighbouring shades of one hue as one swatch", () => {
    const sw = swatchesFromPixels(pixels((i) => (i % 2 ? [50, 110, 200] : [60, 90, 210])))!;
    expect(sw.hues).toHaveLength(1);
  });

  it("drops a speckle of color too small to matter", () => {
    const sw = swatchesFromPixels(pixels((i) => (i === 0 ? [255, 0, 0] : i % 2 ? [40, 140, 90] : [30, 120, 80])))!;
    expect(sw.hues).toHaveLength(1);
  });

  it("gives a gray cover no hues, only its tone", () => {
    const sw = swatchesFromPixels(pixels((i) => (i % 2 ? [90, 90, 92] : [200, 200, 198])))!;
    expect(sw.hues).toEqual([]);
    expect(sw.tone[0]).toBeGreaterThan(140);
  });

  it("refuses a transparent image", () => {
    expect(swatchesFromPixels(pixels(() => [255, 0, 0], 0))).toBeNull();
  });
});

describe("fieldColors", () => {
  const covers: Rgb[][] = [
    [[50, 110, 200], [200, 110, 60], [40, 160, 140]],
    [[255, 20, 180]],
    [[255, 255, 0], [0, 255, 0]],
    [],
  ];

  it("keeps the brightest glow (60% over the base, before any lyric shade) readable under the ink", () => {
    const over = (base: Rgb, c: Rgb, a: number): Rgb =>
      base.map((v, i) => Math.round(v + (c[i] - v) * a)) as Rgb;
    for (const hues of covers) {
      for (const surface of [SURFACE, [0, 0, 0] as Rgb]) {
        const c = fieldColors({ tone: [128, 120, 110], hues }, surface);
        for (const glow of [c.a, c.b, c.c]) {
          expect(contrast(over(c.base, glow, 0.6), FG)).toBeGreaterThan(4.5);
        }
        expect(contrast(c.base, FG)).toBeGreaterThan(14);
      }
    }
  });

  it("stays matte: no glow is neon", () => {
    for (const hues of covers) {
      const c = fieldColors({ tone: [128, 120, 110], hues }, SURFACE);
      for (const glow of [c.a, c.b, c.c]) expect(rgbToHsl(...glow)[1]).toBeLessThanOrEqual(0.51);
    }
  });

  it("gives a gray cover a near-gray field", () => {
    const c = fieldColors({ tone: [150, 150, 150], hues: [] }, SURFACE);
    for (const glow of [c.a, c.b, c.c]) expect(rgbToHsl(...glow)[1]).toBeLessThanOrEqual(0.13);
  });

  it("leans the base toward True black", () => {
    const sw = { tone: [60, 80, 120] as Rgb, hues: [[50, 110, 200] as Rgb] };
    const warm = fieldColors(sw, SURFACE).base;
    const black = fieldColors(sw, [0, 0, 0]).base;
    expect(black.reduce((a, b) => a + b)).toBeLessThan(warm.reduce((a, b) => a + b));
  });
});

describe("focusLayout", () => {
  it("matches Focus.tsx's art size and lyric column at 1920×1080", () => {
    const l = focusLayout(1920, 1080);
    expect(l.art).toBeCloseTo(378);
    expect(l.lyric.x0).toBeCloseTo(192 + 378 + 107.52);
    expect(l.lyric.x1).toBe(1728);
  });

  it("never goes negative on a small window", () => {
    expect(focusLayout(800, 600).art).toBe(0);
  });
});

describe("seeding", () => {
  it("is deterministic per cover and differs between covers", () => {
    const a = { tone: [10, 20, 30] as Rgb, hues: [[200, 10, 10] as Rgb] };
    const b = { tone: [10, 20, 30] as Rgb, hues: [[10, 200, 10] as Rgb] };
    expect(seedOf(a)).toBe(seedOf(a));
    expect(seedOf(a)).not.toBe(seedOf(b));
    const r1 = rng(seedOf(a));
    const r2 = rng(seedOf(a));
    expect([r1(), r1(), r1()]).toEqual([r2(), r2(), r2()]);
  });
});

describe("ribbons", () => {
  it("stay a band: every line within the bundle's spread of its center", () => {
    const l = focusLayout(1920, 1080);
    for (const r of focusRibbons(l, rng(7))) {
      for (let u = 0; u <= 1; u += 0.05) {
        const mid = ribbonY(r, u, 0.5);
        for (const t of [0, 1]) expect(Math.abs(ribbonY(r, u, t) - mid)).toBeLessThanOrEqual(r.spread);
      }
    }
  });
});
