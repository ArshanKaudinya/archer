import express from "express";
import session from "express-session";

import { allowCrossOrigin } from "./cors";
import { boards } from "./routes/boards";

const app = express();

app.use(allowCrossOrigin);
app.use(express.json());
app.use(
  session({
    secret: process.env.SESSION_SECRET ?? "",
    resave: false,
    saveUninitialized: false,
    cookie: { httpOnly: true, secure: true, sameSite: "none" },
  }),
);
app.use("/api", boards);

app.listen(Number(process.env.PORT ?? 3000));
