ALTER TABLE repos ADD COLUMN trusted_at INTEGER;  -- `archer trust`; null = not trusted
ALTER TABLE repos ADD COLUMN trusted_device INTEGER;  -- git_dir's device then, as signed
ALTER TABLE repos ADD COLUMN trusted_inode INTEGER;   -- git_dir's inode then, as signed
ALTER TABLE repos ADD COLUMN trusted_roots TEXT;      -- HEAD's root commits then, space-separated
ALTER TABLE jobs  ADD COLUMN transcript TEXT;     -- from the event; filled if empty on merge

CREATE TABLE indexed_blobs (
    id              INTEGER PRIMARY KEY,
    oid             TEXT    NOT NULL,   -- git blob id
    language        TEXT    NOT NULL,   -- python · javascript · typescript · tsx · go · rust
    indexer_version INTEGER NOT NULL,   -- that language's extraction rules
    outcome         TEXT    NOT NULL CHECK (outcome IN ('indexed', 'too_large', 'timed_out', 'too_slow')),
    used_at         INTEGER NOT NULL,
    row_count       INTEGER NOT NULL DEFAULT 0 CHECK (row_count >= 0),  -- definitions, references and imports
    UNIQUE (oid, language)
);
CREATE INDEX indexed_blobs_by_row_count ON indexed_blobs (row_count);  -- sums them without reading the table

CREATE TABLE definitions (
    blob_id    INTEGER NOT NULL REFERENCES indexed_blobs (id) ON DELETE CASCADE,
    name       TEXT    NOT NULL,
    kind       TEXT    NOT NULL,        -- function · method · class · interface · type · module · constant · macro
    line_start INTEGER NOT NULL,        -- the whole definition, 1-based and inclusive
    line_end   INTEGER NOT NULL CHECK (line_end >= line_start),
    signature  TEXT    NOT NULL         -- the declaration up to its body, on one line, at most 512 bytes
);
CREATE INDEX definitions_by_name ON definitions (name, blob_id);
CREATE INDEX definitions_by_blob ON definitions (blob_id);

CREATE TABLE symbol_references (
    name    TEXT    NOT NULL,
    blob_id INTEGER NOT NULL REFERENCES indexed_blobs (id) ON DELETE CASCADE,
    line    INTEGER NOT NULL,
    kind    TEXT    NOT NULL,           -- call · type · other
    PRIMARY KEY (name, blob_id, line)
) WITHOUT ROWID;
CREATE INDEX symbol_references_by_blob ON symbol_references (blob_id);

CREATE TABLE imports (
    blob_id INTEGER NOT NULL REFERENCES indexed_blobs (id) ON DELETE CASCADE,
    module  TEXT    NOT NULL,           -- as written: "./refund", "payments.refund", "crate::refund"
    line    INTEGER NOT NULL,
    PRIMARY KEY (blob_id, module, line)
) WITHOUT ROWID;

CREATE TABLE token_ratios (
    model      TEXT    PRIMARY KEY,     -- name and tag, such as "qwen2.5-coder:14b", never the digest
    bytes      INTEGER NOT NULL,        -- prompt bytes over the calls measured
    tokens     INTEGER NOT NULL,        -- prompt tokens the model server reported for them
    updated_at INTEGER NOT NULL
);

CREATE TABLE instruction_rules (
    content_hash   TEXT    NOT NULL,    -- blake3 of the instruction file's bytes
    model          TEXT    NOT NULL,
    prompt_version INTEGER NOT NULL,
    rules          TEXT    NOT NULL,    -- JSON; see Instruction rules
    created_at     INTEGER NOT NULL,
    PRIMARY KEY (content_hash, model, prompt_version)
);

CREATE TABLE note_embeddings (
    content_hash TEXT    NOT NULL,      -- blake3 of the note's text
    model        TEXT    NOT NULL,
    vector       BLOB    NOT NULL,      -- little-endian f32
    created_at   INTEGER NOT NULL,
    PRIMARY KEY (content_hash, model)
);
