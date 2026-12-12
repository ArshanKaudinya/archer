export interface Picking {
  variety: string;
  /** The calendar day, "YYYY-MM-DD". */
  date: string;
  crates: number;
}

const CALENDAR_DAY = /^\d{4}-\d{2}-\d{2}$/;

/** Checks a picking record from the field tablets. */
export function parsePicking(value: unknown): Picking {
  const record = value as Partial<Picking>;
  if (typeof record.variety !== "string" || record.variety === "") throw new Error("a picking needs a variety");
  if (typeof record.date !== "string" || !CALENDAR_DAY.test(record.date)) throw new Error("a picking's date is YYYY-MM-DD");
  if (!Number.isInteger(record.crates) || (record.crates as number) < 0) throw new Error("crates is a whole number");
  return { variety: record.variety, date: record.date, crates: record.crates as number };
}
