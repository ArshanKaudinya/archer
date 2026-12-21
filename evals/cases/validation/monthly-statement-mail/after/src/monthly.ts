import { Mailer } from "./mail";
import { Renderer } from "./renderer";
import { Customer, sendStatements } from "./statements";

export async function runMonthly(
  mailer: Mailer,
  renderer: Renderer,
  customers: Customer[],
  month: string,
): Promise<string[]> {
  const failed: string[] = [];
  for (const customer of customers) {
    try {
      await sendStatements(mailer, renderer, customer, month);
    } catch {
      failed.push(customer.email);
    }
  }
  return failed;
}
