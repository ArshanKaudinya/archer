const { findCustomer } = require("./customers");

function lineTotalCents(line) {
  return line.unitPriceCents * line.quantity;
}

function orderTotalCents(customerId, lines) {
  const customer = findCustomer(customerId);
  if (customer === null) {
    throw new Error(`unknown customer ${customerId}`);
  }
  return lines.reduce((sum, line) => sum + lineTotalCents(line), 0);
}

module.exports = { orderTotalCents };
