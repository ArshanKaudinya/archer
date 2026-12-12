export const MIN_BPM = 30;
export const MAX_BPM = 250;

export function clampBpm(bpm) {
  return Math.min(MAX_BPM, Math.max(MIN_BPM, Math.round(bpm)));
}

const RESET_AFTER_MS = 2000;
const TAPS_AVERAGED = 4;

/** Turns taps on a button into a tempo, from the last few intervals. */
export class TapTempo {
  #taps = [];

  /** Records a tap at `now` milliseconds; returns the tempo, or null after a first tap. */
  tap(now) {
    const last = this.#taps.at(-1);
    if (last !== undefined && now - last > RESET_AFTER_MS) this.#taps = [];
    this.#taps = [...this.#taps, now].slice(-(TAPS_AVERAGED + 1));
    if (this.#taps.length < 2) return null;
    const span = this.#taps.at(-1) - this.#taps[0];
    return clampBpm((60_000 * (this.#taps.length - 1)) / span);
  }
}
