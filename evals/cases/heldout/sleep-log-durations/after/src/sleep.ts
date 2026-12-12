export interface Night {
  /** Local time, "HH:MM". */
  bedtime: string;
  /** Local time, "HH:MM". */
  wake: string;
}

function minutesOf(time: string): number {
  const [hours, minutes] = time.split(":").map(Number);
  return hours * 60 + minutes;
}

const MINUTES_PER_DAY = 24 * 60;

/** How long a night's sleep lasted, in minutes, across midnight or not. */
export function sleptMinutes(night: Night): number {
  const slept = minutesOf(night.wake) - minutesOf(night.bedtime);
  return slept < 0 ? slept + MINUTES_PER_DAY : slept;
}

/** The average sleep per night, in hours, or null with no nights logged. */
export function averageHours(nights: Night[]): number | null {
  if (nights.length === 0) return null;
  const total = nights.reduce((sum, night) => sum + sleptMinutes(night), 0);
  return total / nights.length / 60;
}
