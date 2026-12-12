export function noteUrl(id: number, title: string): string {
  const slug = title.trim().toLowerCase().replace(/\s+/g, "-");
  return `/notes/${id}-${encodeURIComponent(slug)}`;
}
