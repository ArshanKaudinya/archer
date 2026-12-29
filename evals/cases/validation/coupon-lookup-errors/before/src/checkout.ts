import { findCoupon } from "./coupons";

export interface Quote {
  totalCents: number;
  notice?: string;
}

export function quote(subtotalCents: number, couponCode: string | undefined, now: number): Quote {
  if (!couponCode) {
    return { totalCents: subtotalCents };
  }
  const coupon = findCoupon(couponCode, now);
  if (!coupon) {
    return { totalCents: subtotalCents, notice: "This coupon is not valid any more." };
  }
  return { totalCents: Math.round((subtotalCents * (100 - coupon.percentOff)) / 100) };
}
