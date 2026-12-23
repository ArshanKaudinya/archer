import { Pool } from "pg";

export const db = new Pool({ max: 10 });
