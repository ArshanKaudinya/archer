export type Units = "metric" | "imperial";

export interface Forecast {
  city: string;
  units: Units;
  days: { date: string; high: number; low: number; summary: string }[];
}

export async function fetchForecast(city: string, units: Units): Promise<Forecast> {
  const url = new URL("https://api.example-weather.test/v2/forecast");
  url.searchParams.set("q", city);
  url.searchParams.set("units", units);
  const response = await fetch(url, { headers: { "x-api-key": process.env.WEATHER_KEY ?? "" } });
  if (!response.ok) {
    throw new Error(`weather provider answered ${response.status}`);
  }
  return (await response.json()) as Forecast;
}
