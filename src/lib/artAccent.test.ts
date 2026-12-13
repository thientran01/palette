import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
vi.mock("./backend", () => ({ commands: {} }));
vi.mock("./palette", () => ({ extractAccent: async () => null }));
import { ART_RETRY_MS, artKeyOf, loadArt } from "./artAccent";

describe("loadArt", () => {
  beforeEach(() => vi.useFakeTimers());
  afterEach(() => vi.useRealTimers());

  it("retries an empty answer until the cover is there", async () => {
    const answers = [null, null, "data:image/png;base64,AAAA"];
    const fetchArt = vi.fn(async () => answers.shift() ?? null);
    const done = vi.fn();
    loadArt("k:1.0", fetchArt, done);
    await vi.advanceTimersByTimeAsync(ART_RETRY_MS[0] + ART_RETRY_MS[1]);
    expect(fetchArt).toHaveBeenCalledTimes(3);
    expect(done).toHaveBeenCalledOnce();
    expect(done).toHaveBeenCalledWith("data:image/png;base64,AAAA");
  });

  it("treats a failed call like an empty answer", async () => {
    let calls = 0;
    const fetchArt = vi.fn(async () => {
      if (calls++ === 0) throw new Error("ipc");
      return "data:x";
    });
    const done = vi.fn();
    loadArt("k:1.0", fetchArt, done);
    await vi.advanceTimersByTimeAsync(ART_RETRY_MS[0]);
    expect(done).toHaveBeenCalledWith("data:x");
  });

  it("gives up with null after the last retry, once", async () => {
    const fetchArt = vi.fn(async () => null);
    const done = vi.fn();
    loadArt("k:1.0", fetchArt, done);
    await vi.advanceTimersByTimeAsync(ART_RETRY_MS.reduce((a, b) => a + b, 0) + 1000);
    expect(fetchArt).toHaveBeenCalledTimes(ART_RETRY_MS.length + 1);
    expect(done).toHaveBeenCalledOnce();
    expect(done).toHaveBeenCalledWith(null);
  });

  it("stops once cancelled (the song moved on)", async () => {
    const fetchArt = vi.fn(async () => null);
    const done = vi.fn();
    const cancel = loadArt("k:1.0", fetchArt, done);
    await vi.advanceTimersByTimeAsync(0);
    cancel();
    await vi.advanceTimersByTimeAsync(60_000);
    expect(fetchArt).toHaveBeenCalledTimes(1);
    expect(done).not.toHaveBeenCalled();
  });
});

describe("artKeyOf", () => {
  it("takes the song part of an art_id", () => {
    expect(artKeyOf("a1b2:7.3")).toBe("a1b2");
    expect(artKeyOf("mock-art-2")).toBe("mock-art-2");
  });
});
