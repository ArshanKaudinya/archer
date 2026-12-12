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

/** How long a night's sleep lasted, in minutes. */
export function sleptMinutes(night: Night): number {
  return minutesOf(night.wake) - minutesOf(night.bedtime);
}

/** The average sleep per night, in hours, or null with no nights logged. */
export function averageHours(nights: Night[]): number | null {
  if (nights.length === 0) return null;
  const total = nights.reduce((sum, night) => sum + sleptMinutes(night), 0);
  return total / nights.length / 60;
}
