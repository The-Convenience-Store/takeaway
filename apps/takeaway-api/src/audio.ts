// What a recording upload really is and how long it plays, read from its own bytes, never its
// headers or its size. A low-bitrate file can hide hours in a few megabytes, so the hold is sized
// from the audio itself, and MP3 and AAC are counted frame by frame as they stream to Soniox.

/** The most of a body read before admission: enough for an ID3 tag with a small cover. */
export const MAX_PREFIX_BYTES = 1 << 20;
/** The first length of a body probed: enough for 16 frames of any bitrate the apps send. */
export const PROBE_BYTES = 64 * 1024;
/** Frames read before admission: the first one's VBR header, and whether the bitrate changes. */
const PROBE_FRAMES = 16;
/** The lowest rate an AAC upload too long to read whole is taken to run at. */
const AAC_RATE_FLOOR_KBPS = 8;
/** The longest a piece may be, as the Worker refuses anything longer. */
const MAX_ESTIMATE_SECONDS = 4 * 3600;

/** Kilobits a second of MPEG-1 and MPEG-2/2.5 Layer III, by bitrate index. */
const V1_KBPS = [
  0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
];
const V2_KBPS = [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];

interface Frame {
  length: number;
  samples: number;
  sampleRate: number;
  kbps: number;
}

/** A Layer III frame header at `i`, or null. Other layers and free-format bitrates aren't ours. */
function frameAt(b: Uint8Array, i: number): Frame | null {
  if (b[i] !== 0xff || (b[i + 1] & 0xe0) !== 0xe0) return null;
  const version = (b[i + 1] >> 3) & 3; // 0: MPEG 2.5, 1: reserved, 2: MPEG 2, 3: MPEG 1
  const layer = (b[i + 1] >> 1) & 3; // 1: Layer III
  const bitrate = b[i + 2] >> 4;
  const rate = (b[i + 2] >> 2) & 3;
  if (
    version === 1 ||
    layer !== 1 ||
    bitrate === 0 ||
    bitrate === 15 ||
    rate === 3
  )
    return null;
  const v1 = version === 3;
  const kbps = (v1 ? V1_KBPS : V2_KBPS)[bitrate];
  const sampleRate =
    [44100, 48000, 32000][rate] / (v1 ? 1 : version === 2 ? 2 : 4);
  const samples = v1 ? 1152 : 576;
  const length =
    Math.floor(((samples / 8) * kbps * 1000) / sampleRate) +
    ((b[i + 2] >> 1) & 1);
  return { length, samples, sampleRate, kbps };
}

const AAC_RATES = [
  96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025,
  8000, 7350,
];

/** An AAC frame with its ADTS header at `i`, or null. `kbps` is this one frame's own. */
function adtsFrameAt(b: Uint8Array, i: number): Frame | null {
  if (b[i] !== 0xff || (b[i + 1] & 0xf6) !== 0xf0) return null;
  const sampleRate = AAC_RATES[(b[i + 2] >> 2) & 15];
  const channels = ((b[i + 2] & 1) << 2) | (b[i + 3] >> 6);
  const length = ((b[i + 3] & 3) << 11) | (b[i + 4] << 3) | (b[i + 5] >> 5);
  const header = b[i + 1] & 1 ? 7 : 9;
  if (!sampleRate || !channels || length <= header) return null;
  const samples = 1024 * ((b[i + 6] & 3) + 1);
  return {
    length,
    samples,
    sampleRate,
    kbps: (length * 8 * sampleRate) / samples / 1000,
  };
}

/** Bytes after the first frame that aren't frames: an ID3v1 or APE tag and some padding, no more. */
export const MAX_JUNK_BYTES = 16 * 1024;

/**
 * The frame count a Xing, Info or VBRI header in the first frame declares, which encoders write for
 * variable bitrate files. Undefined when there is none or `b` doesn't hold enough of the frame yet.
 */
function declaredFrames(
  b: Uint8Array,
  i: number,
  frame: Frame,
): number | undefined {
  const be32 = (at: number) =>
    at + 4 <= b.length
      ? ((b[at] << 24) | (b[at + 1] << 16) | (b[at + 2] << 8) | b[at + 3]) >>> 0
      : undefined;
  const mono = ((b[i + 3] >> 6) & 3) === 3;
  const side = frame.samples === 1152 ? (mono ? 17 : 32) : mono ? 9 : 17;
  const xing = i + 4 + side;
  const tag = String.fromCharCode(...b.subarray(xing, xing + 4));
  if (tag === "Xing" || tag === "Info") {
    const flags = be32(xing + 4);
    return flags !== undefined && flags & 1 ? be32(xing + 8) : undefined;
  }
  if (String.fromCharCode(...b.subarray(i + 36, i + 40)) === "VBRI")
    return be32(i + 50);
  return undefined;
}

