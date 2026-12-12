import { logger } from "./logger";

const ENDPOINT = process.env.ANALYTICS_URL ?? "http://analytics.internal/events";

export async function track(name: string, properties: Record<string, string | number>): Promise<void> {
  const response = await fetch(ENDPOINT, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ name, properties, at: new Date().toISOString() }),
    signal: AbortSignal.timeout(2000),
  });
  if (!response.ok) {
    logger.warn({ name, status: response.status }, "analytics refused an event");
  }
}
