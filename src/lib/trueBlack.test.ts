/** True black must paint on the first frame from the mirror, follow live
 * changes over a stale startup snapshot, and verify writes by re-reading. */
import { beforeEach, describe, expect, it, vi } from "vitest";

const backend = vi.hoisted(() => ({ prefsSeed: vi.fn(), listen: vi.fn(), write: vi.fn() }));
vi.mock("./backend", () => ({
  commands: { prefsSeed: backend.prefsSeed, setTrueBlack: backend.write },
  listenSettingsChanged: backend.listen,
}));

// Vitest runs in node: stand in for the two browser globals the module uses.
const storage = new Map<string, string>();
const dataset: Record<string, string | undefined> = {};
vi.stubGlobal("localStorage", {
  getItem: (k: string) => storage.get(k) ?? null,
  setItem: (k: string, v: string) => void storage.set(k, v),
  clear: () => storage.clear(),
});
vi.stubGlobal("document", { documentElement: { dataset } });

let store: typeof import("./trueBlack");
let emit: (change: { key: string; value: unknown }) => void;
const painted = () => document.documentElement.dataset.trueBlack !== undefined;

beforeEach(async () => {
  vi.resetModules();
  localStorage.clear();
  delete document.documentElement.dataset.trueBlack;
  backend.prefsSeed.mockReset();
  backend.listen.mockReset();
  backend.write.mockReset();
  backend.listen.mockImplementation(async (cb: typeof emit) => {
    emit = cb;
    return () => {};
  });
});

describe("true black preference", () => {
  it("paints from the mirror before the seed resolves", async () => {
    localStorage.setItem("pulse.trueBlack", "true");
    backend.prefsSeed.mockReturnValue(new Promise(() => {}));
    store = await import("./trueBlack");
    void store.initTrueBlack();
    expect(painted()).toBe(true);
  });

  it("reconciles a stale mirror with settings.json and updates the mirror", async () => {
    localStorage.setItem("pulse.trueBlack", "true");
    backend.prefsSeed.mockResolvedValue({ true_black: false });
    store = await import("./trueBlack");
    await store.initTrueBlack();
    expect(painted()).toBe(false);
    expect(localStorage.getItem("pulse.trueBlack")).toBe("false");
  });

  it("keeps a live change over an older startup snapshot", async () => {
    let resolveSeed!: (v: { true_black: boolean }) => void;
    backend.prefsSeed.mockReturnValue(new Promise((r) => (resolveSeed = r)));
    store = await import("./trueBlack");
    const init = store.initTrueBlack();
    await vi.waitFor(() => expect(backend.prefsSeed).toHaveBeenCalled());
    emit({ key: "true_black", value: true });
    resolveSeed({ true_black: false });
    await init;
    expect(store.trueBlackEnabled()).toBe(true);
    emit({ key: "karaoke_lyrics", value: false });
    emit({ key: "true_black", value: "false" });
    expect(painted()).toBe(true);
  });

  it("re-reads settings after a write instead of trusting it", async () => {
    backend.prefsSeed.mockResolvedValue({ true_black: false });
    store = await import("./trueBlack");
    await store.initTrueBlack();
    backend.write.mockResolvedValue(undefined);
    // The write "succeeds" but settings.json still says off.
    await store.setTrueBlack(true);
    expect(backend.write).toHaveBeenCalledWith(true);
    expect(painted()).toBe(false);
    backend.prefsSeed.mockResolvedValue({ true_black: true });
    await store.setTrueBlack(true);
    expect(painted()).toBe(true);
  });
});
