export type Fields = Record<string, unknown>;

export const log = {
  info(message: string, fields: Fields = {}): void {
    console.log(JSON.stringify({ level: "info", message, ...fields }));
  },
  error(message: string, fields: Fields = {}): void {
    console.error(JSON.stringify({ level: "error", message, ...fields }));
  },
};
