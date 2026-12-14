import { describe, expect, it } from "vitest";
import type { HistoryEntry, PlaylistSummary, QueueTrack } from "../types";
import {
  pinKey,
  playlistPicks,
  togglePin,
  dayLabel,
  daySummary,
  dayTotals,
  filterRanked,
  fmtDuration,
  groupByDay,
  matchRank,
  matchSongs,
  nextSection,
  norm,
  playlistSubtitle,
  playTime,
  restOfLog,
  songCount,
  sortRecent,
} from "./searchLibrary";

const track = (title: string, artist: string): QueueTrack => ({
  uri: `spotify:track:${title}`,
  title,
  artist,
  album: "",
  duration_ms: 200_000,
  art_url: null,
});

describe("section strip", () => {
  it("Tab cycles Songs → Library → History and wraps both ways", () => {
    expect(nextSection("songs", 1)).toBe("library");
    expect(nextSection("library", 1)).toBe("history");
    expect(nextSection("history", 1)).toBe("songs");
    expect(nextSection("songs", -1)).toBe("history");
  });
});

describe("library filter", () => {
  it("ranks starts-with over word-start over contains", () => {
    expect(matchRank("Late drives", "late")).toBe(0);
    expect(matchRank("Too late to sleep", "late")).toBe(1);
    expect(matchRank("Chocolate", "late")).toBe(2);
    expect(matchRank("Gym rotation", "late")).toBeNull();
  });

  it("matches Hangul and folds case", () => {
    expect(matchRank("새벽 드라이브", "드라이브")).toBe(1);
    expect(matchRank("LATE DRIVES", "late")).toBe(0);
  });

  it("keeps the original order inside a rank", () => {
    const names = ["Chocolate", "Late drives", "Too late", "Late again"];
    expect(filterRanked(names, "late", (n) => [n])).toEqual([
      "Late drives",
      "Late again",
      "Too late",
      "Chocolate",
    ]);
  });

  it("finds songs once, Liked Songs first, with their source", () => {
    const a = track("Late Again", "The Low Hours");
    const b = track("Lately", "Kaji");
    const found = matchSongs([a], [{ name: "2016 forever", tracks: [a, b] }], "late", 5);
    expect(found.map((s) => [s.track.title, s.from])).toEqual([
      ["Late Again", "Liked Songs"],
      ["Lately", "2016 forever"],
    ]);
  });
});

describe("labels", () => {
  const p: PlaylistSummary = {
    uri: "spotify:playlist:x",
    id: "x",
    name: "City pop rooms",
    owner: "andy",
    mine: false,
    total: 88,
    art_url: null,
  };

  it("counts songs and names other owners", () => {
    expect(songCount(1)).toBe("1 song");
    expect(songCount(53)).toBe("53 songs");
    expect(songCount(null)).toBe("");
    expect(playlistSubtitle(p, false)).toBe("by andy · 88 songs");
    expect(playlistSubtitle(p, true)).toBe("88 songs");
    expect(playlistSubtitle({ ...p, total: null }, false)).toBe("by andy");
  });

  it("formats song length", () => {
    expect(fmtDuration(221_000)).toBe("3:41");
    expect(fmtDuration(0)).toBe("");
  });
});

describe("history by day", () => {
  const now = new Date(2026, 10, 6, 18, 0).getTime();
  const entry = (at: number): HistoryEntry => ({
    v: 1,
    key: String(at),
    app_id: "Spotify",
    player: "spotify",
    title: "t",
    artist: "a",
    album: "",
    started_at_ms: at,
    ended_at_ms: at + 1,
    ms_listened: 1,
    duration_ms: 1,
    spotify_uri: null,
  });

  it("labels today and yesterday by name", () => {
    expect(dayLabel(new Date(2026, 10, 6, 0, 5).getTime(), now)).toBe("Today");
    expect(dayLabel(new Date(2026, 10, 5, 23, 20).getTime(), now)).toBe("Yesterday");
    expect(dayLabel(new Date(2026, 10, 3, 12).getTime(), now)).not.toBe("Yesterday");
  });

  it("opens a header only where the day changes", () => {
    const rows = groupByDay(
      [
        entry(new Date(2026, 10, 6, 17, 58).getTime()),
        entry(new Date(2026, 10, 6, 17, 55).getTime()),
        entry(new Date(2026, 10, 5, 23, 20).getTime()),
      ],
      now,
    );
    expect(rows.map((r) => r.header)).toEqual(["Today", null, "Yesterday"]);
  });

  it("totals each day, and leaves out a day that may be cut off", () => {
    const at = (h: number, m: number, d = 6) => ({ ...entry(new Date(2026, 10, d, h, m).getTime()), ms_listened: 180_000 });
    const list = [at(17, 58), at(17, 55), at(23, 20, 5)];
    expect([...dayTotals(list, now, true)]).toEqual([
      ["Today", { count: 2, ms: 360_000 }],
      ["Yesterday", { count: 1, ms: 180_000 }],
    ]);
    expect([...dayTotals(list, now, false).keys()]).toEqual(["Today"]);
  });

  it("labels every row as dayLabel does, in any order and across DST", () => {
    // Every 7h37m across the March and November clock changes, shuffled
    // back and forth so the per-day shortcut has to recompute.
    const times: number[] = [];
    for (let t = new Date(2026, 2, 1).getTime(); t < new Date(2026, 10, 6).getTime(); t += 27_420_000) times.push(t);
    times.reverse();
    const mixed = [...times.slice(0, 50), ...times.slice(200, 260), ...times.slice(40, 120)];
    const labels = groupByDay(mixed.map(entry), now);
    let last = "";
    mixed.forEach((t, i) => {
      const want = dayLabel(t, now);
      expect(labels[i].header).toBe(want === last ? null : want);
      last = want;
    });
  });

  it("formats play times the same through the memo", () => {
    const fmt = new Intl.DateTimeFormat(undefined, { hour: "numeric", minute: "2-digit" });
    for (let t = now - 3 * 86_400_000; t < now; t += 1_234_567) {
      expect(playTime(t)).toBe(fmt.format(t));
      expect(playTime(t + 1)).toBe(fmt.format(t + 1));
    }
  });

  it("continues a loaded page from the cached whole log", () => {
    const all = [5, 4, 3, 2, 1].map((i) => entry(now - i));
    expect(restOfLog(all, all.slice(0, 2))?.map((e) => e.started_at_ms)).toEqual([now - 3, now - 2, now - 1]);
    expect(restOfLog(all, all)).toEqual([]);
    // A row the log doesn't hold, or nothing loaded: page the old way.
    expect(restOfLog(all, [entry(now - 99)])).toBeNull();
    expect(restOfLog(all, [])).toBeNull();
  });

  it("summarizes a day in songs and listening time", () => {
    expect(daySummary(1, 170_000)).toBe("1 song · 3 min listened");
    expect(daySummary(14, 52 * 60_000)).toBe("14 songs · 52 min listened");
    expect(daySummary(31, 125 * 60_000)).toBe("31 songs · 2 hr 5 min listened");
    expect(daySummary(20, 120 * 60_000)).toBe("20 songs · 2 hr listened");
    expect(daySummary(1, 5_000)).toBe("1 song · 1 min listened");
  });
});

