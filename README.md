# writer-runner

Runs the bsfg Content Writer's four stages (research, write, humanize, proofread) for many
drafts at once. Laravel keeps everything else: it claims a stage and pushes a command on Redis;
this program runs it and writes the result to the same `description_drafts` row the PHP jobs did.

The contract (Redis keys, command format, tables, config export) is owned by the Laravel repo:
**`bsfg/spec/writer-runner.md`**. Read it before changing anything that crosses the seam.

## Layout

| Path | What |
|---|---|
| `src/main.rs` | CLI, queue loop, heartbeat, orphan requeue, graceful shutdown |
| `src/pipeline.rs` | the stages and the chain (ports of the `Jobs\*` classes) |
| `src/providers/` | OpenAI (chat + Responses research, streamed), Phrasly, AI detector; the retry rule |
| `src/writer/` | ports of the PHP writer rules: prompts, text, guard, meta, phrases, settings |
| `src/db.rs` | MySQL reads and writes, Eloquent behaviour reproduced (finished_at, Activity) |
| `src/redis.rs` | command queue, heartbeat, LiveBuffer, ResultCache |
| `src/php.rs` | PHP functions whose exact output reaches a prompt (`json_encode`, `strip_tags`, …) |
| `deploy/` | the systemd user unit |

## Run

```bash
cargo test                       # unit tests + providers against a mock server
cargo run -- --site ~/domains/dev.bestfreesexgames.com          # the queue loop
cargo run -- --site … --once 123 --stage 1 [--claim]           # one stage, then exit
```

It reads `<site>/storage/app/private/writer-runner/config.json`, written by
`php artisan description-writer:export-config` (run on every deploy). Nothing reads `.env`.

## Deploy (per site)

1. Build a Linux binary (`x86_64-unknown-linux-musl`, static: the host is glibc 2.28).
2. Upload to `~/writer-runner/<version>/`, point `~/writer-runner/current` at it.
3. `cp deploy/writer-runner@.service ~/.config/systemd/user/` once, then
   `systemctl --user daemon-reload && systemctl --user restart writer-runner@<site>`.
4. In Content Writer settings, switch **Engine** to Rust (refused while there is no heartbeat).

## Rules

- **One behaviour, two languages.** The writer rules also run in PHP (saving edits, the queue). A rule
  change lands in both, with the parity fixtures updated (`bsfg/spec/writer-runner.md`, "Parity").
- **Retry only what the provider never ran** (refused connection, 429, 5xx). Never a timeout or a
  broken stream: the provider bills those whatever we do.
- Messages that reach the draft (`error`, Activity) are the PHP ones, word for word.
