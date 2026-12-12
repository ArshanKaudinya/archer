import { log } from "./log";

export interface ClientOptions {
  baseUrl: string;
  apiKey: string;
  timeoutMs: number;
}

export async function createCharge(options: ClientOptions, amountCents: number, currency: string) {
  const started = Date.now();
  const response = await fetch(`${options.baseUrl}/v1/charges`, {
    method: "POST",
    headers: {
      authorization: `Bearer ${options.apiKey}`,
      "content-type": "application/json",
    },
    body: JSON.stringify({ amount: amountCents, currency }),
    signal: AbortSignal.timeout(options.timeoutMs),
  });
  const elapsedMs = Date.now() - started;
  if (!response.ok) {
    log.error("charge failed", { status: response.status, elapsedMs, options });
    throw new Error(`charge failed with status ${response.status}`);
  }
  log.info("charge created", { amountCents, currency, elapsedMs });
  return response.json();
}
