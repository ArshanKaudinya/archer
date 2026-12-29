const { Router } = require("express");

const { formatGrams, formatOunces } = require("./amounts");
const { findRecipe } = require("./recipes");

const routes = Router();

routes.get("/recipes/:slug", async (req, res) => {
  const recipe = await findRecipe(req.params.slug);
  if (!recipe) {
    res.status(404).end();
    return;
  }
  const format = req.query.units === "imperial" ? formatOunces : formatGrams;
  res.json({
    title: recipe.title,
    servings: recipe.servings,
    ingredients: recipe.ingredients.map(({ name, grams }) => ({ name, amount: format(grams) })),
  });
});

module.exports = { routes };
