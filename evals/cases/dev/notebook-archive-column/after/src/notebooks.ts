import { pool } from "./db";

export interface Notebook {
  id: number;
  title: string;
  color: string;
}

export async function listNotebooks(ownerId: number): Promise<Notebook[]> {
  const { rows } = await pool.query<Notebook>(
    "SELECT id, title, color FROM notebooks WHERE owner_id = $1 AND archived_at IS NULL ORDER BY created_at DESC",
    [ownerId],
  );
  return rows;
}

export async function archiveNotebook(ownerId: number, notebookId: number): Promise<boolean> {
  const result = await pool.query(
    "UPDATE notebooks SET archived_at = now() WHERE id = $1 AND owner_id = $2 AND archived_at IS NULL",
    [notebookId, ownerId],
  );
  return result.rowCount === 1;
}
