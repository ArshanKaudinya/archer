export const commands = {
  add(board, { column, id, title }) {
    board.add(column, { id, title, done: false });
  },

  finish(board, { id }) {
    for (const column of board.columns) {
      const card = column.cards.find((candidate) => candidate.id === id);
      if (card !== undefined) {
        card.done = true;
      }
    }
  },
};
