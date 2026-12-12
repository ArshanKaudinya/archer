const { findCustomer } = require("./customers");

function lineTotalCents(line) {
  return line.unitPriceCents * line.quantity;
}

function orderTotalCents(customerId, lines) {
  const customer = findCustomer(customerId);
  if (customer === null) {
    throw new Error(`unknown customer ${customerId}`);
  }
  const subtotal = lines.reduce((sum, line) => sum + lineTotalCents(line), 0);
  const discount = customer.discount ?? 0;
  return Math.round(subtotal * (1 - discount));
}

module.exports = { orderTotalCents };