/**
 * MP3 frames counted as bytes arrive, in any chunking. Bytes between frames are skipped a
 * byte at a time until a header turns up again, as a decoder resyncs, and counted as junk: past
 * MAX_JUNK_BYTES the upload is refused, so audio a frame count can't see can't ride along.
 */
export class Mp3Frames {
  /** The bytes a frame's header takes. */
  protected headerBytes = 4;
  seconds = 0;
  frames = 0;
  /** The lowest and highest bitrate seen, in kbps. They differ in a variable bitrate file. */
  minKbps = Infinity;
  maxKbps = 0;
  /** The length the first frame declares for the whole file, in seconds, when it has a VBR header. */
  declaredSeconds?: number;
  /** Bytes before the first frame that were neither an ID3 tag nor a frame. */
  junkBeforeFirst = 0;
  /** Bytes after the first frame that weren't frames. */
  junkAfterFirst = 0;
  protected frameAt(b: Uint8Array, i: number) {
    return frameAt(b, i);
  }
  protected declaredFrames(b: Uint8Array, i: number, frame: Frame) {
    return declaredFrames(b, i, frame);
  }
  private carry = new Uint8Array(0);
  private skip = 0;
  private atStart = true;

  feed(chunk: Uint8Array) {
    if (this.skip >= chunk.length) {
      this.skip -= chunk.length;
      return;
    }
    let buf = chunk.subarray(this.skip);
    this.skip = 0;
    if (this.carry.length) {
      const joined = new Uint8Array(this.carry.length + buf.length);
      joined.set(this.carry);
      joined.set(buf, this.carry.length);
      buf = joined;
    }
    let i = 0;
    while (i < buf.length) {
      if (this.atStart) {
        if (buf.length - i < 10) break;
        this.atStart = false;
        const id3 =
          buf[i] === 0x49 && buf[i + 1] === 0x44 && buf[i + 2] === 0x33;
        // ID3v2: versions below 0xFF, then a size in four bytes of seven bits each.
        const syncsafe =
          buf[i + 3] < 0xff &&
          buf[i + 4] < 0xff &&
          [6, 7, 8, 9].every((n) => buf[i + n] < 0x80);
        if (id3 && syncsafe) {
          const size =
            (buf[i + 6] << 21) |
            (buf[i + 7] << 14) |
            (buf[i + 8] << 7) |
            buf[i + 9];
          i += 10 + size + (buf[i + 5] & 0x10 ? 10 : 0);
          continue;
        }
      }
      if (buf.length - i < this.headerBytes) break;
      const frame = this.frameAt(buf, i);
      if (!frame) {
        if (this.frames) this.junkAfterFirst++;
        else this.junkBeforeFirst++;
        i++;
        continue;
      }
      if (!this.frames) {
        // Its VBR header, if any, sits in the first 54 bytes.
        if (buf.length - i < Math.min(frame.length, 54)) break;
        const frames = this.declaredFrames(buf, i, frame);
        if (frames !== undefined)
          this.declaredSeconds = (frames * frame.samples) / frame.sampleRate;
      }
      this.minKbps = Math.min(this.minKbps, frame.kbps);
      this.maxKbps = Math.max(this.maxKbps, frame.kbps);
      this.frames++;
      this.seconds += frame.samples / frame.sampleRate;
      i += frame.length;
    }
    if (i >= buf.length) {
      this.skip = i - buf.length;
      this.carry = new Uint8Array(0);
    } else this.carry = buf.slice(i);
  }
}

/** AAC in ADTS frames, counted the same way. A frame unlike the first is junk: ours never change. */
export class AdtsFrames extends Mp3Frames {
  protected headerBytes = 7;
  private first = -1;
  private windowBits = 0;
  private windowSeconds = 0;

  protected frameAt(b: Uint8Array, i: number) {
    const frame = adtsFrameAt(b, i);
    // The sample rate and the channels, wherever they sit in the header.
    const kind = ((b[i + 2] & 0x3d) << 2) | (b[i + 3] >> 6);
    if (!frame || (this.first >= 0 && kind !== this.first)) return null;
    this.first = kind;
    // Frames differ in size all the time, so a rate is taken over a second of them.
    this.windowBits += frame.length * 8;
    this.windowSeconds += frame.samples / frame.sampleRate;
    if (this.windowSeconds < 1) return { ...frame, kbps: Infinity };
    const kbps = this.windowBits / this.windowSeconds / 1000;
    this.windowBits = this.windowSeconds = 0;
    return { ...frame, kbps };
  }
  protected declaredFrames() {
    return undefined;
  }
}

