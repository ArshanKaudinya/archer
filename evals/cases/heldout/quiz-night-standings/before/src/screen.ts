import { Team, total } from "./scores";

/** The lines on the projector between rounds. */
export function screenLines(teams: Team[]): string[] {
  return teams.map((team) => `${team.name}  ${total(team)}`);
}
