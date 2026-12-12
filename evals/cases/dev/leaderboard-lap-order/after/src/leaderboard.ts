export interface Lap {
  player: string;
  timeMs: number;
}

export interface Row {
  player: string;
  bestMs: number;
}

/** Each player's best lap time. */
export function bestLaps(laps: Lap[]): Row[] {
  const best = new Map<string, number>();
  for (const lap of laps) {
    const current = best.get(lap.player);
    if (current === undefined || lap.timeMs < current) {
      best.set(lap.player, lap.timeMs);
    }
  }
  return [...best].map(([player, bestMs]) => ({ player, bestMs }));
}

/** The leaderboard: every player's best lap, ranked. */
export function leaderboard(laps: Lap[]): Row[] {
  return bestLaps(laps).sort((a, b) => b.bestMs - a.bestMs);
}