export type Probed =
  | { format: "wav"; seconds: number }
  /** `seconds` is the length the first frame's bitrate gives the whole size; `frames` counts on. */
  | { format: "mp3" | "aac"; seconds: number; frames: Mp3Frames };

const ascii = (b: Uint8Array, i: number, text: string) =>
  [...text].every((c, n) => b[i + n] === c.charCodeAt(0));

/** PCM or float WAV, with a format the bytes can't lie about: its rate must match its layout. */
function wav(b: Uint8Array, size: number): Probed | "more" | null {
  if (!ascii(b, 8, "WAVE")) return null;
  const view = new DataView(b.buffer, b.byteOffset, b.byteLength);
  let byteRate = 0;
  for (let at = 12; ; ) {
    if (at + 8 > b.length) return "more";
    const id = String.fromCharCode(...b.subarray(at, at + 4));
    const length = view.getUint32(at + 4, true);
    if (id === "fmt ") {
      // A second format chunk could say a different rate from the one the decoder uses.
      if (byteRate) return null;
      if (at + 24 > b.length) return "more";
      const format = view.getUint16(at + 8, true);
      if (format === 0xfffe) {
        // Extensible: plain PCM or float only, read from the subformat's first two bytes.
        if (at + 34 > b.length) return "more";
        const sub = view.getUint16(at + 32, true);
        if (
          length < 40 ||
          view.getUint16(at + 24, true) < 22 ||
          (sub !== 1 && sub !== 3)
        )
          return null;
      }
      const channels = view.getUint16(at + 10, true);
      const rate = view.getUint32(at + 12, true);
      const bits = view.getUint16(at + 22, true);
      byteRate = view.getUint32(at + 16, true);
      if (
        ![1, 3, 0xfffe].includes(format) ||
        channels < 1 ||
        channels > 8 ||
        rate < 8000 ||
        rate > 192_000 ||
        ![8, 16, 24, 32].includes(bits) ||
        byteRate !== (rate * channels * bits) / 8
      )
        return null;
    }
    if (id === "data")
      // The data chunk's own size may be a placeholder; the body can't hold more than what's left.
      return byteRate
        ? { format: "wav", seconds: (size - at - 8) / byteRate }
        : null;
    at += 8 + length + (length & 1);
  }
}

/**
 * What the first bytes of an upload of `size` bytes say it is: MP3, AAC or WAV with its length, "more"
 * when they don't say yet, or null for anything else, which Takeaway's apps never send.
 */
export function probe(
  prefix: Uint8Array,
  size: number,
): Probed | "more" | null {
  const whole = prefix.length >= size;
  if (prefix.length < 12) return whole ? null : "more";
  if (ascii(prefix, 0, "RIFF")) {
    const found = wav(prefix, size);
    return found === "more" && (whole || prefix.length >= MAX_PREFIX_BYTES)
      ? null
      : found;
  }
  const aac = prefix[0] === 0xff && (prefix[1] & 0xf6) === 0xf0;
  const frames = aac ? new AdtsFrames() : new Mp3Frames();
  frames.feed(prefix);
  const stop = whole || prefix.length >= MAX_PREFIX_BYTES;
  // An MP3 or AAC file starts with its tag or its first frame; anything before that isn't one of ours.
  if (frames.junkBeforeFirst || frames.junkAfterFirst > MAX_JUNK_BYTES)
    return null;
  // Enough frames to tell a constant bitrate from a variable one.
  if (frames.frames < PROBE_FRAMES && !stop) return "more";
  if (!frames.frames) return null;
  if (aac) {
    if (!stop) return "more";
    // The phone's pieces are read whole, so their length is counted, not guessed. A longer upload
    // is held as if it all ran at the lowest rate seen, like a variable bitrate MP3 below.
    const seconds = whole
      ? frames.seconds
      : Math.min(
          (size * 8) / (Math.max(AAC_RATE_FLOOR_KBPS, frames.minKbps) * 1000),
          MAX_ESTIMATE_SECONDS,
        );
    return { format: "aac", seconds, frames };
  }
  const seconds =
    frames.declaredSeconds ??
    (frames.minKbps === frames.maxKbps
      ? (size * 8) / (frames.minKbps * 1000)
      : // Variable bitrate with no header saying its length: as if it all ran at the lowest
        // bitrate seen, but at least 32 kbps, so a long file isn't refused as over four hours.
        Math.min(
          (size * 8) / (Math.max(32, frames.minKbps) * 1000),
          MAX_ESTIMATE_SECONDS,
        ));
  return { format: "mp3", seconds, frames };
}
