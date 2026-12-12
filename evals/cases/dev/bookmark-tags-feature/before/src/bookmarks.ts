export interface Bookmark {
  id: number;
  url: string;
  title: string;
}

export class Bookmarks {
  private nextId = 1;
  private readonly items: Bookmark[] = [];

  add(url: string, title: string): Bookmark {
    const bookmark = { id: this.nextId++, url, title };
    this.items.push(bookmark);
    return bookmark;
  }

  list(): Bookmark[] {
    return [...this.items];
  }
}
