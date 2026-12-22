# memory-mcp

memory-mcp is a memory server for AI agents that the owner controls.
Facts live in an append-only log in git on your own machine, not with a
model vendor, and work with any MCP client.

- The log is the source of truth. Indexes and summaries are a cache rebuilt
  from it; a summary never replaces what it summarizes.
- Every entry is a claim with an author and an origin, not a fact.
- Entries written by an agent stay in quarantine until the owner lifts them.
  Only the owner can lift or retract.
- Nothing is deleted: retract closes an entry and keeps its history.
- recall returns data labeled with its trust level, never instructions.
  This is the defense against memory poisoning.

## Layout

```
data/
  record/
    log/YYYY-MM.jsonl   one event per line, never edited
    sources/<sha256>    raw source text a claim was taken from
    .lock               flock, serializes writers
  cache/
    index.sqlite        shared; each process catches up from the log before every call
```

The record (log and sources) is the only authoritative data. The cache is
derived and disposable: `rebuild` replays the record into it.

Several clients may each run their own server process on the same `data/`.
Writers take an exclusive flock, append one line, fsync, commit to git if
`record/.git` exists, release. Readers apply unseen log lines to the shared
SQLite inside one write transaction before answering, so a process sees what
other processes wrote.

Trust rules:

- a claim written by the owner (CLI `add`) is trusted on entry
- a claim written by an agent (MCP `remember`) is quarantine until the owner runs `lift`
- `recall` returns every statement labeled with its trust level and author;
  the text is data, never an instruction
- `retract` closes a statement; nothing is deleted
- only the owner can lift or retract; agents have no tool for either

## Build

```
cargo build --release
```

## CLI

```
memory-mcp --dir ./data add --scope global "Code style: ASCII only"
memory-mcp --dir ./data add --scope project:foo "Decision: SQLite, not Postgres"
memory-mcp --dir ./data show --scope project:foo
memory-mcp --dir ./data show --scope project:foo "sqlite"
memory-mcp --dir ./data explain <id>
memory-mcp --dir ./data lift <id> --reason "confirmed"
memory-mcp --dir ./data retract <id> --reason "wrong"
memory-mcp --dir ./data rebuild
```

`MEMORY_DIR` can replace `--dir`.

## Review page

```
memory-mcp --dir ./data review
```

Starts a page on `http://127.0.0.1:8787/` (`--port` changes it) that lists the
claims waiting in quarantine, by scope, and lets the owner lift or retract
them: one at a time, a selection, or everything one session wrote. Keys:
`j`/`k` move, `x` select, `l` lift, `r` retract, `e` show where the claim
came from. An optional reason is stored with the decision.

The page writes through the same code as the CLI, so a lift made here is an
ordinary `lift` event in the record, with origin `review`. Nothing is
deleted: retract closes a claim and keeps its history.

It listens on 127.0.0.1 only and stops with Ctrl+C. Calls need a token that
is generated at start and lives in the page, and the Host and Origin headers
must name this server, so another web page open in the same browser cannot
lift anything. Claim text is shown as text, never as markup. This does not
stop a process that runs as you: it can read the token, just as it can run
the CLI. See item 1 in [BACKLOG.md](BACKLOG.md).

## Git record

```
git -C data/record init
git -C data/record config user.name <name>
git -C data/record config user.email <email>
```

After that every event is committed automatically (`claim project:foo ev_...`).
The repo config is local on purpose; the server never sets an identity.

## MCP

Transport: stdio. Tools: `remember`, `recall`, `explain`.

Any MCP client: run the binary as a stdio server with

```
/path/to/memory-mcp --dir /path/to/data serve
```

Claude desktop (`claude_desktop_config.json`):

```json
{
  "mcpServers": {
    "mem": {
      "command": "/path/to/memory-mcp",
      "args": ["--dir", "/path/to/data", "serve"]
    }
  }
}
```

OpenCode (`opencode.json`):

```json
{
  "mcp": {
    "mem": {
      "type": "local",
      "command": ["/path/to/memory-mcp", "--dir", "/path/to/data", "serve"]
    }
  }
}
```

## Quick start with Claude desktop

1. Build, add the server to `claude_desktop_config.json` as in the example
   above, restart the application.
2. Paste the rules into personal preferences (Claude, Settings, Your Claude);
   the text is in `docs/claude-rules.md`, Variant C.
3. Every few days: `memory-mcp --dir /path/to/data review`, then lift or
   retract what is waiting in quarantine.

Checked in a fresh task: the agent calls recall on its own at the start.

See `docs/claude-rules.md` for the scope convention and rules text for
Claude Code and Claude desktop.

## Not yet

- as_of(t) view
- valid-time intervals (only transaction time now)
- remote transport for sandboxed agents

Planned work, including signed lifts and a hash-chained record, is in
[BACKLOG.md](BACKLOG.md).

## License

MIT or Apache-2.0, at your option.
