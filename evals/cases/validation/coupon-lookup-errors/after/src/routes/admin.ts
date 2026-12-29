import { Router } from "express";

import { CouponError, findCoupon } from "../coupons";

export const admin = Router();

admin.get("/admin/coupons/:code", (req, res) => {
  try {
    res.json(findCoupon(req.params.code, Date.now()));
  } catch (error) {
    if (!(error instanceof CouponError)) {
      throw error;
    }
    res.status(error.reason === "expired" ? 410 : 404).json({ error: error.message });
  }
});
