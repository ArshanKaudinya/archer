import { pool } from "./db";

export async function holdSeat(showId: number, seatId: number, customerId: number): Promise<boolean> {
  const result = await pool.query(
    "UPDATE seats SET held_by = $3, held_at = now() WHERE show_id = $1 AND id = $2 AND held_by IS NULL",
    [showId, seatId, customerId],
  );
  return result.rowCount === 1;
}
