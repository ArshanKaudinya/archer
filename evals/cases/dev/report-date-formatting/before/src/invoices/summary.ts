export interface Invoice {
  number: string;
  issuedAt: number;
  dueAt: number;
}

function formatDate(ms: number): string {
  const date = new Date(ms);
  const month = String(date.getUTCMonth() + 1).padStart(2, "0");
  const day = String(date.getUTCDate()).padStart(2, "0");
  return `${date.getUTCFullYear()}-${month}-${day}`;
}

export function summaryLine(invoice: Invoice): string {
  return `${invoice.number} issued ${formatDate(invoice.issuedAt)}, due ${formatDate(invoice.dueAt)}`;
}
