export interface GuestPass {
  code: string;
  hostMemberId: string;
  validUntil: Date;
}

const PASS_HOURS = 24;

export class PassBook {
  private passes = new Map<string, GuestPass>();

  issue(hostMemberId: string, code: string, now = new Date()): GuestPass {
    const pass = { code, hostMemberId, validUntil: new Date(now.getTime() + PASS_HOURS * 3_600_000) };
    this.passes.set(code, pass);
    return pass;
  }

  /** Opens the door for a valid pass, once. */
  redeem(code: string, now = new Date()): GuestPass | null {
    const pass = this.passes.get(code);
    if (!pass || pass.validUntil <= now) return null;
    this.passes.delete(code);
    return pass;
  }
}
