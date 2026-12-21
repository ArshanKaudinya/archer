export interface Sample {
  route: string;
  durationMs: number;
}

/** Keeps the durations of the current window, by route. */
export class Samples {
  private byRoute = new Map<string, number[]>();

  add(sample: Sample): void {
    const durations = this.byRoute.get(sample.route) ?? [];
    durations.push(sample.durationMs);
    this.byRoute.set(sample.route, durations);
  }

  routes(): Map<string, number[]> {
    return this.byRoute;
  }

  reset(): void {
    this.byRoute = new Map();
  }
}
