import { describe, expect, it } from "vitest";
import { contrast } from "./palette";
import { brightestChannel, focusLayout, rng } from "./soundfield";

const FG: [number, number, number] = [245, 239, 230];

describe("dimming budget", () => {
  it("keeps even a pure white cover dark under the lyric ink, before any lyric shading", () => {
    for (const surface of [20, 0]) {
      const v = brightestChannel(surface);
      expect(contrast([v, v, v], FG)).toBeGreaterThan(7);
    }
  });

  it("goes darker with True black", () => {
    expect(brightestChannel(0)).toBeLessThan(brightestChannel(20));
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

describe("rng", () => {
  it("is deterministic per seed", () => {
    const a = rng(42);
    const b = rng(42);
    expect([a(), a(), a()]).toEqual([b(), b(), b()]);
  });
});
