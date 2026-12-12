import { Team } from "./scores";
import { standings } from "./standings";

/** The lines on the projector between rounds. */
export function screenLines(teams: Team[]): string[] {
  return standings(teams).map((standing) => `${standing.place}. ${standing.team}  ${standing.total}`);
}
