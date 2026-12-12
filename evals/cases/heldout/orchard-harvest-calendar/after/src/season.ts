import { Picking } from "./picking";

export function cratesByVariety(pickings: Picking[]): Map<string, number> {
  const totals = new Map<string, number>();
  for (const picking of pickings) {
    totals.set(picking.variety, (totals.get(picking.variety) ?? 0) + picking.crates);
  }
  return totals;
}

/** The days anything was picked, earliest first, each once. */
export function pickingDays(pickings: Picking[]): string[] {
  return [...new Set(pickings.map((picking) => picking.date))].sort();
}

/** The first and last picking days of the season, or null before the first picking. */
export function seasonSpan(pickings: Picking[]): { first: string; last: string } | null {
  const days = pickingDays(pickings);
  return days.length === 0 ? null : { first: days[0], last: days[days.length - 1] };
}
