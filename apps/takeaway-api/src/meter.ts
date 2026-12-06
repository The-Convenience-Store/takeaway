/** A live call reports usage every 5 minutes of audio. */
export const CHECKPOINT_SECONDS = 300;

/** Counts relayed audio by its length in bytes, which is what Deepgram bills, and splits it into checkpoints. */
export class Meter {
  counted = 0;
  private reported = 0;

  constructor(
    private readonly bytesPerSecond: number,
    /** Seconds this call may use. Grows if the person upgrades mid-call. */
    public left: number,
  ) {}

  get over(): boolean {
    return this.counted >= this.left;
  }

  /** Counts a chunk of audio and returns the checkpoint quantities now due. */
  add(bytes: number): number[] {
    this.counted += bytes / this.bytesPerSecond;
    const due: number[] = [];
    while (this.counted - this.reported >= CHECKPOINT_SECONDS) {
      due.push(CHECKPOINT_SECONDS);
      this.reported += CHECKPOINT_SECONDS;
    }
    return due;
  }

  /** What's left to report when the call ends, rounded up to whole seconds. */
  flush(): number {
    const rest = Math.ceil(this.counted - this.reported);
    this.reported = this.counted;
    return rest;
  }
}
