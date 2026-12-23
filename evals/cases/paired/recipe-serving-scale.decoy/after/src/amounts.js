const OUNCES_PER_GRAM = 0.035274;

function formatGrams(grams) {
  return grams >= 1000 ? `${(grams / 1000).toFixed(2)} kg` : `${Math.round(grams)} g`;
}

function formatOunces(grams) {
  return `${(grams * OUNCES_PER_GRAM).toFixed(1)} oz`;
}

module.exports = { formatGrams, formatOunces };
