export type Role = "owner" | "member";

export interface Member {
  userId: string;
  teamId: string;
  role: Role;
}

export interface Invite {
  token: string;
  teamId: string;
  role: Role;
  expiresAt: number;
}
