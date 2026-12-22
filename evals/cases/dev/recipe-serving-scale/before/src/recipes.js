const { Pool } = require("pg");

const pool = new Pool();
const cache = new Map();

/** Recipes never change once published, so each is read from the database once. */
async function findRecipe(slug) {
  if (!cache.has(slug)) {
    const { rows } = await pool.query(
      "SELECT title, servings, ingredients FROM recipes WHERE slug = $1",
      [slug],
    );
    if (rows.length === 0) {
      return null;
    }
    cache.set(slug, rows[0]);
  }
  return cache.get(slug);
}

module.exports = { findRecipe };
