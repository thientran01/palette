# Palette

Always-on-top mini music player for Windows (Tauri v2 + React). It controls media through GSMTC, prioritizing Spotify then Apple Music regardless of playback state; other apps are the fallback. Windows-only, so Rust won't compile elsewhere. Module doc comments and `docs/specs/` explain the reasoning behind each design.

Before opening a PR, run what CI runs: `npm run build`, `npm test`, and `cargo test` / `fmt --check` / `clippy -D warnings` in `src-tauri`. Rust is pinned in `rust-toolchain.toml`, so local clippy matches CI; bump it only in its own PR. CI skips docs-only changes and runs the cargo steps only when `src-tauri/`, `package*.json`, the toolchain file or a workflow changed. A PR that touches none of those can merge once `npm run build` and `npm test` pass locally, without waiting for CI. A Rust PR waits for green CI, because CI is the only place `cargo test` runs. To check UI in a browser, run `npm run dev` (flags are in `src/lib/backend.ts`; see `.cursor/skills/verify-pulse`).

## Rules the code won't enforce

- Never resize the main window. WebView2 shakes. Mode changes are CSS inside a fixed window, and `tauri.conf.json` must match `MODE_SIZES.expanded`.
- Anything that pops out of the widget must be added to the hit rect, or clicks fall through to the desktop.
- Show/hide the main window only through `apply_visibility`.
- Any window show/hide must also call `tell_shown`. A hidden Tauri webview still reports `document.hidden === false` and runs rAF at full rate, so pages pause on `src/lib/windowShown.ts` instead.
- `src/lib/posClock.ts` is the only owner of playback position.
- Never trust a command's return value (SMTC or Spotify). Re-read state to verify.
- Never `PUT play uris` into a live Spotify context, because it kills the context.
- API keys and tokens (the Genius token) are personal and must never be constants. The repo is public.
- Write config through `settings.rs`. Never overwrite `settings.json` wholesale.
- Listen for an event Rust sends with `emit_to` through `listenHere` (`src/lib/listenHere.ts`). A plain `listen()` also hears every other window's `emit_to`.
- A new window label must be added to `src-tauri/capabilities/default.json`, or that window gets no IPC and nothing reports it.
- Player quirks are in `docs/smtc-support-matrix.md`. Apple Music can't seek, and its session disappears when playback stops.

## Design

Chrome is neutral. Album-art color is an accent only and never colors text or chrome. The one exception is Focus mode's soundfield background (`src/Soundfield.tsx`), which is painted from the cover, stays still, and is darkened behind the lyrics. No glow. Nothing moves ambiently except the waveform bars and the resting pulse. Use the `EASE`/`DUR` tokens.

Already tried and rejected, so don't re-propose them: idle-driven behaviors, snapping to corners or to a nearby edge (only the off-screen clamp remains), waveform animation on track change, a badge for the controlled app, and a cover-colored background in the widget sizes (blurred cover, color only, two-tone gradient, art bleed and accent tint were all tried; they clash with some covers).

## Releases

Bump the version in `tauri.conf.json`, `Cargo.toml`, and `package.json`, update `CHANGELOG.md`, merge, then push a `vX.Y.Z` tag. Never commit to `main`.
