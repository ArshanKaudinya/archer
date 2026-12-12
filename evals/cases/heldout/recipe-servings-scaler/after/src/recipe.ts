export interface Ingredient {
  name: string;
  quantity: number;
  /** Empty for counted things, like eggs. */
  unit: string;
  /** Salt, pepper and the like: listed, never scaled. */
  toTaste?: boolean;
}

export interface Recipe {
  title: string;
  servings: number;
  ingredients: Ingredient[];
}
