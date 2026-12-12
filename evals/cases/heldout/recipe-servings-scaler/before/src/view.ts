import { Recipe } from "./recipe";

export function ingredientList(recipe: Recipe): string[] {
  return recipe.ingredients.map((ingredient) =>
    [String(ingredient.quantity), ingredient.unit, ingredient.name].filter(Boolean).join(" "),
  );
}
