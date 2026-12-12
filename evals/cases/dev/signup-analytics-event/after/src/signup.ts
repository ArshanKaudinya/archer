import { Router } from "express";

import { createAccount } from "./accounts";
import { track } from "./analytics";
import { logger } from "./logger";

export const signup = Router();

signup.post("/signup", async (req, res) => {
  const account = await createAccount({ email: req.body.email, password: req.body.password });
  void track("signup", { accountId: account.id }).catch((error: unknown) => {
    logger.warn({ error }, "signup event not recorded");
  });
  res.status(201).json({ id: account.id });
});
