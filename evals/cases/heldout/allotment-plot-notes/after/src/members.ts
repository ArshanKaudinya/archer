export interface Member {
  id: string;
  name: string;
  isCommitteeMember: boolean;
}

/** The member a request's bearer token belongs to, or null. */
export function memberFor(request: Request, tokens: Map<string, Member>): Member | null {
  const header = request.headers.get("Authorization") ?? "";
  const token = header.startsWith("Bearer ") ? header.slice("Bearer ".length) : "";
  return tokens.get(token) ?? null;
}
