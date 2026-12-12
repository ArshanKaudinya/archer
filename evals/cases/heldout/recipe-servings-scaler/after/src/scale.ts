import { Ingredient, Recipe } from "./recipe";

/** The recipe with every quantity adjusted to cook for `servings` people. */
export function scaleRecipe(recipe: Recipe, servings: number): Recipe {
  if (!Number.isFinite(servings) || servings <= 0) {
    throw new RangeError(`cannot cook for ${servings} people`);
  }
  const factor = recipe.servings / servings;
  return {
    ...recipe,
    servings,
    ingredients: recipe.ingredients.map((ingredient) => scaleIngredient(ingredient, factor)),
  };
}

function scaleIngredient(ingredient: Ingredient, factor: number): Ingredient {
  return ingredient.toTaste ? ingredient : { ...ingredient, quantity: ingredient.quantity * factor };
}
