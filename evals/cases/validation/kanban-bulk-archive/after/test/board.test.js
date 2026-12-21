import assert from "node:assert/strict";
import test from "node:test";

import { Board } from "../src/board.js";

test("archiving a column moves its finished cards", () => {
  const board = new Board(["review"]);
  board.add("review", { id: 1, title: "Fix login", done: true });
  board.add("review", { id: 2, title: "Write docs", done: false });
  board.add("review", { id: 3, title: "Ship 1.4", done: true });

  const moved = board.archiveDone("review", 1000);

  assert.equal(moved, 2);
  assert.deepEqual(board.column("review").cards.map((card) => card.id), [2]);
  assert.deepEqual(board.archived.map((card) => card.id), [1, 3]);
});
