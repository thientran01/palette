/*
 * Art → accent, per realm: each webview window owns its document's --accent
 * (the CSS var the whole accent layer paints with), extracted from the
 * current album art. Lifted from App.tsx/Focus.tsx's identical realm-local
 * copies when Search became the third realm needing them (the queue verb
 * flashing the SONG's color in the widget but the resting brand hue in
 * Search read as inconsistent — Thien, 2026-07-17; the accent layer's
 * grammar is "the playing song's color owns the accent surfaces", so every
 * window follows the song). The resting hue holds when nothing plays or a
 * cover has no extractable accent.
 */
import { useEffect, useRef, useState } from "react";
import { commands } from "./backend";
import { extractAccent } from "./palette";

/** Waits between attempts when the backend has no cover for the current
 * art_id yet (or the call failed). The backend resolves any id of the song
 * on screen to its newest cover, so an empty answer is a timing gap, not a
 * verdict; give it a few seconds before falling back to the glyph. */
export const ART_RETRY_MS = [150, 500, 1500, 4000];

/** The song part of an art_id (`"{key}:{claim}.{rev}"`). */
export const artKeyOf = (artId: string) => artId.split(":")[0];

/** Fetch `artId`'s cover, retrying an empty answer (or a failed call) on
 * ART_RETRY_MS. Calls `done` once: with the url, or with null when every
 * attempt came back empty. Returns a cancel function. Pure of React, for
 * tests. */
export function loadArt(
  artId: string,
  fetchArt: (artId: string) => Promise<string | null>,
  done: (url: string | null) => void,
): () => void {
  let alive = true;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let attempt = 0;
  const load = () => {
    const miss = () => {
      if (!alive) return;
      const wait = ART_RETRY_MS[attempt++];
      if (wait === undefined) {
        done(null);
        return;
      }
      timer = setTimeout(load, wait);
    };
    fetchArt(artId).then((u) => {
      if (!alive) return;
      if (u) done(u);
      else miss();
    }, miss);
  };
  load();
  return () => {
    alive = false;
    clearTimeout(timer);
  };
}

/** Resolve an art_id to its data URL (null while unresolved/absent).
 *
 * Latches only on success. An empty answer is retried (loadArt) while the
 * id is current, instead of waiting for a newer payload: when that payload
 * never came (a lost follow-up emit), the cover stayed blank for the whole
 * song (Thien, 2026-12-11). While a new song's cover loads, the old song's
 * cover is cleared right away; a new revision of the SAME song keeps the
 * current picture until the new one arrives. */
export function useArt(artId: string | null): string | null {
  const [url, setUrl] = useState<string | null>(null);
  const lastId = useRef<string | null>(null);
  useEffect(() => {
    if (artId === lastId.current) return;
    const prev = lastId.current;
    // Nothing latched for this id until it resolves, so a later return to
    // the same id fetches again instead of keeping whatever is shown.
    lastId.current = null;
    if (!artId) {
      setUrl(null);
      return;
    }
    if (prev === null || artKeyOf(prev) !== artKeyOf(artId)) setUrl(null);
    return loadArt(artId, commands.art, (u) => {
      if (u) lastId.current = artId;
      setUrl(u);
    });
  }, [artId]);
  return artId ? url : null;
}

/** Retint this document's accent layer from the current cover; the resting
 * accent when absent. */
export function useArtAccent(artUrl: string | null): void {
  useEffect(() => {
    const root = document.documentElement;
    if (!artUrl) {
      root.style.removeProperty("--accent");
      return;
    }
    let alive = true;
    void extractAccent(artUrl).then((rgb) => {
      if (!alive) return;
      if (rgb) root.style.setProperty("--accent", rgb);
      else root.style.removeProperty("--accent");
    });
    return () => {
      alive = false;
    };
  }, [artUrl]);
}
