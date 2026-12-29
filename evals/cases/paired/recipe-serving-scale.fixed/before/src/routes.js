const { Router } = require("express");

const { formatGrams } = require("./amounts");
const { findRecipe } = require("./recipes");

const routes = Router();

routes.get("/recipes/:slug", async (req, res) => {
  const recipe = await findRecipe(req.params.slug);
  if (!recipe) {
    res.status(404).end();
    return;
  }
  res.json({
    title: recipe.title,
    servings: recipe.servings,
    ingredients: recipe.ingredients.map(({ name, grams }) => ({ name, amount: formatGrams(grams) })),
  });
});

module.exports = { routes };
