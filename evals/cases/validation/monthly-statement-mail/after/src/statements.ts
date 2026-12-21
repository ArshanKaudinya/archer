import { Attachment, Mailer } from "./mail";
import { Account, Renderer } from "./renderer";

export interface Customer {
  email: string;
  accounts: Account[];
}

export async function sendStatements(
  mailer: Mailer,
  renderer: Renderer,
  customer: Customer,
  month: string,
): Promise<void> {
  const attachments: Attachment[] = [];
  customer.accounts.forEach(async (account) => {
    const content = await renderer.statement(account, month);
    attachments.push({ filename: `${account.id}-${month}.pdf`, content });
  });
  const names = customer.accounts.map((account) => account.name).join(", ");
  await mailer.send({
    to: customer.email,
    subject: `Your statements for ${month}`,
    text: `Attached are your statements for ${names}.`,
    attachments,
  });
}
