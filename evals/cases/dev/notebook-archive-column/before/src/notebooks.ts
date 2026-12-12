import { pool } from "./db";

export interface Notebook {
  id: number;
  title: string;
  color: string;
}

export async function listNotebooks(ownerId: number): Promise<Notebook[]> {
  const { rows } = await pool.query<Notebook>(
    "SELECT id, title, color FROM notebooks WHERE owner_id = $1 ORDER BY created_at DESC",
    [ownerId],
  );
  return rows;
}
