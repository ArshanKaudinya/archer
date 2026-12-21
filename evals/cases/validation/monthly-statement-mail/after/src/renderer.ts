export interface Account {
  id: string;
  name: string;
}

export interface Renderer {
  /** The statement of `account` for `month`, such as "2025-03", as a PDF. */
  statement(account: Account, month: string): Promise<Uint8Array>;
}
