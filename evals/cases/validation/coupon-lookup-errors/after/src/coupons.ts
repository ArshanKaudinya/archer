export interface Coupon {
  code: string;
  percentOff: number;
  expiresAt: number;
}

export class CouponError extends Error {
  constructor(
    readonly reason: "unknown" | "expired",
    code: string,
  ) {
    super(`coupon ${code} is ${reason}`);
  }
}

const coupons = new Map<string, Coupon>();

export function saveCoupon(coupon: Coupon): void {
  coupons.set(coupon.code, coupon);
}

/** The coupon with `code`. Throws a CouponError that says why it cannot be used. */
export function findCoupon(code: string, now: number): Coupon {
  const normalized = code.trim().toUpperCase();
  const coupon = coupons.get(normalized);
  if (coupon === undefined) {
    throw new CouponError("unknown", normalized);
  }
  if (coupon.expiresAt <= now) {
    throw new CouponError("expired", normalized);
  }
  return coupon;
}
