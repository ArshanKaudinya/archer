export interface Coupon {
  code: string;
  percentOff: number;
  expiresAt: number;
}

const coupons = new Map<string, Coupon>();

export function saveCoupon(coupon: Coupon): void {
  coupons.set(coupon.code, coupon);
}

/** The coupon with `code`, or null when there is none or it has expired. */
export function findCoupon(code: string, now: number): Coupon | null {
  const coupon = coupons.get(code.trim().toUpperCase());
  if (coupon === undefined || coupon.expiresAt <= now) {
    return null;
  }
  return coupon;
}
