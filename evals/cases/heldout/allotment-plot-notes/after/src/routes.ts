import { Member, memberFor } from "./members";
import { NoteStore } from "./notes";

const NOTE_PATH = /^\/plots\/([\w-]+)\/notes(?:\/([\w-]+))?$/;

export function handle(request: Request, notes: NoteStore, tokens: Map<string, Member>): Response | Promise<Response> {
  const match = NOTE_PATH.exec(new URL(request.url).pathname);
  if (!match) return new Response("not found", { status: 404 });
  const [, plotId, noteId] = match;

  if (request.method === "GET") return Response.json(notes.forPlot(plotId));

  const member = memberFor(request, tokens);
  if (!member) return new Response("sign in first", { status: 401 });

  if (request.method === "POST") {
    return request.text().then((text) => Response.json(notes.add(plotId, member.id, text), { status: 201 }));
  }
  if (request.method === "DELETE" && noteId) {
    const note = notes.get(noteId);
    if (!note || note.plotId !== plotId) return new Response("no such note", { status: 404 });
    notes.remove(note.id);
    return new Response(null, { status: 204 });
  }
  return new Response("method not allowed", { status: 405 });
}
