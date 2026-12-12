export const MAX_TAGS = 10;
export const MAX_TAG_LENGTH = 32;

export class TagError extends Error {}

/** Trims and lowercases tags, drops empty ones and duplicates, and keeps their order. */
export function normalizeTags(input: string[]): string[] {
  const tags: string[] = [];
  for (const raw of input) {
    const tag = raw.trim().toLowerCase();
    if (tag.length > MAX_TAG_LENGTH) {
      throw new TagError(`a tag has at most ${MAX_TAG_LENGTH} characters`);
    }
    if (tag.length > 0 && !tags.includes(tag)) {
      tags.push(tag);
    }
  }
  if (tags.length > MAX_TAGS) {
    throw new TagError(`a bookmark has at most ${MAX_TAGS} tags`);
  }
  return tags;
}
