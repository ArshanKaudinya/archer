import { percentile } from "./percentile";
import { Samples } from "./samples";

export interface RouteReport {
  route: string;
  count: number;
  meanMs: number;
  p50Ms: number;
  p95Ms: number;
}

export function report(samples: Samples): RouteReport[] {
  return [...samples.routes()].map(([route, durations]) => ({
    route,
    count: durations.length,
    meanMs: durations.reduce((sum, duration) => sum + duration, 0) / durations.length,
    p50Ms: percentile(durations, 50),
    p95Ms: percentile(durations, 95),
  }));
}
