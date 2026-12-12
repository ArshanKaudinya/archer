import { fetchForecast, Forecast, Units } from "./provider";

export async function forecastFor(city: string, units: Units): Promise<Forecast> {
  return fetchForecast(city, units);
}
