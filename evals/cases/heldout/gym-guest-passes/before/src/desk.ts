import { GuestPass, PassBook } from "./passes";

/** Front desk staff type the code the member gives them. */
export function issueAtDesk(book: PassBook, hostMemberId: string, code: string): GuestPass {
  return book.issue(hostMemberId, code.trim().toUpperCase());
}
