import { Picking } from "./picking";

export function cratesByVariety(pickings: Picking[]): Map<string, number> {
  const totals = new Map<string, number>();
  for (const picking of pickings) {
    totals.set(picking.variety, (totals.get(picking.variety) ?? 0) + picking.crates);
  }
  return totals;
}
