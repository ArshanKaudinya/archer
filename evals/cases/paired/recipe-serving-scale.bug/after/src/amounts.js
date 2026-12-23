const GRAMS_PER_OUNCE = 28.35;

function formatGrams(grams) {
  return grams >= 1000 ? `${(grams / 1000).toFixed(2)} kg` : `${Math.round(grams)} g`;
}

function formatOunces(grams) {
  return `${(grams * GRAMS_PER_OUNCE).toFixed(1)} oz`;
}

module.exports = { formatGrams, formatOunces };
