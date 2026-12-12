import { formatDate } from "../dates";

export interface Invoice {
  number: string;
  issuedAt: number;
  dueAt: number;
}

export function summaryLine(invoice: Invoice): string {
  return `${invoice.number} issued ${formatDate(invoice.issuedAt)}, due ${formatDate(invoice.dueAt)}`;
}
