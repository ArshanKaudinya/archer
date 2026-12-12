# Archer

[![CI](https://github.com/ArshanKaudinya/archer/actions/workflows/ci.yml/badge.svg)](https://github.com/ArshanKaudinya/archer/actions/workflows/ci.yml)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-informational)](#license)

A local code reviewer that runs beside your coding agent.

Open a second terminal next to Claude Code, Cursor, Codex or Gemini CLI and run `archer`.
Every commit is reviewed by a model running on your own machine, and the findings go back
to the agent that wrote the code so it can fix them. No code leaves your computer.

> **Status: pre-alpha.** This repository currently contains the project scaffolding only.
> Nothing below works yet. The design is in [docs/architecture.md](docs/architecture.md).

## What it will do

- **Review every commit automatically.** A git hook notifies Archer, which reviews the change
  with a local model served by [Ollama](https://ollama.com).
- **Give the reviewer real context.** The diff, the callers of changed code, related tests,
  line history, your project's `CLAUDE.md` / `AGENTS.md` rules, and its own notes.
- **Keep the noise down.** Each finding must quote the code it is about and survive a second
  pass that tries to refute it before anyone sees it.
- **Close the loop with the agent.** Findings reach the agent through its hooks and an MCP
  server. The agent verifies each one, fixes the real ones, and reports back a verdict.
- **Learn as it goes.** Accepted, rejected and missed findings build a per-repo memory, so
  reviews improve the longer Archer runs.
- **Show its work.** A live terminal screen shows what is being reviewed, what was sent, and
  what the agent said.

## How it fits together

```text
git hooks / agent hooks / CLI
            │  notify
            ▼
   ┌─────────────────────────── archer ───────────────────────────┐
   │  job queue → context engine → review engine → findings store │
   │                    ▲                ▲                        │
   │              notes, symbols      Ollama                      │
   └──────────────────────────────┬───────────────────────────────┘
                                  │  deliver            ▲ verdicts
                                  ▼                     │
                     agents (hooks, MCP) · editors (LSP) · you
```

## Roadmap

| Milestone | Scope |
| --- | --- |
| M1 · Core loop | Engine, job queue, git hooks, findings store, Claude Code adapter |
| M2 · Context engine | Symbols, callers, tests, static analysis, notes, context budgeting |
| M3 · Review engine | Triage, specialist passes, refutation, caching |
| M4 · Delivery | MCP server, Cursor / Codex / Gemini adapters, LSP, live terminal |
| M5 · Learning | Finding lifecycle, suppressions, stats, self-tuning, bug memory |
| M6 · v0.1 | `archer init`, `archer doctor`, packaging, docs |

## Setup

You need a stable [Rust toolchain](https://rustup.rs) (1.89 or newer) and git 2.34 or newer.

```sh
git clone https://github.com/ArshanKaudinya/archer.git
cd archer
cargo build --release
```

The binary is written to `target/release/archer`. To put it on your `PATH`:

```sh
cargo install --path crates/archer-cli
```

## Running

```sh
archer --version
archer --help
```

That is everything the current build does. Once the core loop lands, you will run `archer`
in a terminal beside your coding agent and leave it open.

## Documentation

- [docs/architecture.md](docs/architecture.md): what Archer is, how its parts fit together,
  and the roadmap.
- [docs/commands.md](docs/commands.md): what each command does, prints and returns.
- [docs/agents.md](docs/agents.md): how findings reach coding agents such as Claude Code,
  and how they answer.
- [docs/development.md](docs/development.md): toolchain, commands, repository layout, and the
  conventions the code follows.

## Contributing

Contributions are welcome once the core loop lands. Until then, design feedback in issues is
the most useful thing you can offer. See [CONTRIBUTING.md](CONTRIBUTING.md) and the
[Code of Conduct](CODE_OF_CONDUCT.md).

To report a security problem, follow [SECURITY.md](SECURITY.md). Please do not open a public
issue for it.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion
in this project by you, as defined in the Apache-2.0 license, shall be dual licensed as above,
without any additional terms or conditions.
