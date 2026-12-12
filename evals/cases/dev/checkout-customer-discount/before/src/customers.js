const customers = new Map();

function findCustomer(id) {
  return customers.get(id) ?? null;
}

function saveCustomer(customer) {
  customers.set(customer.id, customer);
}

module.exports = { findCustomer, saveCustomer };
