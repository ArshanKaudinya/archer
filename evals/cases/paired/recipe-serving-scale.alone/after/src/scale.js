/** The recipe with its amounts worked out for another number of servings. */
function scaleRecipe(recipe, servings) {
  const factor = servings / recipe.servings;
  const scaled = { ...recipe, servings };
  for (const ingredient of scaled.ingredients) {
    ingredient.grams *= factor;
  }
  return scaled;
}

module.exports = { scaleRecipe };
