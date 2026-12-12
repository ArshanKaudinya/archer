export interface Team {
  name: string;
  /** Points per round, in the order the rounds were played. */
  rounds: number[];
}

export function total(team: Team): number {
  return team.rounds.reduce((sum, points) => sum + points, 0);
}