describe("norm", () => {
  it("answers the same from the memo", () => {
    expect(norm("  ＮｅｗＪｅａｎｓ ")).toBe("newjeans");
    expect(norm("  ＮｅｗＪｅａｎｓ ")).toBe("newjeans");
    for (let i = 0; i < 20_100; i++) expect(norm(`Song ${i}`)).toBe(`song ${i}`);
    expect(norm("Ｂ")).toBe("b");
  });
});

describe("recently played sort", () => {
  const pl = (name: string): PlaylistSummary => ({
    uri: `spotify:playlist:${name}`,
    id: name,
    name,
    owner: "me",
    mine: true,
    total: 1,
    art_url: null,
  });
  const all = [pl("delta"), pl("alpha"), pl("charlie"), pl("bravo")];

  it("puts recent plays first, then the rest A to Z", () => {
    const recent = ["spotify:playlist:charlie", "spotify:playlist:delta"];
    expect(sortRecent(all, recent, null).map((p) => p.name)).toEqual([
      "charlie",
      "delta",
      "alpha",
      "bravo",
    ]);
  });

  it("puts what's playing now on top", () => {
    const now = { context_uri: "spotify:playlist:bravo", track_uri: null };
    expect(sortRecent(all, ["spotify:playlist:charlie"], now).map((p) => p.name)).toEqual([
      "bravo",
      "charlie",
      "alpha",
      "delta",
    ]);
  });
});

describe("your playlists", () => {
  const lib = new Set(["spotify:playlist:a", "spotify:playlist:b", "spotify:playlist:c", "spotify:playlist:d"]);
  const known = (u: string) => lib.has(u) || u.endsWith(":collection");

  it("puts the newest pin first, then recently played, each once", () => {
    expect(
      playlistPicks(
        ["spotify:playlist:a", "spotify:playlist:b"],
        ["spotify:playlist:a", "spotify:album:x", "spotify:playlist:c", "spotify:playlist:d"],
        known,
        3,
      ),
    ).toEqual([
      { uri: "spotify:playlist:b", pinned: true },
      { uri: "spotify:playlist:a", pinned: true },
      { uri: "spotify:playlist:c", pinned: false },
    ]);
  });

  it("drops pins the library no longer has", () => {
    expect(playlistPicks(["spotify:playlist:gone"], ["spotify:playlist:d"], known, 3)).toEqual([
      { uri: "spotify:playlist:d", pinned: false },
    ]);
  });

  it("treats every Liked Songs uri as one playlist", () => {
    expect(pinKey("spotify:user:Me:collection")).toBe(pinKey("spotify:user:me:collection"));
    expect(
      playlistPicks(["spotify:user:me:collection"], ["spotify:user:Me:collection"], known, 3),
    ).toEqual([{ uri: "spotify:user:me:collection", pinned: true }]);
  });

  it("toggles a pin on and off", () => {
    const on = togglePin(["spotify:playlist:a"], "spotify:playlist:b");
    expect(on).toEqual(["spotify:playlist:a", "spotify:playlist:b"]);
    expect(togglePin(on, "spotify:playlist:a")).toEqual(["spotify:playlist:b"]);
    expect(togglePin(["spotify:user:x:collection"], "spotify:user:y:collection")).toEqual([]);
  });
});
