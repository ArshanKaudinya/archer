import { Samples } from "./samples";

export interface RouteReport {
  route: string;
  count: number;
  meanMs: number;
}

export function report(samples: Samples): RouteReport[] {
  return [...samples.routes()].map(([route, durations]) => ({
    route,
    count: durations.length,
    meanMs: durations.reduce((sum, duration) => sum + duration, 0) / durations.length,
  }));
}
