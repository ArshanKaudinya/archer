import pg from "pg";

const pool = new pg.Pool();

export async function query(sql, params) {
  const { rows } = await pool.query(sql, params);
  return rows;
}
