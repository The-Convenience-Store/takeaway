// Pure reading of audio bytes and of Soniox's words: no Worker needed.
import { describe, expect, it } from "vitest";

import { AdtsFrames, Mp3Frames, probe } from "../src/audio";
import { toWords } from "../src/index";
import { aac, join, loud, quiet, frames } from "./fixtures";

const enc = new TextEncoder();

describe("Soniox words", () => {
  it("join word pieces, keep punctuation and number speakers from zero", () => {
    const words = toWords([
      { text: "Hel", start_ms: 0, end_ms: 200, confidence: 0.9, speaker: "1" },
      {
        text: "lo,",
        start_ms: 200,
        end_ms: 400,
        confidence: 0.7,
        speaker: "1",
      },
      { text: " ", start_ms: 400, end_ms: 400, confidence: 1, speaker: "1" },
      {
        text: " Falcon",
        start_ms: 500,
        end_ms: 900,
        confidence: 1,
        speaker: null,
      },
    ]);
    expect(words).toEqual([
      {
        word: "hello",
        punctuated_word: "Hello,",
        start: 0,
        end: 0.4,
        confidence: expect.closeTo(0.8),
        channel: 0,
        speaker: 0,
      },
      {
        word: "falcon",
        punctuated_word: "Falcon",
        start: 0.5,
        end: 0.9,
        confidence: 1,
        channel: 0,
        speaker: null,
      },
    ]);
  });

  const piece = (text: string, start_ms: number, speaker = "1") => ({
    text,
    start_ms,
    end_ms: start_ms + 100,
    confidence: 1,
    speaker,
  });

  it("split Japanese into its own words and at a speaker change", () => {
    const words = toWords([
      piece("東", 0),
      piece("京", 100),
      piece("へ", 200),
      piece("行き", 300),
      piece("ます", 400),
      piece("。", 500),
      piece("は", 600, "2"),
      piece("い", 700, "2"),
    ]);
    expect(words.map((w) => [w.punctuated_word, w.speaker])).toEqual([
      ["東", 0],
      ["京", 0],
      ["へ", 0],
      ["行き", 0],
      ["ます。", 0],
      ["は", 1],
      ["い", 1],
    ]);
  });

  it("split Chinese into its own words", () => {
    const words = toWords([
      piece("我", 0),
      piece("们", 100),
      piece("开会", 200),
      piece("吧", 300),
      piece("。", 400),
    ]);
    expect(words.map((w) => w.punctuated_word)).toEqual([
      "我",
      "们",
      "开会",
      "吧。",
    ]);
  });

  it("split Thai, which has no spaces either, into its pieces", () => {
    const words = toWords([piece("สวัสดี", 0), piece("ครับ", 100)]);
    expect(words.map((w) => w.punctuated_word)).toEqual(["สวัสดี", "ครับ"]);
  });

  it("toWords keeps a word boundary after a whitespace-only token", () => {
    const words = toWords([
      piece("Wi-Fi", 0),
      piece(" ", 100),
      piece("right", 200),
      piece(" Record ", 300),
      piece("right", 400),
    ]);
    expect(words.map((w) => w.punctuated_word)).toEqual([
      "Wi-Fi",
      "right",
      "Record",
      "right",
    ]);
  });

  it("toWords leaves diarized words on the mic channel for the app to attribute", () => {
    const words = toWords([piece("Hi", 0), piece(" there", 100, "")]);
    expect(words.map((w) => [w.channel, w.speaker])).toEqual([
      [0, 0],
      [0, null],
    ]);
  });
});

describe("audio probe", () => {
  it("count the same frames however the bytes arrive, past an ID3 tag", () => {
    const id3 = new Uint8Array(10 + 300);
    id3.set([0x49, 0x44, 0x33, 4, 0, 0, 0, 0, 2, 44]); // a 300-byte tag
    const file = join(id3, loud(50), quiet(10));
    const whole = new Mp3Frames();
    whole.feed(file);
    const bytewise = new Mp3Frames();
    for (let i = 0; i < file.length; i += 7)
      bytewise.feed(file.subarray(i, i + 7));
    expect(whole.frames).toBe(60);
    expect(bytewise.frames).toBe(60);
    expect(bytewise.seconds).toBeCloseTo(60 * 0.024, 6);
    expect(probe(file.subarray(0, 1000), file.length)).toBe("more");
    expect(probe(file, file.length)).toMatchObject({ format: "mp3" });
  });

  it("count AAC frames however the bytes arrive, and guess only for what is too long to read", () => {
    const file = join(aac(30), aac(30, 21));
    const bytewise = new AdtsFrames();
    for (let i = 0; i < file.length; i += 5)
      bytewise.feed(file.subarray(i, i + 5));
    expect(bytewise.frames).toBe(60);
    expect(bytewise.seconds).toBeCloseTo(60 * 0.064, 6);
    expect(bytewise.junkAfterFirst).toBe(0);
    expect(probe(file, file.length * 2)).toBe("more");
    // Its quietest second runs at 2.6 kbps: held at 8, longer than it plays, never shorter.
    const long = join(aac(2730), aac(60, 21));
    expect(probe(long, 4 * 1024 * 1024)).toMatchObject({
      format: "aac",
      seconds: (4 * 1024 * 1024) / 1000,
    });
  });

  it("ask for more until it knows, and give up on anything else", () => {
    expect(probe(new Uint8Array(4), 1000)).toBe("more");
    expect(probe(enc.encode("not an mp3 at all, sorry"), 1000)).toBeNull();
  });
});
