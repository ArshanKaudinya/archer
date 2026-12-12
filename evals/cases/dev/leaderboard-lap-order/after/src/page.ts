import { leaderboard, type Lap } from "./leaderboard.js";

/** The leaderboard as an HTML table body, one row per player with their rank. */
export function leaderboardRows(laps: Lap[]): string {
  return leaderboard(laps)
    .map((row, index) => `<tr><td>${index + 1}</td><td>${escapeHtml(row.player)}</td><td>${(row.bestMs / 1000).toFixed(3)}</td></tr>`)
    .join("\n");
}

function escapeHtml(text: string): string {
  return text.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");
}
