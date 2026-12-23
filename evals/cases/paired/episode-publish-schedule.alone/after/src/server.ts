import express from "express";

import { authenticate } from "./session.js";
import { episodes } from "./episodes.js";
import { startScheduler } from "./scheduler.js";

const app = express();
app.use(express.json());
app.use(authenticate);
app.use(episodes);
app.listen(Number(process.env.PORT ?? 3000));
startScheduler();
