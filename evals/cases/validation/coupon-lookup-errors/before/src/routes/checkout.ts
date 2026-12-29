import { Router } from "express";

import { quote } from "../checkout";

export const checkout = Router();

checkout.post("/checkout/quote", (req, res) => {
  const { subtotalCents, couponCode } = req.body;
  if (!Number.isInteger(subtotalCents) || subtotalCents < 0) {
    res.status(400).end();
    return;
  }
  const code = typeof couponCode === "string" ? couponCode : undefined;
  res.json(quote(subtotalCents, code, Date.now()));
});
