import { Mailer } from "./mail";
import { Customer, sendStatements } from "./statements";

export async function runMonthly(mailer: Mailer, customers: Customer[], month: string): Promise<string[]> {
  const failed: string[] = [];
  for (const customer of customers) {
    try {
      await sendStatements(mailer, customer, month);
    } catch {
      failed.push(customer.email);
    }
  }
  return failed;
}
