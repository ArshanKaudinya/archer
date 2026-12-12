export const SUPPORTED = ["en", "fr", "nl"];

export function languageOf(request) {
  const cookie = request.headers.cookie ?? "";
  const match = /(?:^|;\s*)lang=(\w+)/.exec(cookie);
  return match && SUPPORTED.includes(match[1]) ? match[1] : "en";
}
