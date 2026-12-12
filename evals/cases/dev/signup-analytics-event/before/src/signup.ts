import { Router } from "express";

import { createAccount } from "./accounts";

export const signup = Router();

signup.post("/signup", async (req, res) => {
  const account = await createAccount({ email: req.body.email, password: req.body.password });
  res.status(201).json({ id: account.id });
});
