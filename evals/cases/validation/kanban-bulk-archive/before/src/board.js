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
}
