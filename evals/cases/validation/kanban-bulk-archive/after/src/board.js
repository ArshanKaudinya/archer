export class Board {
  constructor(columns) {
    this.columns = columns.map((name) => ({ name, cards: [] }));
    this.archived = [];
  }

  column(name) {
    const column = this.columns.find((candidate) => candidate.name === name);
    if (column === undefined) {
      throw new Error(`there is no column ${name}`);
    }
    return column;
  }

  add(columnName, card) {
    this.column(columnName).cards.push(card);
  }

  /** Moves every finished card of a column to the archive and returns how many moved. */
  archiveDone(columnName, now) {
    const { cards } = this.column(columnName);
    let moved = 0;
    cards.forEach((card, index) => {
      if (card.done) {
        cards.splice(index, 1);
        this.archived.push({ ...card, archivedAt: now });
        moved += 1;
      }
    });
    return moved;
  }
}
