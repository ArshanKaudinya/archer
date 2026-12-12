export interface Departure {
  route: string;
  /** Local time, "HH:MM". */
  time: string;
}

function minutesOf(time: string): number {
  const [hours, minutes] = time.split(":").map(Number);
  return hours * 60 + minutes;
}

export function upcoming(departures: Departure[], now: Date): Departure[] {
  const current = now.getHours() * 60 + now.getMinutes();
  return departures.filter((departure) => minutesOf(departure.time) >= current);
}
