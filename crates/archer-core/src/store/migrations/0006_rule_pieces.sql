CREATE TABLE instruction_rule_pieces (
    content_hash   TEXT    NOT NULL,    -- blake3 of the whole instruction file's bytes
    model          TEXT    NOT NULL,
    prompt_version INTEGER NOT NULL,
    line_start     INTEGER NOT NULL,    -- the piece's first and last lines in the file
    line_end       INTEGER NOT NULL,
    rules          TEXT    NOT NULL,    -- JSON; see Instruction rules
    created_at     INTEGER NOT NULL,
    PRIMARY KEY (content_hash, model, prompt_version, line_start, line_end)
);
