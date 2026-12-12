export type Role = "owner" | "member";

export interface Member {
  userId: string;
  teamId: string;
  role: Role;
}
