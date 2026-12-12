# Commands

What each `archer` command does, what it prints and how it exits. Every command:

- runs without asking questions and is safe to run twice;
- prints results on stdout and errors on stderr;
- prints JSON instead of text with `--json`, errors included, as
  `{"error": {"message": "…", "causes": ["…"]}}` on stdout;
- exits 0 on success, 1 on failure and 2 when its arguments are wrong.

The event and target shapes are specified in [data-model.md](data-model.md#events).

## `archer review`

```text
archer review [<target>] [--force] [--json]
```

Asks the engine to review:

| `<target>` | What is reviewed |
| --- | --- |
| left out | Your uncommitted changes, untracked files included |
| `<rev>` | One commit, such as `HEAD` or `a1b2c3d` |
| `<base>..<head>` | The commits after `base`, up to and including `head`. An empty side means `HEAD`, as in git |

Revisions are resolved before anything is sent, so a name git does not know fails at once.
A finished review is not repeated unless you pass `--force`.

With no target and nothing uncommitted, it prints
`Nothing to review: no uncommitted changes.` and sends nothing.

If the engine is running, the request is queued at once:
`Queued a1b2c3d for review.` Otherwise it is saved for the engine's next start:
`` Archer isn't running, so the request was saved. Run `archer` to review it. ``

**Exit status:** 1 when the directory is not in a git worktree, a revision is unknown, the
range is empty, or the request could be neither sent nor saved.

**JSON:**

```json
{"v": 1, "target": {"commit": "9fceb02d0ae598e95dc970b74767f19372d61af8"}, "delivered": "engine"}
```

- `target` is shaped like an event's target: `{"commit": …}`,
  `{"range": {"base": …, "head": …}}` or `{"worktree": null}`, with full commit ids.
- `delivered` is `engine` when the engine took the request, or `spool` when it was saved.
- With nothing to review, `"nothing_to_review": true` replaces `delivered`.

## Plumbing

These commands are hidden from `archer --help`. Archer's hooks run them, not you.

### `archer notify`

```text
archer notify [--agent <claude|codex|cursor|gemini>] [--session <id>] commit
archer notify [--agent <claude|codex|cursor|gemini>] [--session <id>] rewrite <amend|rebase>
```

The git hooks `archer init` installs run it: `post-commit` runs `notify commit`, and
`post-rewrite` runs `notify rewrite`, passing git's `<old> <new>` lines on stdin. It sends
the event to the engine, or saves it when the engine is not running. `--agent` and
`--session` name the agent and session that caused it, for agent adapters.

It never fails or slows down a commit. Whatever its arguments, it prints nothing, exits 0
and finishes within 50 ms; only `--help` prints. Arguments after the event's own are
ignored, in case a later git passes more. When something goes wrong, it records
nothing and writes one line to `archer.log` in the state directory (see
[data-model.md](data-model.md#where-data-lives)).
