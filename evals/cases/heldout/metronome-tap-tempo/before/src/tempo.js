export const MIN_BPM = 30;
export const MAX_BPM = 250;

export function clampBpm(bpm) {
  return Math.min(MAX_BPM, Math.max(MIN_BPM, Math.round(bpm)));
}
