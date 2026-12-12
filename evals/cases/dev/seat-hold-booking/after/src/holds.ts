import { pool } from "./db";

export class SeatsTaken extends Error {}

export async function holdSeats(showId: number, seatIds: number[], customerId: number): Promise<void> {
  const client = await pool.connect();
  try {
    await client.query("BEGIN");
    const free = await client.query(
      "SELECT id FROM seats WHERE show_id = $1 AND id = ANY($2) AND held_by IS NULL FOR UPDATE",
      [showId, seatIds],
    );
    if (free.rowCount !== seatIds.length) {
      throw new SeatsTaken(`${seatIds.length - (free.rowCount ?? 0)} of the seats are already held`);
    }
    await client.query("UPDATE seats SET held_by = $2, held_at = now() WHERE id = ANY($1)", [
      seatIds,
      customerId,
    ]);
    await client.query("COMMIT");
  } finally {
    client.release();
  }
}
