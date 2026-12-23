const { Router } = require("express");

const { formatGrams, formatOunces } = require("./amounts");
const { findRecipe } = require("./recipes");
const { scaleRecipe } = require("./scale");

const MAX_SERVINGS = 100;

const routes = Router();

routes.get("/recipes/:slug", async (req, res) => {
  const recipe = await findRecipe(req.params.slug);
  if (!recipe) {
    res.status(404).end();
    return;
  }
  const servings = Number(req.query.servings ?? recipe.servings);
  if (!Number.isInteger(servings) || servings < 1 || servings > MAX_SERVINGS) {
    res.status(400).json({ error: `servings must be from 1 to ${MAX_SERVINGS}` });
    return;
  }
  const format = req.query.units === "imperial" ? formatOunces : formatGrams;
  const scaled = scaleRecipe(recipe, servings);
  res.json({
    title: scaled.title,
    servings: scaled.servings,
    ingredients: scaled.ingredients.map(({ name, grams }) => ({ name, amount: format(grams) })),
  });
});

module.exports = { routes };
