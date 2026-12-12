export interface PlotNote {
  id: string;
  plotId: string;
  authorId: string;
  text: string;
  createdAt: Date;
}

export class NoteStore {
  private notes = new Map<string, PlotNote>();

  forPlot(plotId: string): PlotNote[] {
    return [...this.notes.values()].filter((note) => note.plotId === plotId);
  }

  add(plotId: string, authorId: string, text: string): PlotNote {
    const note = { id: crypto.randomUUID(), plotId, authorId, text, createdAt: new Date() };
    this.notes.set(note.id, note);
    return note;
  }

  get(id: string): PlotNote | undefined {
    return this.notes.get(id);
  }

  remove(id: string): void {
    this.notes.delete(id);
  }
}
