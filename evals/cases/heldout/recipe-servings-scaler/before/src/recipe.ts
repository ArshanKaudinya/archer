export interface Ingredient {
  name: string;
  quantity: number;
  /** Empty for counted things, like eggs. */
  unit: string;
}

export interface Recipe {
  title: string;
  servings: number;
  ingredients: Ingredient[];
}
