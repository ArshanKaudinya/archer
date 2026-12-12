import { normalizeTags } from "./tags";

export interface Bookmark {
  id: number;
  url: string;
  title: string;
  tags: string[];
}

export class Bookmarks {
  private nextId = 1;
  private readonly items: Bookmark[] = [];

  add(url: string, title: string, tags: string[] = []): Bookmark {
    const normalized = normalizeTags(tags);
    const bookmark = { id: this.nextId++, url, title, tags: normalized };
    this.items.push(bookmark);
    return bookmark;
  }

  list(tag?: string): Bookmark[] {
    if (tag === undefined) {
      return [...this.items];
    }
    const [wanted] = normalizeTags([tag]);
    return this.items.filter((bookmark) => bookmark.tags.includes(wanted));
  }
}
