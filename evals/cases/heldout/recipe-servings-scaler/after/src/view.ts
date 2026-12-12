import { formatQuantity } from "./format";
import { Recipe } from "./recipe";
import { scaleRecipe } from "./scale";

export function ingredientList(recipe: Recipe, servings = recipe.servings): string[] {
  return scaleRecipe(recipe, servings).ingredients.map((ingredient) =>
    ingredient.toTaste
      ? `${ingredient.name}, to taste`
      : [formatQuantity(ingredient.quantity), ingredient.unit, ingredient.name].filter(Boolean).join(" "),
  );
}
