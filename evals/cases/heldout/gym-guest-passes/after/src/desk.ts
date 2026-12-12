import { GuestPass, PassBook } from "./passes";

const ALPHABET = "ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
const CODE_LENGTH = 8;

function newPassCode(): string {
  let code = "";
  for (let i = 0; i < CODE_LENGTH; i++) {
    code += ALPHABET[Math.floor(Math.random() * ALPHABET.length)];
  }
  return code;
}

/** Members get a code from the app, which the door scanner accepts for a day. */
export function issueFromApp(book: PassBook, hostMemberId: string): GuestPass {
  return book.issue(hostMemberId, newPassCode());
}
