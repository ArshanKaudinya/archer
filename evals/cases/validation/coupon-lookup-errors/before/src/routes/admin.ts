import { Router } from "express";

import { findCoupon } from "../coupons";

export const admin = Router();

admin.get("/admin/coupons/:code", (req, res) => {
  const coupon = findCoupon(req.params.code, Date.now());
  if (coupon === null) {
    res.status(404).end();
    return;
  }
  res.json(coupon);
});
