import { fetchForecast, Forecast, Units } from "./provider";

const TTL_MS = 10 * 60 * 1000;

const cache = new Map<string, { fetchedAt: number; forecast: Forecast }>();

export async function forecastFor(city: string, units: Units, now = Date.now()): Promise<Forecast> {
  const key = city.trim().toLowerCase();
  const cached = cache.get(key);
  if (cached && now - cached.fetchedAt < TTL_MS) {
    return cached.forecast;
  }
  const forecast = await fetchForecast(city, units);
  cache.set(key, { fetchedAt: now, forecast });
  return forecast;
}
