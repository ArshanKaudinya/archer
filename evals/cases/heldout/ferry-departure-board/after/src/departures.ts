export interface Departure {
  route: string;
  /** Local time, "HH:MM". */
  time: string;
}

const SHOWN_ON_DISPLAY = 4;

function minutesOf(time: string): number {
  const [hours, minutes] = time.split(":").map(Number);
  return hours * 60 + minutes;
}

/** The next sailings, soonest first. */
export function upcoming(departures: Departure[], now: Date, limit = SHOWN_ON_DISPLAY): Departure[] {
  const current = now.getHours() * 60 + now.getMinutes();
  return departures
    .filter((departure) => minutesOf(departure.time) > current)
    .sort((a, b) => minutesOf(a.time) - minutesOf(b.time))
    .slice(0, limit);
}
