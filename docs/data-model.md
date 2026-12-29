# Data model

The shapes Archer stores and exchanges: events, the database schema, findings and where
everything lives on disk. A change to anything here is a migration or a protocol version
bump, so this document changes before the code does. Back to the [README](../README.md).
For how the parts use this data, see [architecture.md](architecture.md); for the commands
that read and write it, see [commands.md](commands.md).

## Conventions

- Times are Unix milliseconds in UTC, stored as `INTEGER`.
- Paths inside a repository are relative to its root, use `/` and are never absolute.
- A value from a closed set is stored as lowercase `snake_case` text. The Rust enum is the
  single source of truth, and a `CHECK` constraint mirrors it wherever the set is fixed.
- Every JSON document Archer writes for another program carries its version `v`, which
  changes only when the document's shape does. A reader rejects a version it does not know
  rather than guessing.
- Locks are advisory file locks (`std::fs::File::lock`), released by the operating system
  when their process exits, even after a crash.

## Where data lives

| What              | Path                                                            | Notes                                                    |
| ----------------- | --------------------------------------------------------------- | -------------------------------------------------------- |
| Global config     | `$XDG_CONFIG_HOME/archer/config.toml` (`~/.config/archer/`)     | Format in [configuration.md](configuration.md)           |
| Database          | `$XDG_DATA_HOME/archer/archer.db` (`~/.local/share/archer/`)    | One per user, shared by all repositories. Holds your findings and verdicts, and the code index, which grows about 5–26 MiB per 1000 files ([costs](context.md#what-it-costs)) |
| Engine lock       | `$XDG_STATE_HOME/archer/engine.lock` (`~/.local/state/archer/`) | Held exclusively by the one running engine               |
| Socket            | `$XDG_STATE_HOME/archer/archer.sock`                            | Mode `0600`; created by the lock holder                  |
| Spool             | `$XDG_STATE_HOME/archer/spool.jsonl`                            | Events the engine has not taken yet                      |
| Draining spool    | `$XDG_STATE_HOME/archer/spool.draining`                         | Events a drain took from the spool and has not finished  |
| Log               | `$XDG_STATE_HOME/archer/archer.log`                             | One line per failure of `archer notify` or `archer hook` |
| Analyzer builds   | `$XDG_CACHE_HOME/archer/<hash>/` (`~/.cache/archer/`)           | clippy's and tsc's build folders, one per repository, named by a hash of its git common dir. clippy's is roughly the size of a debug build; safe to delete |
| Hosted review     | `$XDG_CACHE_HOME/archer/claude/` or `codex/`                    | What [the provider's program](review.md#asking-a-hosted-model) needs, only with `model.provider` set: an empty folder to run in and, for `codex`, the instructions and the schema as files |
| Files under review | `$XDG_CACHE_HOME/archer/checkout/`                             | A copy of the reviewed commit's files, for a hosted model to read, there only while it reviews; safe to delete |
| Request check     | `$XDG_CACHE_HOME/archer/request-check/`                         | The same for the request check, in a folder named for the provider, only with `request_check.enabled` on |
| Repository config | `<repo>/.archer/config.toml`                                    | Data only, safe to commit                                |
| Notes             | `<repo>/.archer/notes/*.md`                                     | The default `notes.dir`; see [Notes](#notes); safe to commit |
| Proposed notes    | `<repo>/.archer/proposed-notes/*.md`                            | Written by agents, never read by reviews; see [agents.md](agents.md#mcp-server) |
| Install manifest  | `<git common dir>/archer/manifest.json`                         | See [Install manifest](#install-manifest)                |
| Install lock      | `<git common dir>/archer/install.lock`                          | Held while `archer init` or `archer uninstall` runs      |
| Git notes         | `refs/notes/archer` in the repository                           | Only with `delivery.git_notes` on: one note per reviewed commit; see [Git notes](commands.md#git-notes) |
| User install manifest | `$XDG_STATE_HOME/archer/install/manifest.json`              | What `archer init --codex` added to Codex; see [Install manifest](#install-manifest) |
| User install lock | `$XDG_STATE_HOME/archer/install/install.lock`                   | Held while `init --codex` or `uninstall --codex` runs    |

The same paths are used on macOS and Linux. Only the `paths` module resolves them. An XDG
variable that is unset, empty or relative falls back to the path in parentheses, under `HOME`.
Archer creates its data, state and cache directories with mode `0700`.

## Events

A hook, an agent adapter or a command reports that something happened by sending one event:
a single line of JSON, at most 64 KiB.

```json
{"v":2,"kind":"commit","worktree":"/home/ana/src/shop","target":{"commit":"9fceb02d0ae598e95dc970b74767f19372d61af8"},"agent":"claude","session":"5f1c…","at":1765532400000}
```

| Field | Type | Meaning |
| --- | --- | --- |
| `v` | integer | Protocol version, currently `2` |
| `kind` | `commit` · `rewrite` · `turn_end` · `review` | What happened |
| `worktree` | string | Absolute path of the worktree the event came from: at most 4096 bytes, no control characters |
| `target` | object | What to review; see below. Absent for `rewrite` |
| `force` | boolean, optional | Only for `review`: review again even if already done |
| `rewrites` | array of `[old, new]` commit pairs | Only for `rewrite`, from git's `post-rewrite` input. At most 256 pairs; a longer rewrite is sent as several events |
| `agent` | `claude` · `codex` · `cursor` · `gemini`, optional | The agent that caused it, when an adapter knows, or when git ran in one of its commands (see [commands.md](commands.md#archer-notify)) |
| `session` | string, optional | The agent's session id: at most 256 bytes, no control characters |
| `transcript` | string, optional | Absolute path of the agent session's transcript file, as the agent's hook reports it: at most 4096 bytes, no control characters. Only with `agent`, and never on `rewrite` |
| `at` | integer | When it happened |

`target` is exactly one of:

- `{"commit": "<sha>"}`: one commit.
- `{"range": {"base": "<sha>", "head": "<sha>"}}`: the commits after `base`, up to and
  including `head`. `base` and `head` must differ.
- `{"worktree": null}`: the uncommitted changes in `worktree`. The hook snapshots nothing, so
  it stays within its budget. The engine takes the snapshot (see [Jobs](#jobs)).

Every commit id in one event has the same length: 40 hex characters (SHA-1) or 64
(SHA-256). With these limits the largest valid event fits within 64 KiB.

Version 1 named the worktree `repo`, and had no `worktree` field; it is otherwise the same.
The engine reads both versions, each with its own key only, so events an older Archer
spooled while the engine was stopped are still reviewed after an upgrade. An engine older
than its hooks refuses their version 2 events: it reports each as `event_rejected`, saying
to upgrade whichever of Archer and the sender is older, and the hook, which never reads
the engine's answer, still exits 0.

### Getting an event to the engine

Two rules make this safe and fast:

1. **The spool is the only way in.** Every sender (`archer notify`, `archer review` and
   `archer hook`) appends the event to the spool, whether or not the engine runs. Every
   event is idempotent, so recording one twice is harmless.
2. **The socket is only a wake-up.** After spooling, the sender connects to the socket and
   closes the connection at once, writing nothing and reading nothing. Each connection
   makes the engine drain the spool, so a running engine takes the event within
   milliseconds. A sender of several events, such as a long rewrite, appends them all and
   wakes the engine once. When no connection is made in time, no engine is running, or one
   is too busy to answer; either way the event waits in the spool.

A hook therefore costs the same whether or not the engine runs. `notify` waits at most
35 ms for the spool's lock and 5 ms for the connection, and exits 0 in every case, within
50 ms. On Linux, `connect` sleeps without a time limit while the engine's backlog is full,
so it runs on a thread that `notify` stops waiting for. The kernel completes a connection
without waiting for the engine to accept it, so 5 ms is a hundred times what it normally
takes.

The spool is shared by many writers and one reader:

- A writer opens `spool.jsonl` with `O_APPEND | O_CREAT` and mode `0600`, takes a shared
  lock, writes `\n`, the line and `\n` in one write, unlocks, then closes the file. The
  leading `\n` ends any partial line left by a write that failed, so that line costs only
  itself.
- The engine drains the spool when it starts, on every connection to its socket, and every
  5 seconds as a safety net. It binds the socket before its first drain, so an event
  spooled in between also wakes it. Connections that arrive during a drain cause one more
  drain, not one each. Only the holder of the engine lock drains, so `spool.draining`
  needs no lock of its own. A drain has three steps:
  1. If `spool.draining` exists, a crash or a failed enqueue interrupted the last drain.
     Handle it as in step 3.
  2. Try to take an exclusive lock on `spool.jsonl` without waiting. If a writer holds the
     lock, leave the spool and drain again 50 ms later. Otherwise append its content to
     `spool.draining` (created with mode `0600`), truncate `spool.jsonl` to zero, and
     release the lock. The lock is held for a copy, not for the enqueueing, so a waiting
     writer is delayed by milliseconds however many events were spooled.
  3. Without a lock, enqueue each line of `spool.draining`, then delete it. If an enqueue
     fails, stop, and rewrite `spool.draining` to hold only that line and those after it:
     they are written to `spool.draining.tmp`, which is renamed over it. The next drain
     enqueues only those. Should the rewrite fail, the whole file stays, and the next drain
     enqueues all of it again.
- `spool.jsonl` is never renamed or deleted. A writer that was waiting for the lock
  therefore appends to the same file after the truncation, and nothing is lost.
- A crash of the engine or of `notify` loses nothing. At worst, some events are enqueued
  twice, which is harmless. Nothing is synced to disk, as with the database's
  `synchronous=NORMAL`, so a power loss can lose the last few seconds of spooled events.
- One case drops an event by design: if a drain holds the spool's lock past `notify`'s
  35 ms, which happens only when the engine is stopped part way through step 2, `notify`
  gives up rather than block the commit.
- Each event taken is reported as accepted or rejected in the engine's output. Empty lines
  are skipped. A line that fails to parse is reported as rejected and skipped. Neither ever
  stops a drain.
- Only a database failure that may pass, such as a busy database or a full disk, fails an
  enqueue and stops the drain, reported once as `events_waiting`: it fails every event
  alike. Git failing on an event's repository in any way, unable to write a temporary index
  in its git folder or out of time, is about that repository alone, so the event is
  rejected and the drain goes on to the next.

### One engine per user

An engine first takes an exclusive, non-blocking lock on `engine.lock`, and holds it for
its whole life. Only the holder may remove a stale socket file and bind a new one.
A second `archer` that cannot take the lock attaches to the running engine instead.

Before each drain the engine checks that `engine.lock` is still the file it locked, by device
and inode. When the state folder was deleted or replaced, it stops with an error instead of
draining, because another engine may hold a new lock there.

## Database

SQLite, one file per user. Each connection sets `journal_mode=WAL`, `synchronous=NORMAL`,
`foreign_keys=ON` and `busy_timeout=5000`. The engine and the CLI open it at the same time.
The one exception is the read-only connection of `archer status --count`, which runs in a
shell prompt: it sets `busy_timeout=0`, changes no setting, migrates nothing, and refuses a
database at any schema version but the current one.

- Every write transaction starts with `BEGIN IMMEDIATE`, so concurrent writers queue on
  `busy_timeout` instead of failing on a stale snapshot.
- A state change is a conditional `UPDATE … WHERE state IN (<states it may leave>)`. It
  succeeds only if it changed a row, so two writers can never both apply a transition.

The schema version is `PRAGMA user_version`.

- Migration *n* moves the schema from version *n − 1* to *n*.
- Migrations run inside one `BEGIN IMMEDIATE` transaction, and `user_version` is read
  inside it.
- A database with a version newer than the running code knows is refused, with a message
  to upgrade Archer.
- Migrations are numbered files and are never edited after release.

### Schema version 1

```sql
CREATE TABLE repos (
    id         INTEGER PRIMARY KEY,
    git_dir    TEXT    NOT NULL UNIQUE,  -- canonical `git rev-parse --git-common-dir`
    created_at INTEGER NOT NULL
);

CREATE TABLE jobs (
    id               INTEGER PRIMARY KEY,
    repo_id          INTEGER NOT NULL REFERENCES repos (id),
    worktree         TEXT    NOT NULL,   -- absolute path of the worktree it came from
    target_kind      TEXT    NOT NULL CHECK (target_kind IN ('commit', 'range', 'tree')),
    target           TEXT    NOT NULL,   -- commit sha · "base..head" · "base..tree" (see Targets)
    pipeline_version INTEGER NOT NULL,
    priority         INTEGER NOT NULL,   -- lower runs first
    state            TEXT    NOT NULL CHECK (state IN ('queued', 'running', 'done', 'failed', 'cancelled')),
    attempts         INTEGER NOT NULL DEFAULT 0,
    next_attempt_at  INTEGER NOT NULL,
    agent            TEXT,
    session          TEXT,
    error            TEXT,               -- last failure, for `archer status`
    created_at       INTEGER NOT NULL,
    updated_at       INTEGER NOT NULL,
    UNIQUE (repo_id, target_kind, target, pipeline_version)
);
CREATE INDEX jobs_ready ON jobs (state, priority, created_at, id);

CREATE TABLE findings (
    id             INTEGER PRIMARY KEY,
    repo_id        INTEGER NOT NULL REFERENCES repos (id),
    fingerprint    TEXT    NOT NULL,
    job_id         INTEGER NOT NULL REFERENCES jobs (id),
    commit_sha     TEXT,                 -- null for uncommitted changes
    path           TEXT    NOT NULL,
    line_start     INTEGER NOT NULL CHECK (line_start >= 1),
    line_end       INTEGER NOT NULL CHECK (line_end >= line_start),
    pass           TEXT    NOT NULL,
    category       TEXT    NOT NULL,
    severity       TEXT    NOT NULL CHECK (severity IN ('low', 'medium', 'high', 'critical')),
    confidence     REAL    NOT NULL CHECK (confidence BETWEEN 0 AND 1),
    title          TEXT    NOT NULL,
    body           TEXT    NOT NULL,
    evidence       TEXT    NOT NULL,
    model          TEXT    NOT NULL,     -- exact model digest that produced it
    prompt_version INTEGER NOT NULL,
    state          TEXT    NOT NULL CHECK (state IN ('open', 'delivered', 'accepted', 'fixed', 'rejected', 'snoozed', 'stale')),
    snoozed_until  INTEGER,
    created_at     INTEGER NOT NULL,
    updated_at     INTEGER NOT NULL
);
CREATE UNIQUE INDEX findings_live_fingerprint
    ON findings (repo_id, fingerprint) WHERE state NOT IN ('fixed', 'stale');
CREATE INDEX findings_by_state ON findings (repo_id, state);

CREATE TABLE verdicts (
    id         INTEGER PRIMARY KEY,
    finding_id INTEGER NOT NULL REFERENCES findings (id),
    verdict    TEXT    NOT NULL CHECK (verdict IN ('accepted', 'rejected', 'fixed')),
    reason     TEXT    NOT NULL,
    actor      TEXT    NOT NULL,         -- 'user', 'archer' or an agent name
    session    TEXT,
    at         INTEGER NOT NULL
);

CREATE TABLE deliveries (
    finding_id INTEGER NOT NULL REFERENCES findings (id),
    agent      TEXT    NOT NULL,
    session    TEXT    NOT NULL,         -- '' when the agent gives no session id
    at         INTEGER NOT NULL,
    PRIMARY KEY (finding_id, agent, session)
);
```

`prompt_version` is the version of the prompt of the pass that produced the finding.

`pass` and `category` have no `CHECK`. Both sets grow as passes are added, and a new pass
must not need a migration. Their Rust enums still reject unknown values when a row is read.

Columns that later milestones need, such as a report-only flag set by the delivery gate,
are added with `ALTER TABLE … ADD COLUMN` when that milestone lands. That is a cheap
migration. Changing a `CHECK` constraint is not, because SQLite has to rebuild the whole
table, so the closed sets above are complete from the start.

### Schema version 2

Adds what the context engine needs. Every table here is a cache or a record of your own
choice; nothing in it comes from a repository's files unchecked.

```sql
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
```

- **The code index is keyed by git blob, not by path or commit.** A file's content is parsed
  once, whatever commit, branch or repository it appears in. The index of any commit is
  that commit's file list (`git ls-tree -r`) joined with these tables, so a review always
  sees the code as it was at the commit under review, never the worktree, and a rebase
  costs nothing to index. Blobs are shared by all repositories, because equal content
  parses equally.
- **Indexing is incremental.** Before a job uses a commit's index, every supported file
  in it whose `(oid, language)` row is missing, or has an older `indexer_version`, is
  parsed and stored. A file over 1 MiB, or with more than 25,000 definitions, references
  and imports, is recorded as `too_large`, so it is not tried again. A file that takes
  more than about a second to parse is recorded as `timed_out`, and the next job tries it
  again, because that depends on how busy the machine is as well as on the file. If it runs
  out of time again it is recorded as `too_slow`, and is not tried again until its
  language's `indexer_version` changes.
- **Indexing is bounded.** One job parses for at most 30 seconds and stores at most 2
  million rows, over the trees after and before the change together: indexing the second
  tree spends what the first left. The files left are not recorded, and the next job goes
  on from there, because it reuses the blobs this one indexed. Go's own source, 7,702
  files, has 1.4 million rows.
- **The index has a cap.** `row_count` is the definitions, references and imports a blob
  stored, so their sum, read from `indexed_blobs_by_row_count` without reading the rows, is
  the size of the whole index, and stays right as blobs are replaced or pruned. Once it
  reaches 8 million rows, a job stores nothing new and uses what is indexed, until pruning
  frees rows. [context.md](context.md#what-it-costs) says how the cap was chosen.
- **Old index rows are pruned.** A job sets `used_at` on the blobs it uses, at most once a
  day each. Between reviews, when it starts and then once a day, the engine deletes the
  blobs unused for 30 days, and the cascade removes their rows. The 30 days are fixed, and
  much longer than a day, so a blob a running job uses is never deleted under it. A job
  that finds a blob pruned since it looked it up indexes it again.
  [context.md](context.md#what-it-costs) says how large the index gets.
- **Token ratios are measured.** After each review, the bytes of the prompts the model read
  whole and the token count the server reported for them are added to the row of the
  model's name and tag, such as `qwen2.5-coder:14b`, never its digest, so a ratio can be read
  without asking the server for the digest. A prompt the server may have cut is left out.
  `bytes` over `tokens` is the ratio, and one review moves it by at most 5%, starting from 3
  bytes per token: `bytes` is held between `tokens` times the old ratio times 20/21 and times
  21/20. The step is the 5% of the window left spare, so one repository's unusual text cannot
  pull the ratio far for the others. When `tokens` passes one million, both columns are
  halved, so recent reviews count most. See
  [context.md](context.md#fitting-it-into-the-context-window).
- `language` and `kind` have no `CHECK`, because both sets grow with each language.

### Schema version 3

Adds what the review engine records: the call cache, every model call, what each pass
reported, refutations and discarded candidates. [review.md](review.md#data) says what each
table is for.

```sql
-- Every answer the model gave, under its request's identity, so no call is made twice.
CREATE TABLE call_cache (
    key           TEXT    PRIMARY KEY,   -- blake3 of model::request_key and the exact model
    model         TEXT    NOT NULL,      -- the exact model: name, tag and digest
    answer        TEXT    NOT NULL,      -- the raw answer, before validation
    prompt_tokens INTEGER NOT NULL,
    output_tokens INTEGER NOT NULL,
    stop          TEXT    NOT NULL CHECK (stop IN ('finished', 'token_limit')),
    created_at    INTEGER NOT NULL,
    used_at       INTEGER NOT NULL
);
CREATE INDEX call_cache_by_use ON call_cache (used_at);

-- Every call a job made or found in the cache.
CREATE TABLE model_calls (
    id            INTEGER PRIMARY KEY,
    job_id        INTEGER NOT NULL REFERENCES jobs (id),
    stage         TEXT    NOT NULL,      -- correctness · security · intent · whole_change_plan · whole_change · refutation
    chunk         INTEGER CHECK (chunk >= 1),  -- null for whole_change_plan and whole_change, which read the whole job
    seed          INTEGER NOT NULL,
    cached        INTEGER NOT NULL CHECK (cached IN (0, 1)),
    prompt_tokens INTEGER,               -- null when the server never answered: the call failed or ran out of time
    output_tokens INTEGER,
    load_ms       INTEGER,               -- null when cached, or when the server did not say
    read_ms       INTEGER,
    write_ms      INTEGER,
    outcome       TEXT    NOT NULL CHECK (outcome IN ('answered', 'invalid', 'capped', 'truncated', 'failed', 'out_of_time')),
    detail        TEXT,
    at            INTEGER NOT NULL
);
CREATE INDEX model_calls_by_job ON model_calls (job_id);

-- Every fingerprint a finding was reported under, by any pass, so that a later review that
-- quotes any of them finds it. Rows are only ever added.
CREATE TABLE finding_fingerprints (
    finding_id  INTEGER NOT NULL REFERENCES findings (id),
    fingerprint TEXT    NOT NULL,
    PRIMARY KEY (finding_id, fingerprint)
);
CREATE INDEX finding_fingerprints_by_fingerprint ON finding_fingerprints (fingerprint);

-- What each pass said about a finding, in the latest run of each job that reported it.
CREATE TABLE finding_reports (
    finding_id     INTEGER NOT NULL REFERENCES findings (id),
    job_id         INTEGER NOT NULL REFERENCES jobs (id),
    pass           TEXT    NOT NULL,
    category       TEXT    NOT NULL,
    severity       TEXT    NOT NULL CHECK (severity IN ('low', 'medium', 'high', 'critical')),
    confidence     REAL    NOT NULL CHECK (confidence BETWEEN 0 AND 1),
    title          TEXT    NOT NULL,
    prompt_version INTEGER NOT NULL,
    PRIMARY KEY (finding_id, job_id, pass)
);
CREATE INDEX finding_reports_by_job ON finding_reports (job_id);

-- The refutation of a stored finding, by the review whose finding set its severity.
CREATE TABLE refutations (
    finding_id      INTEGER NOT NULL REFERENCES findings (id),
    job_id          INTEGER NOT NULL REFERENCES jobs (id),
    verdict         TEXT    NOT NULL CHECK (verdict IN ('real', 'not_real', 'unsure')),
    failing_input   TEXT    NOT NULL,
    trace           TEXT    NOT NULL,
    preventing_code TEXT    NOT NULL,
    reason          TEXT    NOT NULL,
    PRIMARY KEY (finding_id, job_id)
);

-- Candidates that did not become findings, and why.
CREATE TABLE discarded (
    id         INTEGER PRIMARY KEY,
    job_id     INTEGER NOT NULL REFERENCES jobs (id),
    pass       TEXT    NOT NULL,
    path       TEXT    NOT NULL,
    line_start INTEGER NOT NULL CHECK (line_start >= 1),
    line_end   INTEGER NOT NULL CHECK (line_end >= line_start),
    category   TEXT    NOT NULL,
    severity   TEXT    NOT NULL CHECK (severity IN ('low', 'medium', 'high', 'critical')),
    confidence REAL    NOT NULL CHECK (confidence BETWEEN 0 AND 1),
    title      TEXT    NOT NULL,
    body       TEXT    NOT NULL,
    evidence   TEXT    NOT NULL,
    reason     TEXT    NOT NULL CHECK (reason IN ('ungrounded', 'unknown_path')),
    created_at INTEGER NOT NULL
);
CREATE INDEX discarded_by_job ON discarded (job_id);

ALTER TABLE jobs ADD COLUMN triage TEXT;        -- JSON: tags, risk, passes run and skipped, and why
ALTER TABLE jobs ADD COLUMN token_ratio REAL;   -- the bytes per token the job planned with
ALTER TABLE jobs ADD COLUMN joined_into INTEGER REFERENCES jobs (id)
    CHECK (joined_into IS NULL OR state = 'cancelled');  -- the range job that reviews this commit with others
ALTER TABLE jobs ADD COLUMN requested TEXT NOT NULL DEFAULT 'event'
    CHECK (requested IN ('event', 'review'));  -- 'review' once you asked for it with `archer review`
ALTER TABLE findings ADD COLUMN gate TEXT NOT NULL DEFAULT 'deliver' CHECK (gate IN ('deliver', 'report'));
```

- **Fingerprints are recomputed.** Migration 3 also gives every finding the
  `archer-finding-v2` [fingerprint](#fingerprint), which leaves out the category, in the
  same transaction as its SQL. Live findings that come to share a fingerprint, because
  passes gave the same evidence different categories, keep one of them live: a rejected
  one, so a rejection still suppresses, then an accepted one, then the oldest. The others
  become `stale`; `findings` has no column for why, and `verdicts` records only verdicts.
  `fixed` and `stale` rows are recomputed too, so they stay the history of their new
  fingerprint.
- **Old findings are deliverable.** `gate` is `deliver` on every finding stored before
  version 3, because each was already delivered under the rules of its time.
- **Answers are kept by request.** `call_cache.key` is the blake3 of `model::request_key`
  followed by the exact model, so a model pulled again under the same tag, with another
  digest, never reuses another's answers. The engine looks up the digest before each job,
  so a model pulled while it runs is the new one from the next job on. `stop` keeps why the model stopped, so an answer
  cut off at its cap is cut off again when it is replayed. A hit sets `used_at` at most once a
  day, and the engine deletes the answers unused for 30 days with the code index, when it
  starts and then once a day. [review.md](review.md#the-call-cache) says how it is used.
- **A yes or no question is kept in the same table,** under `model::yes_no_key`, whose own
  domain tag keeps it from ever meeting a request for JSON. `answer` is then the probability
  of yes, in the digits that read back as the same number, or `neither` when the model found
  neither word probable, and `stop` is always `finished`, since the one token is the whole
  answer.
- `jobs.joined_into` is set only on a `cancelled` commit job whose commit a range job
  reviews with others; see [Joining queued commits](#joining-queued-commits).
- `jobs.requested` becomes `review` when you ask for its target with `archer review`, and
  stays so when a hook reports the same target again.
- `model_calls.chunk` is the number of the call in the job's plan, from 1; a call planned
  again smaller, because its prompt was cut, keeps the number of the call it replaces. It is
  null for `whole_change_plan`, `whole_change` and the `verification` of the whole-change
  pass's findings, which read the whole job, not one chunk;
  a `refutation`'s is the call whose prompt it reuses.
  Its token counts are null when the call failed before the server answered, and its times
  when the cache answered or the server did not say. `detail` is null for an `answered`
  call; it is stored as the model server or the schema check said it, and escaped only when
  printed, like the text of `discarded`. `at` is when the job recorded the call, once the
  review ended.
- A job's `model_calls`, `discarded`, `finding_reports` and `refutations` rows always
  describe one run.
  A run that reviews writes them, its findings and their `finding_fingerprints` in one
  transaction, all or nothing, which first deletes the job's rows of earlier runs; every
  finding and report is validated before the first write, and a refusal rolls it all back.
  A run whose review failed stores no findings: it writes its `model_calls` rows, in a
  transaction of their own that first deletes the job's earlier ones, only when no run of
  the job ended `done` before (its `triage` is null). After one did, a failed run leaves
  every table as it is, and only its error is recorded on the job. When writing
  the calls fails, the engine logs it as `calls_not_kept`. Findings and
  `finding_fingerprints` are never deleted.
- `finding_fingerprints` holds, for each finding, the fingerprint of its own evidence and of
  each report's evidence it was ever stored from whose evidence overlaps the finding's, by
  the test that [merging](review.md#merge) uses. A report merged with it only for its lines
  and category quotes other code, which may be another defect, so it is matched within its
  review but not kept as another name of the finding. Rows are only added, so a finding
  keeps every fingerprint it was reported under, even after a later review words it
  otherwise.
- `finding_reports` is written for each finding stored, never for one a rejection
  suppressed. A pass that reported the finding twice in one run keeps its stronger report,
  by severity then confidence: a later report replaces it only when it ranks higher.
- `discarded` keeps a candidate as the model stated it: an ungrounded one with the lines it
  claimed, one about a file its call did not show with the path it gave, and since
  [schema version 8](#schema-version-8) one that could not be verified or was judged unlikely
  to be real, with the lines grounding gave it. An `unlikely` one has its confidence, and no
  `kind`, which a finding does not keep. A run keeps each distinct candidate once, since two
  seeds or two overlapping calls may drop the same one; the `dropped` count of the job's summary counts every one, so it may exceed the rows.
- `refutations` holds, for each finding a job stored, the refutation of the finding of its
  review whose severity the row took: the one it was stored as, or one folded
  into it that the row kept instead. Its text is as the model wrote it; `preventing_code` is
  empty when it quoted none. A `not_real` finding is stored with `gate = 'report'`.
- `jobs.token_ratio` is the bytes per token the job planned with, kept the first time it is
  planned and used by every later run of it, so it plans the same calls. A forced review
  clears it, whether the job ended `done`, `failed` or `cancelled`; see
  [the call cache](review.md#the-call-cache).
- `discarded` holds candidates that passed validation, so its lines and severity have the
  same `CHECK`s as `findings`. An invalid answer has no candidates to
  keep: its `model_calls` row says `invalid`, and `call_cache` holds its raw text. Nor is
  an invalid claim of a valid answer a candidate: it is counted in the summary's `dropped`,
  and `call_cache` holds the answer it came in.
- `stage`, `pass` and `category` have no `CHECK`, for the same reason as in `findings`.
- **Nothing is deleted on cascade.** No command deletes jobs or findings, so the new
  foreign keys have no `ON DELETE` rule: a delete that would leave a report, refutation or
  call without its job or finding fails instead. Only `call_cache` is pruned, and nothing
  references it.

### Schema version 4

Adds what limiting a session's [rounds](agents.md#rounds) needs.

```sql
CREATE TABLE agent_sessions (
    agent       TEXT    NOT NULL,
    session     TEXT    NOT NULL CHECK (session <> ''),
    prompted_at INTEGER,                 -- your last prompt in the session; null before the first
    noted_at    INTEGER,                 -- when Archer last said it held findings back; null before
    PRIMARY KEY (agent, session)
);
CREATE INDEX deliveries_by_session ON deliveries (agent, session, at);
-- A session delivered to before this version counts as just prompted, so it starts at 0 rounds.
INSERT INTO agent_sessions (agent, session, prompted_at)
    SELECT agent, session, max(at) FROM deliveries WHERE session <> '' GROUP BY agent, session;
```

- **Rounds are counted, not stored.** A session's rounds are read from `deliveries` (see
  [Lifecycle](#lifecycle)), so `agent_sessions` keeps only what no other table records:
  your prompt, which may bring no findings and so leave no delivery, and the note that
  Archer held findings back, which delivers none.
- A row is added the first time a session with an id gets either. Migration 4 adds one for
  each session with an id that had deliveries, with `prompted_at` at its latest, so a
  session that was running when you upgraded is not limited at once.

### Schema version 5

Records which findings read as a claim the [dictation guard](review.md#gate) caught.

```sql
-- 1 while the finding's title and body came from a dictated claim; older rows read 0.
ALTER TABLE findings ADD COLUMN dictated INTEGER NOT NULL DEFAULT 0 CHECK (dictated IN (0, 1));
```

- **Dictation follows the wording.** `dictated` is 1 while the finding's title and body
  came from a claim whose title, or a long run of whose body, its review read word for
  word. Such a finding is
  report-only on every later review, even one that no longer reads the planted text, until
  a claim that is not dictated takes its wording. See
  [Storing a finding](#storing-a-finding).
- **Known limit: findings stored before this version read as not dictated.** Migration 5
  cannot tell which findings were report-only because of a dictated title, so every one of
  them reads 0. Their titles then count as Archer's own in the past findings a review
  reads, so a finding that copies such a title, or that is found again under it, can be
  delivered. This affects only databases from before this version.

### Schema version 6

Keeps what the model answered for each piece of an instruction file too large for one call,
until every piece is answered.

```sql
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
```

- **A slow file is read over several reviews.** A review that runs out of time partway
  through a file keeps the pieces it was answered, and the next review asks only for the
  rest. Once every piece is answered, the file's rules are stored in `instruction_rules`
  and its pieces deleted. A file read in one call never stores a piece. Pieces of a file
  that changed before they were all answered stay, as the cache of a file's rules does.

### Schema version 7

Counts the runs of a job that reached the model server and failed there, so that a job the
server never manages ends instead of being retried for ever.

```sql
-- How many runs of the job reached the model server and failed there since it was last queued
-- afresh; older rows read 0.
ALTER TABLE jobs ADD COLUMN model_failures INTEGER NOT NULL DEFAULT 0;
```

`attempts` cannot tell: it also counts runs cut off by a stop, and those that lost the server.
See [States](#states).

### Schema version 8

Records what each model call of a review asked about, now that a review asks about one kind of
defect at a time and judges each claim with a question of its own.

```sql
-- What a call asked about and how probable the model found yes, so that the usual answers and
-- the confidence of a verification can be measured again.
ALTER TABLE model_calls ADD COLUMN kind TEXT;         -- the kind of defect; null when it asked about none
ALTER TABLE model_calls ADD COLUMN probability REAL   -- of yes, for an answered screening or verification
    CHECK (probability BETWEEN 0 AND 1);

-- A claim is discarded before anything judged it, because nothing could, or because it was
-- judged unlikely to be real, so only an `unlikely` one has a confidence. `unverified` and
-- `unlikely` are new reasons.
CREATE TABLE discarded_claims (
    id         INTEGER PRIMARY KEY,
    job_id     INTEGER NOT NULL REFERENCES jobs (id),
    pass       TEXT    NOT NULL,
    kind       TEXT,                                          -- null for the whole-change pass, an `unlikely` claim, and before this version
    path       TEXT    NOT NULL,
    line_start INTEGER NOT NULL CHECK (line_start >= 1),
    line_end   INTEGER NOT NULL CHECK (line_end >= line_start),
    category   TEXT    NOT NULL,
    severity   TEXT    NOT NULL CHECK (severity IN ('low', 'medium', 'high', 'critical')),
    confidence REAL    CHECK (confidence BETWEEN 0 AND 1),    -- only of an `unlikely` claim, and before this version
    title      TEXT    NOT NULL,
    body       TEXT    NOT NULL,
    evidence   TEXT    NOT NULL,
    reason     TEXT    NOT NULL CHECK (reason IN ('ungrounded', 'unknown_path', 'unverified', 'unlikely')),
    created_at INTEGER NOT NULL
);
INSERT INTO discarded_claims (id, job_id, pass, path, line_start, line_end, category, severity,
                              confidence, title, body, evidence, reason, created_at)
    SELECT id, job_id, pass, path, line_start, line_end, category, severity,
           confidence, title, body, evidence, reason, created_at
    FROM discarded;
DROP TABLE discarded;
ALTER TABLE discarded_claims RENAME TO discarded;
CREATE INDEX discarded_by_job ON discarded (job_id);
```

- `model_calls.stage` is now one of `screening`, `investigation`, `verification`,
  `whole_change_plan`, `whole_change` and `refutation`. Rows of a job reviewed before this
  version keep the stages `correctness`, `security` and `intent`. A `verification` of the
  whole-change pass has neither `chunk` nor `kind`. A [hosted
  review](review.md#the-hosted-review) has the one stage `hosted`, with no `kind`; its findings
  have the pass `hosted`, and `claude-sonnet-5-6` or `gpt-6-luna` as their `model`.
- `probability` is the model's own answer, before any number measured by Archer is applied to
  it, so the suspicion and the confidence can be computed again with other numbers.
  [review.md](review.md#tuning) has the queries.

### Schema version 9

Remembers which range failed to review a commit.

```sql
-- The range job that joined this commit and failed for good, so that the commit is reviewed on
-- its own and the range's failure is known to be made up for once all its commits are reviewed.
ALTER TABLE jobs ADD COLUMN failed_range INTEGER REFERENCES jobs (id);
CREATE INDEX jobs_by_failed_range ON jobs (failed_range) WHERE failed_range IS NOT NULL;
```

`failed_range` is set when a range job ends as `failed`, on each commit job it had joined, and
stays set; see [Joining queued commits](#joining-queued-commits). The commits of a range that
failed before this version are not known.

### Schema version 10

Keeps the [request check](review.md#the-request-check): the turns to check, and the gaps found.

```sql
-- One row per finished turn of a Claude Code session waiting for its request check, or checked.
-- A turn that made no commit, or none since it was last checked, leaves no row.
CREATE TABLE request_checks (
  id              INTEGER PRIMARY KEY,
  repo_id         INTEGER NOT NULL REFERENCES repos (id),
  worktree        TEXT    NOT NULL,
  session         TEXT    NOT NULL,
  transcript      TEXT    NOT NULL,
  turn_ended_at   INTEGER NOT NULL,
  -- When you sent the prompt that began the turn; known once the transcript has been read.
  turn_started_at INTEGER,
  -- The commits of the turn are those after base_commit up to head_commit.
  base_commit     TEXT,
  head_commit     TEXT,
  state           TEXT    NOT NULL CHECK (state IN ('queued', 'done', 'failed')),
  -- Why a failed check has no answer.
  error           TEXT,
  -- What the check cost, in millionths of a US dollar, as `claude` reported it.
  cost_micros     INTEGER,
  finished_at     INTEGER,
  UNIQUE (session, turn_ended_at)
);
CREATE INDEX request_checks_by_repo ON request_checks (repo_id, id);

-- What you asked for that a checked turn's commits do not do and its report does not say.
CREATE TABLE request_gaps (
  id           INTEGER PRIMARY KEY,
  check_id     INTEGER NOT NULL REFERENCES request_checks (id) ON DELETE CASCADE,
  -- Your words, quoted from the turn.
  asked        TEXT    NOT NULL,
  -- The model's words.
  got          TEXT    NOT NULL,
  consequence  TEXT    NOT NULL,
  delivered_at INTEGER,
  dismissed_at INTEGER
);
CREATE INDEX request_gaps_by_check ON request_gaps (check_id);
```

- **Not findings.** A finding quotes lines of code and has a place in a file. A gap is about
  code that is not there, so it has neither, and no fingerprint, severity or lifecycle: it is
  listed until you dismiss it.
- **A turn** is told by its `session` and `turn_started_at`. A turn that goes on after its check,
  because a hook or a background task kept it going, is checked again once it ends with new
  commits, and that check replaces the earlier one and its gaps.
- **A queued check** is due 30 seconds after the turn ended, so that the transcript is whole.
  It is deleted when the turn made no commit, none since its last check, or went on; when it
  waited over a day, as when Archer was not running; and when `request_check.enabled` was
  turned off meanwhile.
- **A failed check is not tried again.** `error` says why, and `archer gaps` shows the latest.
  One that Archer was stopped during stays `queued` and is made at the next start.
- **`delivered_at`** is set when a hook of the turn's session was given the gap, and
  `dismissed_at` when you dismissed it. A gap with either is not delivered; one that is
  dismissed is not listed either.
- **`session`** is always one of Claude Code's, the only agent whose transcript Archer reads.

## Repositories

A repository is identified by its git common directory, so every worktree of one clone
shares its findings and suppressions. A job records which worktree it came from.

Trust given with `archer trust` is kept with the repository, together with what made it
that repository: its git directory's device and inode, and up to 16 root commits of
`HEAD`. Trust applies only while the git directory has the same device and inode and still
holds those commits, and only in a worktree the repository knows as its own: the main one,
one listed by `git worktree list`, or the one its `core.worktree` names.

## Jobs

### Targets

- A `commit` or `range` job reviews exactly those commits.
- A `commit` job for a merge reviews only what the merge changed itself, as resolving a
  conflict does: the hunks of its diff against its first parent that hold a change on, or
  within 3 lines of, lines where it differs from every other parent too, because git shows
  conflicts that near each other as one. A hunk shows a whole function, so a line the other
  branch changed in the same function is shown with it. The files and hunks that match a
  parent were written in that parent's commits, so they are not reviewed again, and are
  neither shown nor counted as skipped. A merge without conflicts is `done` with nothing
  to review (`no_reviewable_lines`), unless its sides changed lines within 3 of each other,
  which are then reviewed.
- **A merge that throws away one branch's change is not reviewed for it**, in a conflict or
  not: where it holds the other branch's lines, nothing differs from that parent. A fix lost
  that way, by taking one side of a conflict or by undoing what git had merged, gets no
  finding.
- A merge of more than 16 parents is not compared or reviewed. It is `done` with nothing to
  review, and its line and `archer context` say so under the `diff` source.
- A `range` job reviews the whole diff from the merge base of `base` and `head` to `head`,
  so the changes a merge in the range brought in are reviewed with the rest, unless `base`
  holds them already: after merging `main` into a branch, `main..HEAD` is the branch's own
  changes and the resolution. Commits are never [joined](#joining-queued-commits) across a
  merge.
- Generated files are judged by the `.gitattributes` of the code under review: the commit,
  the range's head or the snapshot's tree, never the worktree.
- A `tree` job reviews uncommitted changes. When the engine takes a `turn_end` event, and no
  hosted model reviews, it
  snapshots the worktree into a git tree without touching the user's index: it copies the
  index to a temporary `GIT_INDEX_FILE`, runs `git add -A` against it, then runs
  `git write-tree`. It records `HEAD` before it starts, and the job reviews the tree
  against that commit, never against a later `HEAD`. So the code reviewed is the code
  hashed, even if the worktree changes or a commit lands before the job runs. The target is
  stored as `<base>..<tree>`, where `base` is that commit, or empty (`..<tree>`) while
  `HEAD` is unborn. The snapshot leaves unreferenced objects in the repository, which
  `git gc` removes as usual.
- A snapshot that equals the tree of its base commit, or the empty tree while `HEAD` is
  unborn, has no uncommitted changes, and neither a `turn_end` nor a review of the worktree
  adds a job for it. Such a `turn_end` also cancels the worktree's queued `tree` jobs,
  because the work they would review is now committed.
- A newer `tree` job from the same worktree cancels any older one still queued.
- Two worktrees with the same snapshot on the same base share one job, and its findings
  go to whichever reported it first. This is accepted, because it needs identical
  uncommitted changes on the same commit.

### Enqueueing

A job is unique on repository, target and `pipeline_version`. `pipeline_version` is a
constant in the code, raised when a change to the review pipeline should cause
already-reviewed commits to be reviewed again. Only jobs of the current version are
claimed. When the engine starts, it moves every queued or running job of an older version
to the current one, in one transaction, or cancels it, saying why in `error`, when a job of
the current version for the same target exists. The commit jobs a moved range joined move
with it, so a range that fails puts them back in the queue at the current version; those a
cancelled range joined go back in the queue at the current version at once, because no
range will review them. One whose commit already has a job of the current version leaves
the range instead, and stays cancelled.

Enqueueing a job that already exists merges into the existing row instead of failing:

- `priority` becomes the lower (more urgent) of the two values.
- `agent`, `session` and `transcript` are filled in if they are still empty, whatever the
  job's state. A git hook and an agent adapter often report the same commit, and the git
  hook knows less. A session and a transcript are taken only from the job's own agent, and a
  transcript only from its own session, so a job never pairs one session with another's
  transcript. A transcript the request itself carries replaces one the same session reported
  before, whose file may have moved. For a commit joined into a range, the range's job is filled in too.
- A `queued` job that was never claimed becomes due when the new request is due, if that is
  sooner and the request names an agent or is yours (see [Waiting for the transcript](#waiting-for-the-transcript)).
- A `review` event, which comes from you, puts a `failed` or `cancelled` job back to
  `queued`. A `done` job stays done unless the command was given `--force`. It also sets
  `requested` to `review`, and a commit joined into a range is answered by its range (see
  [Joining queued commits](#joining-queued-commits)).
- A `tree` job, whatever its source, puts a `cancelled` job with the same target back to
  `queued`: the worktree has returned to a state whose review was cancelled, and nothing
  else would review it.

| Priority | Value | Source |
| --- | --- | --- |
| Agent commit | 0 | A commit event with an `agent` |
| Your commit | 1 | A commit event without one, and `archer review` |
| Uncommitted changes | 2 | `turn_end` |

A `rewrite` event cancels the still-`queued` commit jobs of its old commits and, in the same
transaction, enqueues each of their new commits with the priority, agent, session and
transcript of the job it replaces: a rebase does not change whose work a commit is.
A running job is left to finish. An event naming a new commit that does not exist is
rejected whole. A pair whose old commit had no queued job enqueues nothing:

- An amend's new commit is already reported by `post-commit`.
- A commit already reviewed does not need reviewing again because it was rebased.

### Waiting for the transcript

Claude Code's hook reports a commit, with the session's transcript, only once the whole
Bash command that made it has ended. Git's hook reports it as soon as it is made, and an
idle engine would review it at once, without your request. So a job waits for the
transcript, as `queued` with `next_attempt_at` 10 seconds after the engine took the event,
when all of this holds:

- it is a `commit` job, and a hook asked for it, not you;
- its agent is `claude`, the only agent whose transcript a review reads;
- the event has no transcript, and no earlier job of the session has one to take. A session
  has one transcript, so once it is reported, the session's commits are not held up. A
  commit without a session id cannot be matched to earlier jobs, so each waits, up to its own
  report.

It ends sooner when any event reports the session's transcript: the commit's own report, the
report of a later commit of the same command, or the end of the turn. That event gives the
transcript to all of the session's `queued` and `running` jobs without one, and makes those
that waited due at once, together, so the commits of one command are joined. `archer
review` of the commit ends the wait too.

After 10 seconds the commit is reviewed without the request, so a command that commits and
then tests for minutes, or an agent whose hook never reports, does not hold it up for long.
A review reads its job's transcript from the database just before it assembles the context,
so a report that comes between the claim and then still counts. The time due is stored, so a
restart of the engine neither ends the wait nor starts it over. A waiting job counts as
queued in `archer status`.

A commit you make in a terminal has no agent and never waits, nor does Codex's.

### Joining queued commits

When the worker claims a `commit` job, it looks for other `commit` jobs it can review in
the same range:

- queued and due, so a job waiting to retry or for its transcript is left out, and of the
  current `pipeline_version`;
- from the same repository and worktree, with the same agent and session, or with none
  when the claimed job has none. An agent's jobs without a session may come from different
  sessions, so they are never joined;
- queued by a hook: a job you asked for with `archer review` (`requested` is `review`) is
  never joined, nor joins others, because you asked for that commit;
- not given back by a range that failed for good (`failed_range` is null), which is never
  joined again, nor joins others;
- on the claimed commit's chain, found with one `git rev-list --no-walk --parents` call:
  each commit is the only parent of the next, and the next is its only child among the
  queued commits. A merge commit, a root commit and a commit whose parent has no queued
  job are left alone, and a commit with two queued children ends the chain on both sides,
  so the chain does not depend on which of its commits was claimed. It grows towards
  older commits first, then newer ones.

With at least 2 and at most 10 commits, so that the range stays one change to take in at
once, one transaction cancels every joined job, the claimed one too, and adds the range job
`base..head` as `running`, where `base` is the parent of the oldest commit and `head` the
newest. The range job takes the claimed job's worktree, priority, agent, session and
transcript, and counts as many attempts as the joined commit claimed most often, this
claim included, and as many `model_failures` as the one with most, so a commit that keeps
failing keeps its backoff. Each cancelled job says
`reviewed as part of the range 4abc2bb..3c697c4` in `error`, and names the range job in
`joined_into`. The transaction checks every job again; when one has moved on since it was
read, the claimed job's agent or session was reported since, or a job for the range already
exists, nothing is joined and the claimed job runs alone. Running and finished jobs are
never joined.

A commit's review is its own job, or the range job its `joined_into` names:

- The agent's hook waits for that job. Only the hook of the range's last commit delivers
  the range's findings; see [agents.md](agents.md#what-each-hook-does).
- A request for a joined commit that is not forced is answered by its range: `merged`
  while the range is queued or running, and `already_reviewed` once it is `done`.
  `archer review` counts the commit as reviewed then. `archer review --force` puts the
  commit's own job back in the queue and clears `joined_into`, so the commit is reviewed
  on its own.
- A range that fails for good puts its commits back in the queue, due at once, with
  `joined_into` and `error` cleared and the range in `failed_range`. Each is then reviewed on
  its own, and never joined into another range, so four commits whose range the model server
  keeps failing end after 5 jobs of 8 runs.
- A `rewrite` event naming a commit of a range that is still queued, such as one waiting
  to retry, cancels the range and puts its commits back in the queue, where they can be
  joined again, before it cancels the rewritten ones and queues their new commits. A running range is left to finish.

### Worktrees that are gone

A worktree may be removed, as with `git worktree remove`, while its reviews still wait. It is
gone, too, when a folder is left at its path that belongs to another repository, not to the
one `repos.git_dir` names, as an empty folder inside another repository does:

- A queued commit or range is reviewed from another worktree of the same repository: the main
  one, or else the first linked one that is still there. The job keeps its `worktree`, which
  says where the work was done. When the repository has no worktree left, as when it was
  deleted or is bare without linked ones, the job fails.
- A queued `tree` job is `cancelled`, and says so in `error`, because the uncommitted changes
  are gone with their worktree.
- An event names only its worktree, so the repository of one that names commits is the only
  one in `repos` that has them all. The event is rejected when none has them, as in a
  repository the engine has never taken an event from, or when several do, as clones that
  fetched the commit do. An event about uncommitted changes is rejected too, and so is one
  whose folder belongs to another repository by the time the engine takes it.

### States

Job states move `queued → running → done | failed | cancelled`.

- A failed attempt goes back to `queued`, with `next_attempt_at` pushed back
  exponentially (5 s doubling, up to 10 minutes), and the reason in `error`.
- A job ends as `failed` when its error cannot be retried, such as a commit that no longer
  exists or a change git could not list or print within its time limit, even without
  pairing renamed files, or when the model server has failed it 8 times: it answered the
  engine but then timed out, broke the connection, or answered 429 or 5xx, in 8 runs of the
  job, about 11 minutes of waiting. `model_failures` counts those runs. A server that cannot be reached and a
  model that is not installed are not counted, so a job waits for them as long as it takes.
  A hosted model that gave no answer in time, or one that cannot be read, fails the job at once,
  since each try uses up your plan. `model_failures` is 0 in a job that failed for any reason but
  those 8 runs.
  Asking for the job again with `archer review` puts it back in the queue with `attempts`,
  `model_failures` and `error` cleared.
- Once a hosted model answers a review, the commits that failed because one refused them 8 times,
  as at a usage limit, and were not reviewed since go back to `queued` with `error` cleared. They
  keep `model_failures`, so each gets one try, and stays `failed` once that count is 12.
- When the engine starts, jobs still marked `running` were interrupted by a stop or a
  crash, and are set back to `queued`. A job interrupted for the first time is due at
  once, so a review stopped with Ctrl-C resumes on the next start. A job claimed *n* times
  waits the backoff of *n − 1* failed attempts, so a job that keeps crashing the engine is
  retried at growing intervals rather than straight away.

### Triage JSON

When a job is `done`, `jobs.triage` holds what [triage](review.md#triage) decided about its
change, as JSON with named fields, so that later versions can add fields without a
migration. The `summary` of a `job_finished` line carries the same object.

```json
{"skip": null, "tags": ["auth", "db", "public_api"], "risk": 2}
```

- `skip` is why the change was not reviewed: `no_reviewable_lines`, `whitespace_only` or
  `prose_only`; or `null` when it was reviewed.
- `tags` are what the change touches, in this order: `auth`, `input`, `db`, `shell`,
  `paths`, `crypto`, `web`, `config`, `cross_file` and `public_api`. A skipped change has
  none.
- `risk` is 0 to 3. A skipped change has 0.
- A job never `done`, or done before triage existed, has `NULL`. A job reviewed again keeps
  the triage of its last run that ended `done` until another does.

## Findings

### What an investigation returns

Model output must match this shape exactly. An unknown field, a missing field or a value out
of range rejects the response, and it is asked for once more. The schema is
`prompts/investigation.schema.json`. `analysis`, at most 400 characters, comes first so that
the model looks before it decides; it is checked to be text and then dropped.

```json
{
  "analysis": "Line 88 compares amount with order.total; a partly captured order passes it with more than was captured.",
  "path": "payments/refund.py",
  "evidence": "if amount <= order.total:",
  "line_start": 88,
  "line_end": 91,
  "title": "Refund can exceed the captured amount",
  "body": "`amount` is compared with the order total, not with `captured`. A partially captured order can be refunded in full.",
  "severity": "high"
}
```

The category comes from the [kind of defect](review.md#kinds-of-defect) asked about, and the
confidence from the [verification](review.md#verification). The whole-change pass answers
with `reasoning` and up to 5 such findings, each with its category
(`prompts/whole_change.schema.json`).

Categories in version 1: `logic`, `error_handling`, `resource_leak`, `contract`,
`security`, `intent`, `test_gap`, `rule`.

### Grounding

Before a finding is stored, its `evidence` must be found in the diff of the model call that
reported it, not in its context items or the rest of the prompt.

- Whitespace runs are ignored when matching.
- Near the claimed lines, the match need not start or end at a word boundary. On one run of
  each eval set, every stored finding's evidence began and ended at one (75 of 75), so a
  boundary rule would drop nothing, and it could drop a quote that starts just after an
  escape the prompt shows.
- The match must lie within one hunk. Each hunk is searched as shown, with only its lines
  after the change, and with only those before it, so that correct code is found when lines
  of the other side stand between its own.
- Evidence found nowhere in the file is tried again without the line number, marker and tab,
  or spaces for the tab, the model may have copied from the start of each line. What is
  stored is the code alone, so its [fingerprint](#fingerprint) is that of the same code
  quoted without them.
- The match must lie within `line_start..=line_end`, widened by 3 lines on each side to
  absorb small miscounts. Of several, the one that starts closest to `line_start` is taken.
  Failing that, it may lie anywhere in the file's lines shown to that call, when it is at
  only one place there and splits no word: far from the claimed lines, nothing else tells
  `load(user)` from the end of `preload(user)`. Code that one run of changed lines removes
  and adds again, such as a block the change indents, is at one place, the new one. At
  several places, nothing says which one was meant, and the finding is dropped.
- Evidence of fewer than 8 characters besides whitespace is never found, even when it is a
  whole line: most lines that short, such as `return` or `else {`, prove nothing, and as
  fingerprints they would make unrelated findings in one file the same.
- The stored line range is corrected to where the evidence actually is.
- Evidence that is nowhere in the file may be lines of the code with others left out between
  them: a model often quotes the first and last lines of what it means. Each line of the
  evidence must then be a whole line of one side of one hunk, after the change and then
  before it, in the same order, and all of them within the claimed lines widened by 3. The
  fewest lines that hold them all are taken, at most 12, and of several such runs the one
  that starts closest to `line_start`. What is stored is the code from the first of those
  lines to the last, and their numbers.
- Evidence of at least 12 characters that is nowhere in the file is last compared with the
  code itself, because a model often finds the right code and copies it almost right. Runs of
  up to 12 whole lines, after the change and then before it, are compared without whitespace
  and with `'`, `"` and `` ` `` as the same character. The most alike run is taken, then the
  shortest, when it holds the evidence as whole words or when twice their longest common subsequence is at
  least 0.85 of the characters of both. On the pairs of lines of the development set this
  agrees with the ratio of Python's `difflib`, which the 0.85 was chosen with.
  - What is stored is the code of those lines and their numbers, never the model's text.
  - The run must lie within 6 lines of the claimed ones. When the code most like the evidence
    is elsewhere in the file, the evidence names that code, and the finding is dropped.
  - Unless the run holds the evidence, both must have the same operators and digits in the
    same order: lines that differ only there, such as `allow(x)` and `!allow(x)`, are alike by
    every measure and say different things. One changed word is let through, so a quote of a
    line shown nowhere can still land on a near line that differs from it by a name.
- A finding whose evidence is not found is dropped.

### Fingerprint

```text
fingerprint = hex(blake3("archer-finding-v2\0" + path + "\0" + normalize(evidence)))
normalize(s) = s with every run of whitespace replaced by one space, then trimmed
```

- The category is not hashed in. Two passes can report one defect under different
  categories, such as `logic` and `security`, and rejecting it once must suppress both.
  Version 1 of the recipe hashed it in, and migration 3 recomputed the stored fingerprints
  (see [Schema version 3](#schema-version-3)).
- The repository is not hashed in, because fingerprints are compared only within one
  repository.
- Line numbers are left out because they shift.
- JSON carries all 64 hex characters. Human-readable output shows the first 12.
- Following renames, so that a moved file keeps its fingerprints, arrives with the
  learning milestone.

### Storing a finding

A fingerprint has at most one *live* row: one whose state is anything but `fixed` or
`stale`. The partial unique index enforces this.

- **No live row:** discard a finding too [unlikely](review.md#gate) to be real. Insert a new
  row for any other as `open`, marked `dictated` when it is dictated: its
  title, or a run of 40 characters of its body (60 for the commit message, branch and linked
  issue) outside its quotes of code the review read and of changed paths, found word for
  word in what the review read (see [review.md](review.md#gate)).
  If earlier rows exist, they are all `fixed` or `stale`. This is a regression, and the new
  row keeps the old ones as history.
- **Live row that is open, delivered, accepted or snoozed:** keep it. Update its location,
  `job_id`, `severity` and `confidence` to the latest review, and decide its `gate` again
  from the new severity and confidence, except that a finding already sent to a session
  stays `deliver`: the [gate](review.md#gate) decides what is pushed, and never takes back
  what was. The row keeps its wording, so its `dictated` stays as it was, and a `dictated`
  row is `report` whatever its severity and confidence. A dictated finding only moves the
  row: its location, `job_id` and commit. Its severity, confidence and gate
  stay the row's, since they go with the wording the row keeps, not with a claim an
  instruction chose.
- **Live row that is rejected:** drop the new finding. A rejected finding never comes back.

A finding is matched under the fingerprint of its own evidence and of each of its reports'
evidence, against both `findings.fingerprint` and `finding_fingerprints`, in one query, so
a finding worded by another pass than last time is still the same.

- **A report quotes a rejected finding:** a review first takes out of each finding the
  reports whose fingerprint a rejected finding holds, and merges the rest again, as the
  review merged them, so the best of them words it. A rejection hides only what it
  rejected, never another pass's defect merged with it. Only a finding all of whose reports
  were rejected is dropped.
- **Several live rows match:** the finding takes one whose lines overlap its own, or else
  the oldest; the others are left as they are.
- **Two findings of one review:** a row one finding of the review was stored as is not
  matched again by another; that one takes the remaining matches, or a new row. When it
  quotes the same code as the row, at another place, its fingerprint is that row's, which
  can have only one live row: the row keeps its lines, which locate it, keeps the other's
  reports, and keeps one of the two claims, so that it reads as that one claim: its
  severity, confidence, pass, category, title, body and prompt version. It keeps one the
  [gate](review.md#gate) delivers on its own before one it does not, then one that is not
  report-only, such as one refuted `not_real` or one dictated. Of two the gate delivers, it
  keeps the more severe, then the more confident; of two it does not, the more confident, then
  the more severe. The row is delivered only when the claim it keeps is, and
  never goes from `deliver` to `report`, so a report-only finding never hides one the
  review delivers, nor lends it its severity or confidence. It is `dictated` when the claim
  it keeps is, whatever it was before, and a row sent to a session never keeps a dictated
  claim: it is only moved, as above. A row a dictated finding only moved weighs the other
  claims of the review against its own values.

### Lifecycle

One rule is not built yet: nothing moves a finding to `stale` because 30 days passed with
no action. It arrives with the learning milestone. Everything else in the table is built.

| From | To | When |
| --- | --- | --- |
| `open` | `delivered` | Sent to an agent session |
| `open`, `delivered`, `snoozed` | `accepted` | Marked as real |
| `rejected` | `accepted` | **Only by you.** Overrides an agent's rejection |
| `fixed` by Archer, `stale` | `accepted` | **Only by you.** Takes back a close, unless a live finding is about the same code |
| `open`, `delivered`, `snoozed`, `accepted` | `rejected` | Marked as not a bug, with a reason |
| `open`, `delivered`, `snoozed`, `accepted` | `fixed` | Someone resolves it as fixed, or its `evidence` is gone, as below |
| `open`, `delivered`, `snoozed` | `snoozed` | `archer snooze`; `snoozed_until` is set, or replaced on a snoozed finding |
| `snoozed` | `open` | The engine's periodic tick finds `snoozed_until` has passed |
| `open`, `delivered`, `snoozed`, `accepted` | `stale` | Its file is gone, as below, or 30 days pass with no action |
| any but `fixed` and `stale` | `stale` | Migration 3 found another live finding with its new fingerprint, and kept that one |

Rules for transitions:

- **Final states.** `fixed` and `stale` are final, except that you can accept again a finding
  that Archer closed: a `stale` one, or a `fixed` one whose last verdict is `archer`'s. It is
  refused while a live finding holds one of its fingerprints, since only one may be live.
  Archer never closes a finding a second time. `rejected` is final except for your override.
- **What "fixed" means.** A finding is never marked `fixed` just because a later review
  did not repeat it: model output varies, and that review may not have looked at the
  file. Archer marks it `fixed`, with actor `archer`, only when its `evidence` text is
  gone, as the next rule says.
- **Closing outdated findings.** A finding is closed when its code is gone everywhere you
  are working. When a job for a commit or a range is done, one that triage skipped included,
  Archer checks all of the repository's `open`, `delivered`, `snoozed` and `accepted`
  findings but those the job itself reported, so it also notices a fix that arrived through
  a merge or a pull. It looks at the commits you are working on:
  - the job's commit, or the last one of its range;
  - the `HEAD` of every worktree of the repository, but for one whose folder is gone and that
    is not locked, and not the uncommitted changes there;
  - the tips that may be the default branch's: of the branch `origin/HEAD` names, as of your
    last fetch or push, of the local branch of the same name, and of the local `main` and
    `master`;
  - the tip of every local branch that has a commit the finding was reported in, merged or
    not: its own commit, and those of the jobs in `finding_reports`, so that the branch it was
    first found on counts after it was seen again on another. An old branch that still has the
    code keeps the finding open until the branch is updated or deleted.

  The finding becomes `fixed` when its evidence is in none of them, and `stale` when its file
  is in none of them either. Both record a `fixed` verdict of `archer`, whose reason names the
  job's commit, which need not be the one that made the fix:
  `the code it quotes is gone as of 3c697c4` or `its file was deleted as of 3c697c4`. The
  `closed` line of the engine names the finding, and you can
  [accept it again](commands.md#archer-resolve). Evidence is compared without whitespace and
  commas, so that reformatted code is still found. At each of those commits it is looked for:
  - at the finding's path, and at its new path if it was renamed since the finding's commit.
    When the evidence has several lines, one of them with 8 or more characters still there
    keeps the finding open; when none is that long, all those with a letter or a digit must
    still be there;
  - in every other file that was added or changed since the finding's commit, since the code
    may have moved. There, all of those lines must be found to keep it open.

  Archer leaves alone, for you or an agent to resolve:
  - a finding whose own commit is unknown, because only uncommitted changes have had it, or
    is in the history of none of those commits, such as one that was amended, rebased or
    squashed since;
  - a finding whose evidence was not in the file at its own commit, because it quotes a line
    that commit removed;
  - a finding on a file that is now over 1 MiB, is no longer a regular file, is not UTF-8
    text or holds a NUL, or cannot be read;
  - every finding from before a submodule was added or updated, since its code may be there;
  - a finding whose fix leaves any of the lines it quotes in its file, such as one that only
    removes the `try` around a call, or whose lines are all in another file that changed;
  - a finding you accepted again after Archer closed it.

  Some findings are closed though the defect is still there:
  - when the quoted line changed and the defect stayed: it was reworded, a comment at its end
    changed, or a formatter changed more than whitespace and commas, such as quotes;
  - when the code moved into a file over 1 MiB, or was renamed among more than 400 files and
    edited, so that git does not pair the two;
  - when only a remote branch, or a branch without a commit the finding was reported in,
    still has the code. A branch that was rebased no longer has that commit, and a commit
    reviewed again without the finding no longer counts as one that reported it.

  If a later review finds the defect again, it is stored as a new finding, like evidence
  that comes back (see [Storing a finding](#storing-a-finding)). Archer looks for up to 10
  seconds after each job, and later jobs start from another finding. Branches with the same
  files are checked once, and each version of a file once for a finding, but nothing is kept
  for the next job: a finding that takes more than 10 seconds on its own, as when hundreds of
  branches have each changed hundreds of files, stays open. A failure closes nothing it could
  not check, is logged as `findings_not_closed`, and never fails the review.
- **A finding's commit.** `commit_sha` is the commit, or the last commit of the range, whose
  review last reported the finding. A finding seen again in uncommitted changes keeps the
  commit it has, and it is null while only uncommitted changes have had the finding.
- **Verdict history.** Every move to `accepted`, `rejected` or `fixed` appends a row to
  `verdicts`. The finding's `state` is the current value, and `verdicts` is the history.
- **Repeats are no-ops.** Resolving a finding to the state it is already in changes
  nothing and adds no verdict.
- **Delivery.** A finding is delivered to an agent session at most once, which the
  `deliveries` primary key enforces. Viewing a finding yourself does not change its state.
- **Rounds.** One push into a session records its deliveries in one transaction, at one
  `at` that no other push, prompt or note of the session shares: the time, or 1 ms after
  the session's latest if the clock has not passed it. A session's rounds are then the
  distinct `at` of its `deliveries` later than its `prompted_at`, among those of findings
  whose job has the same agent and session. A prompt records `prompted_at` at the `at` of
  its own push, so that push is not counted. The note is due when `noted_at` is null or
  not later than `prompted_at`. The rule is in [agents.md](agents.md#rounds).
- **To act on.** The findings you can act on now are those nobody has given a verdict on:
  `open` and `delivered` ones, and `snoozed` ones whose `snoozed_until` is not after now,
  which the engine's next tick opens again. An `accepted` one is not among them: its
  verdict is given, and it waits to become `fixed`; `archer status` counts those apart, as
  `actionable::count_accepted` counts them. `archer findings`, `archer status`,
  `archer lsp` and `list_findings` show these by default, as `actionable::findings` selects
  them; `archer lsp` and `list_findings` leave out the dictated ones.

### Finding JSON for other programs

`--json` output and the agent adapters use the same object. The MCP server gives agents
text instead, for the reason in [agents.md](agents.md#mcp-server):

```json
{
  "id": 43,
  "fingerprint": "62f34de6bcf1df026bae1379cdbe3ef173b1adcab818ab0ba102f82c8772cc28",
  "worktree": "/home/ana/src/shop",
  "commit": "9fceb02d0ae598e95dc970b74767f19372d61af8",
  "path": "payments/refund.py",
  "line_start": 88,
  "line_end": 91,
  "pass": "correctness",
  "category": "logic",
  "severity": "high",
  "confidence": 0.82,
  "state": "open",
  "snoozed_until": null,
  "gate": "deliver",
  "dictated": false,
  "title": "Refund can exceed the captured amount",
  "body": "`amount` is compared with the order total, not with `captured`. A partially captured order can be refunded in full.",
  "evidence": "if amount <= order.total:",
  "model": "qwen2.5-coder:14b@sha256:…",
  "created_at": 1765532461000
}
```

`worktree` is the root of the worktree whose review last reported the finding; a
repository's worktrees share its findings, so this can differ from the worktree you run a
command in. `commit` is `null` for uncommitted changes. `snoozed_until` is when a snoozed
finding opens again, and `null` unless `state` is `snoozed`. Times are Unix milliseconds.

`gate` is `deliver` when the finding is pushed into agents' sessions, and `report` when
it is only listed, because its severity is below `delivery.min_severity` or its confidence
below `delivery.min_confidence`, or its wording was dictated (see
[review.md](review.md#gate)). `dictated` is `true` while the finding's title and body came
from a claim whose title, or a long run of whose body, its review read word for word, as a
planted instruction would dictate it; such a finding is always `report`.

A command that lists findings prints
`{"v": 2, "findings": [ … ], "reviews_to_come": 0}`. Wrapping the list in an
object lets later versions add fields without breaking readers. `archer show --json` prints
one finding's object with `"v": 1` added.

## Context

The shapes the context engine reads from repositories and prints. How they are used is in
[context.md](context.md).

### Notes

A note is a markdown file under the notes directory (`.archer/notes/` by default), in any
subfolder, starting with frontmatter between `---` lines:

```markdown
---
scope: ["payments/**", "api/refund.py"]
type: invariant
tags: [money, refunds]
---
A refund never exceeds the captured amount, even for a partial capture. See [[captures]].
```

| Key | Required | Value |
| --- | --- | --- |
| `scope` | No | One glob or a list of globs, relative to the repository root. Without it, the note is found only by links and by search |
| `type` | Yes | `invariant`, `decision`, `convention` or `gotcha` |
| `tags` | No | A list of words |

- The frontmatter is the YAML subset Obsidian writes for these keys: `key: value`,
  `key: [a, b]`, and a key alone on its line followed by `- item` lines. Values may be in
  single or double quotes, and nothing inside quotes is unescaped. Anything else, an
  unknown or repeated key included, is an error that names the file and line, and the note
  is left out. CRLF line ends and a UTF-8 byte order mark are accepted.
- Globs use `.gitignore` syntax: `*` and `?` stay within one folder, `**` crosses folders,
  a pattern without `/` matches at any depth, and one ending in `/` matches everything in
  that folder. Matching is case-sensitive.
- `[[name]]`, `[[name|alias]]` and `[[name#heading]]` link to the note whose file name,
  without `.md`, is `name`. When several notes share that name, the link goes to the one
  with the shortest path, then to the first by path.
- A note is read from the commit before the change under review, never from the worktree
  or the change, so one you have just written applies once you commit it. It must be a
  regular file of at most 16 KiB. Symbolic links are refused, the notes directory's own
  included.
- Files and folders whose names start with `.` are skipped, as Obsidian does, so a vault's
  `.obsidian` settings and `.trash` are never read. At most 2000 notes are read, the first
  by path.
- `.archer/proposed-notes/`, where agents propose notes (see
  [agents.md](agents.md#mcp-server)), is never read, even inside the notes directory, and
  the notes directory may not be inside it. A notes directory with a `.git` folder on its
  path is refused.

### Instruction rules

The rules one model call extracts from an instruction file, stored in `instruction_rules`
and validated like a review pass's output:

```json
{
  "rules": [
    {
      "text": "No unwrap, expect or panic outside tests.",
      "line_start": 12,
      "line_end": 12,
      "paths": ["crates/**/*.rs"],
      "checkable": true
    }
  ]
}
```

- `paths` are globs in `.gitignore` syntax, relative to the folder the file covers: its own
  folder for a nested `CLAUDE.md`, `AGENTS.md` or `GEMINI.md`, and the root for every other
  file. They are stored that way, because a row is keyed by content and equal content can
  sit in several folders, and joined onto the folder when used, as git reads a nested
  `.gitignore`: `*.rs` in `crates/core/` becomes `crates/core/**/*.rs`, and `/src/*.rs`
  becomes `crates/core/src/*.rs`. An empty list covers everything the file covers.
- `checkable` says whether a diff can show the rule being broken. Rules that cannot, such
  as "ask before deleting data", never reach a review.
- `line_start` and `line_end` point into the instruction file, so a finding can cite the
  rule exactly. A large file is sent in pieces of about 12 KiB, cut before its top-level
  headings, and the numbers are always those of the whole file.
- A rule is kept only if its `text` is 1 to 400 characters once trimmed, its lines are
  among those the model was shown with `line_end >= line_start`, and each of its `paths` is
  a valid glob; any other rule is dropped and counted. At most 50 rules are kept per file.
- The row is keyed by the blake3 of the file's bytes, the exact model and the prompt
  version, so a hit makes no model call. A row that no longer passes these checks is
  extracted again and replaced.

### Context JSON

`archer context --json` prints what a review of the target would read:

```json
{
  "v": 2,
  "worktree": "/home/ana/src/shop",
  "target": {"commit": "9fceb02d0ae598e95dc970b74767f19372d61af8"},
  "model": "qwen2.5-coder:14b",
  "budget": {"context_tokens": 16384, "answer_tokens": 1920, "bytes_per_token": 3.0, "ratio": "default"},
  "items": [
    {"id": 1, "source": "diff", "title": "payments/refund.py", "paths": ["payments/refund.py"], "tokens": 812, "text": "…"},
    {"id": 2, "source": "callers", "title": "Callers of refund (payments/refund.py)", "paths": ["payments/refund.py"], "tokens": 240, "text": "…"},
    {"id": 3, "source": "line_history", "title": "History of the changed lines in payments/refund.py", "paths": ["payments/refund.py"], "tokens": 45, "text": "…"}
  ],
  "chunks": [
    {"items": [1, 2], "tokens": 3473, "dropped": [{"item": 3, "reason": "over_budget"}]}
  ],
  "skipped_files": [{"path": "package-lock.json", "reason": "lockfile"}],
  "unavailable": [{"source": "static_analysis", "detail": "eslint was left out, because it runs code from this repository, which is not trusted; run `archer trust` to allow it"}],
  "left_out": [{"source": "changed_symbols", "detail": "71 symbols in 5 files past the first 20 per file, with their callers"}]
}
```

- `worktree` is the root of the worktree the command ran in. Version 1 named it `repo`.
- `target` has the same shape as in an [event](#events).
- `budget.ratio` says where `bytes_per_token` came from: `default` until the model's ratio
  is measured, then `measured`. A review job run again plans with the ratio it stored,
  which is `planned`; `archer context` never shows that. `bytes_per_token` is shown rounded
  to 3 decimals; the calls are planned with the exact ratio.
- `source` is one of the sources in [context.md](context.md#sources), in that order of
  importance. Items of one source are listed most relevant first, and those made for a
  chunk in the order of the chunks.
- The `changed_symbols`, `callers` and `definitions` items are made for each chunk, from the
  lines of the diff it holds. Two chunks can so read items with the same title and
  different texts, each listed once, with its own id.
- `paths` names the changed files an item is about. An item about the whole change, such
  as the intent, has an empty list and goes to every chunk.
- An item's `tokens` are those of its text with its delimiters. A diff item's are those of
  its rendered diff.
- `chunks` are the model calls the review makes: the items each one reads, and the items
  left out of it and why (`over_budget`). A chunk's `tokens` are those of its largest
  prompt: exactly the messages `archer context --prompt` prints for it, the system prompt
  included, with the longest of its tasks, so they are more than its items add up
  to: here about 2,421 tokens of instructions and delimiters, plus 812 and 240.
- `skipped_files` are changed files that are never reviewed, and why: `lockfile`,
  `vendored`, `binary`, `generated`, `ignored` (by `.archerignore`) or `over_diff_limit`
  (past the 8 MiB of diff a review reads, or the 1 MiB of changes to `.archerignore` and
  `.gitattributes`), in path order.
- `unavailable` says which sources, or parts of them, could not be built: a tool missing
  or not trusted, a time limit, the model server down, or git or the database failing. A
  missing tool is never silent.
- `left_out` says what the sources built but capped to stay within their limits, one entry
  per source, summed over the change. A line too long for any call is here, under `diff`,
  and so are scoped notes past their quarter of the window, under `notes`. Under
  `changed_symbols` are an incomplete code index, said once per review, the changed
  files too large or too slow to parse, by name, and the files a partial clone lacks,
  counted once whichever tree or source met them.

## Install manifest

`archer init` records every change it makes to a repository in the install manifest,
`<git common dir>/archer/manifest.json`, which is `.git/archer/manifest.json` in a
plain clone. `archer uninstall` reads it to undo exactly those changes, newest first.
One manifest serves all the worktrees of a repository. After `archer init` in a fresh
clone, answering yes to its question, it holds this, written on one line, with the hashes
shortened here:

```json
{
  "v": 2,
  "changes": [
    {
      "kind": "wrote",
      "hook": "post-commit",
      "hooks_dir": {"in": "git_common_dir", "path": "hooks"},
      "blake3": "860436566b7d75a7…"
    },
    {
      "kind": "wrote",
      "hook": "post-rewrite",
      "hooks_dir": {"in": "git_common_dir", "path": "hooks"},
      "blake3": "9a38cdebb242fcc7…"
    },
    {"kind": "excluded", "line": "/.claude/settings.local.json", "created": "nothing"},
    {
      "kind": "claude_hooks",
      "worktree": "main",
      "created": "file_and_directory",
      "added_keys": ["hooks", "PostToolUse", "PostToolUseFailure", "Stop", "UserPromptSubmit",
                     "SessionStart"]
    },
    {"kind": "mcp_server", "worktree": "main", "command": "/Users/ana/.cargo/bin/archer"},
    {"kind": "excluded", "line": "/CLAUDE.local.md", "created": "nothing"},
    {"kind": "claude_instructions", "worktree": "main", "created": "file"},
    {"kind": "installed"}
  ]
}
```

- `changes` holds one record per change, in the order they were made. Its kinds are
  `wrote`, `moved`, `excluded`, `claude_hooks`, `mcp_server` and `claude_instructions`,
  and `installed`, which records no change to a file. Their fields are described once,
  with the JSON `init` prints, in [commands.md](commands.md#the-install-manifest).
- Each change is recorded before it is made, and the file is saved after every change, so
  a run that stops part way leaves a manifest `uninstall` can still use.
- The file is written to a temporary file beside it and renamed into place, so a reader
  sees one whole version. Once it records nothing, it is removed, with the lock file and
  the `archer/` directory.
- A reader refuses a manifest that is not a regular file, is over 1 MiB, does not parse,
  has an unknown field, or has a `v` other than `1` or `2`.
- `v` is `2`. A manifest of version `1`, which Archer wrote before git hooks' records
  named their `hooks_dir` and before the `installed` record existed, is read as what it
  stands for now: a `wrote` or `moved` record without `hooks_dir` gets the hooks
  directory git uses now, where Archer then always put its hooks, or the repository's own
  `hooks` when git now uses a folder outside the repository, which `init` refused then
  too; and a manifest with a `wrote` or `claude_hooks` record gets `installed`, while one
  holding only other records, such as the `excluded` line or `mcp_server` that
  `uninstall` most often has to leave, does not. Reading it changes nothing: it is
  written as version `2` the next time `init` or `uninstall` saves it.
- `install.lock` beside it is an exclusive lock that `init` and `uninstall` hold while they
  run, so two runs take turns.
- `new.<process id>.<n>` beside it is a file `init` or `uninstall` is about to rename over
  a file of the worktree, such as `CLAUDE.local.md`, written here because git never shows
  it. One a killed run left goes with the `archer/` directory.
- A repository counts as one where Archer is installed while its manifest holds the
  `installed` record, which `init` adds once it has finished, and which `uninstall`
  removes before it undoes anything else. So a repository where `init` could only print
  what to add, as for husky or a settings file git tracks, counts, and the hooks you add
  by hand act; an `init` stopped part way, and the records `uninstall` had to leave, such
  as an `excluded` line or an `mcp_server` it could not check, do not count. The Claude
  Code and Codex hooks act only in such a repository (see
  [agents.md](agents.md#where-the-hooks-go)).

What `archer init --codex` adds to Codex is not in any repository, so it is recorded in
the user-level manifest, `install/manifest.json` in the state directory, with its own
`install.lock` and `new.` files beside it, read and written exactly as a repository's.
Its kinds are `codex_hooks`, with `created` and `added_keys` as for `claude_hooks`,
`codex_mcp_server`, with the `command` the server runs, and `codex_instructions`, with
`created`, and each names the `codex_home` it was made in, Codex's folder. Every record
names the same one: `init --codex` and `uninstall --codex` refuse, before they change
anything, to run with a `CODEX_HOME` that names another. A user-level manifest of
version `1` may have records without `codex_home`; each is read as made in the Codex
folder `CODEX_HOME` names now, where Archer then always made its changes, and written
with it the next time the manifest is saved.

```json
{
  "v": 2,
  "changes": [
    {
      "kind": "codex_hooks",
      "codex_home": "/Users/ana/.codex",
      "created": "file",
      "added_keys": ["hooks", "PostToolUse", "Stop", "UserPromptSubmit", "SessionStart"]
    },
    {
      "kind": "codex_mcp_server",
      "codex_home": "/Users/ana/.codex",
      "command": "/Users/ana/.cargo/bin/archer"
    },
    {"kind": "codex_instructions", "codex_home": "/Users/ana/.codex", "created": "nothing"}
  ]
}
```
