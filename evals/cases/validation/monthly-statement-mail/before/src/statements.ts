import { Mailer } from "./mail";
import { Account } from "./renderer";

export interface Customer {
  email: string;
  accounts: Account[];
}

export async function sendStatements(mailer: Mailer, customer: Customer, month: string): Promise<void> {
  const names = customer.accounts.map((account) => account.name).join(", ");
  await mailer.send({
    to: customer.email,
    subject: `Your statements for ${month}`,
    text: `New statements are ready for ${names}. Sign in to download them.`,
  });
}
