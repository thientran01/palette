/**
 * "True black" for OLED screens. The house dark surface is a warm near-black
 * (20 18 16), which keeps every OLED pixel lit, so the widget and the focus
 * room read as a dim brown-gray slab. With this preference on, index.css's
 * `:root[data-true-black]` takes `--surface` to 0 0 0 and the pixels switch
 * off. Text, muted, border and accent are unchanged (Thien picked the warm
 * cream on black over neutral grays, 2026-12-01).
 *
 * settings.json "true_black" is the source of truth (prefs.rs). localStorage
 * mirrors it so every window paints the right black on its FIRST frame
 * instead of flashing the warm surface until the seed resolves (the
 * pulse.launchMode mirror pattern). Live changes from Preferences arrive on
 * "settings-changed" and take precedence over an older startup snapshot.
 */
import { useSyncExternalStore } from "react";
import { commands, listenSettingsChanged } from "./backend";

const MIRROR_KEY = "pulse.trueBlack";

function readMirror(): boolean {
  try {
    return localStorage.getItem(MIRROR_KEY) === "true";
  } catch {
    return false; // storage unavailable: the seed below still paints it
  }
}

function writeMirror(on: boolean): void {
  try {
    localStorage.setItem(MIRROR_KEY, String(on));
  } catch {
    // non-fatal: the next launch paints from the seed one beat later
  }
}

function paint(on: boolean): void {
  const root = document.documentElement;
  if (on) root.dataset.trueBlack = "";
  else delete root.dataset.trueBlack;
}

let enabled = readMirror();
let started = false;
let revision = 0;
const subscribers = new Set<() => void>();

function apply(on: boolean): void {
  enabled = on;
  paint(on);
  writeMirror(on);
  subscribers.forEach((cb) => cb());
}

export function trueBlackEnabled(): boolean {
  return enabled;
}

/** Paint the mirrored value now, then reconcile with settings.json and follow
 * live changes. Call once per window, before the first render. */
export function initTrueBlack(): Promise<void> {
  paint(enabled);
  if (started) return Promise.resolve();
  started = true;
  return (async () => {
    const before = revision;
    await listenSettingsChanged(({ key, value }) => {
      if (key !== "true_black" || typeof value !== "boolean") return;
      revision++;
      apply(value);
    });
    const seed = await commands.prefsSeed();
    if (revision === before) apply(seed.true_black);
  })().catch(() => {
    // Keep the mirrored value; a later setTrueBlack re-reads the truth.
  });
}

function subscribe(cb: () => void): () => void {
  subscribers.add(cb);
  return () => {
    subscribers.delete(cb);
  };
}

export function useTrueBlack(): boolean {
  return useSyncExternalStore(subscribe, trueBlackEnabled);
}

export async function setTrueBlack(on: boolean): Promise<void> {
  await commands.setTrueBlack(on);
  // Never trust the write: read the source of truth back, unless a live
  // event already carried a newer value.
  const before = revision;
  const seed = await commands.prefsSeed();
  if (revision === before) apply(seed.true_black);
}
