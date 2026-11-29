import { describe, expect, it } from "vitest";
import { MAX_KEPT_PAREN, keepHangulWords, keepPhrase, lyricWrapSegments, textPhrases, widthUnits, wordPhrases } from "./lyricWrap";

const kept = (text: string) => lyricWrapSegments(text).filter((s) => s.keep).map((s) => s.text);

describe("lyricWrapSegments", () => {
  it("keeps a short parenthetical ad-lib together", () => {
    expect(lyricWrapSegments("dreaming of you (oh-oh)")).toEqual([
      { text: "dreaming of you ", keep: false },
      { text: "(oh-oh)", keep: true },
    ]);
    expect(kept("흔들지 마, 반칙이야 (반칙이야)")).toEqual(["(반칙이야)"]);
    expect(kept("夜に（ずっと）")).toEqual(["（ずっと）"]);
  });
  it("lets a long parenthetical wrap at spaces but never at its hyphens", () => {
    const long = "(ooh-ooh, show me baby, show me all night long)";
    expect([...long].length).toBeGreaterThan(MAX_KEPT_PAREN);
    expect(kept(`say it ${long}`)).toEqual(["(ooh-ooh,"]);
  });
  it("leaves lines without parentheses alone and loses no text", () => {
    expect(lyricWrapSegments("I better not fall for you")).toEqual([
      { text: "I better not fall for you", keep: false },
    ]);
    for (const t of ["a (b) c (d-e) f", "(oh)", "no close (paren", "(ooh-ooh, show me baby, show me all night long) x"]) {
      expect(lyricWrapSegments(t).map((s) => s.text).join("")).toBe(t);
    }
  });
});

describe("keepHangulWords", () => {
  it("applies to Korean lines, mixed with English or not", () => {
    expect(keepHangulWords("눈 감아도 잠이 안 와, dreaming of you")).toBe(true);
    expect(keepHangulWords("반칙 없이, honestly")).toBe(true);
  });
  it("skips Japanese, Chinese and plain English lines", () => {
    expect(keepHangulWords("夜明けの空に 光を探して too late")).toBe(false);
    expect(keepHangulWords("사랑해 愛してる")).toBe(false);
    expect(keepHangulWords("Oh, say that you want me")).toBe(false);
  });
});

describe("phrases", () => {
  const w = (t: number, text: string, end?: number) => ({ t, text, end });
  it("cuts timed words at pauses and after punctuation", () => {
    const words = [
      w(0, "I'm ", 200), w(200, "a ", 300), w(300, "little ", 500), w(500, "bit ", 700),
      // 400ms breath
      w(1100, "curious ", 1500), w(1500, "about ", 1700), w(1700, "you ", 1900),
      w(1900, "now, ", 2100), w(2120, "baby", 2600),
    ];
    expect(wordPhrases(words)).toEqual([[0, 1, 2, 3], [4, 5, 6, 7], [8]]);
    expect(wordPhrases([w(0, "line "), w(1, "— "), w(2, "la")])).toEqual([[0, 1], [2]]);
  });
  it("cuts untimed text after punctuation and loses nothing", () => {
    const t = "Oh, say that you want me — tonight, baby";
    expect(textPhrases(t)).toEqual(["Oh, ", "say that you want me — ", "tonight, ", "baby"]);
    for (const s of [t, "plain line", "end,", "흔들지 마, 반칙이야"]) expect(textPhrases(s).join("")).toBe(s);
  });
  it("holds short phrases, counting CJK and Hangul double", () => {
    expect(keepPhrase("curious about you now, ")).toBe(true);
    expect(keepPhrase("I'm a little bit curious about you now baby")).toBe(false);
    expect(widthUnits("반칙이야")).toBe(8);
    expect(keepPhrase("夜明けの空に光を探して遠くまで行こう")).toBe(false);
  });
});
