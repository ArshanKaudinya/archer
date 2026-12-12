import { slugify } from "@notes/slugify";

export function noteUrl(id: number, title: string): string {
  const slug = slugify(title);
  return slug ? `/notes/${id}-${slug}` : `/notes/${id}`;
}
