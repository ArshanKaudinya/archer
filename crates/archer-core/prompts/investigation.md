Look for one kind of defect only: {kind}.

Find the place in the change where such a defect is most likely, and write it as one finding, as a
JSON object:

- `analysis`: first, at most 400 characters: the changed or removed code at that place, a concrete
  input, state or order of events, and step by step what the code then does and what it should do;
- `path`, `evidence`, `line_start`, `line_end`, `title`, `body` and `severity`, as the fields of a
  finding, for the defect your analysis shows. Quote `evidence` verbatim from the `<diff>` at the
  start of this message, one line or a few consecutive lines.
