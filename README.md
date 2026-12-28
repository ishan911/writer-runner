# writer-runner

Runs the bsfg Content Writer's four stages (research, write, humanize, proofread) for many
drafts at once. Laravel keeps everything else: it claims a stage and pushes a command on Redis;
this program runs it and writes the result to the same `description_drafts` row the PHP jobs did.

The contract (Redis keys, command format, tables, config export) is owned by the Laravel repo:
**`bsfg/spec/writer-runner.md`**. Read it before changing anything that crosses the seam.

One process serves bsfg (the home site: login, keys, AI settings) and every site connected to it, each
with its own database, Redis number and prompts. How to connect one: "Connecting a site" there.

## Layout

| Path | What |
|---|---|
| `src/main.rs` | CLI, queue loop, heartbeat, orphan requeue, graceful shutdown |
| `src/pipeline.rs` | the stages and the chain (ports of the `Jobs\*` classes) |
| `src/pipeline/tags.rs` | "Research deeper": one search for more tags, reported to Laravel |
| `src/pipeline/meta_again.rs` | "Regenerate meta" for a connected site (bsfg does its own) |
| `src/providers/` | OpenAI (chat + Responses research, streamed), Phrasly, AI detector; the retry rule |
| `src/writer/` | ports of the PHP writer rules: prompts, text, guard, meta, phrases, settings |
| `src/db.rs` | MySQL reads and writes, Eloquent behaviour reproduced (finished_at, Activity) |
| `src/redis.rs` | command queue, heartbeat, LiveBuffer, ResultCache |
| `src/web/` | the batch review page: login from Laravel's signed link (`auth.rs`), the rows (`rows.rs`), signed calls to Laravel (`laravel.rs`), a batch's start and progress (`batch.rs`), the sites it serves (`sites.rs`), and the page itself (`app.html`, `app.css`, `app.js`, built into the binary) |
| `src/php.rs` | PHP functions whose exact output reaches a prompt (`json_encode`, `strip_tags`, …) |
| `deploy/` | the systemd user unit, `install.sh`, which installs a release on the server, and the page's `htaccess` |
| `.github/workflows/release.yml` | tests every push; a `v*` tag builds the static binary and publishes a release |

## Run

```bash
cargo test                       # unit tests, providers against a mock server, the page's login
                                 # (stop, ownership, live, sites and others also need a database: see tests/stop.rs, top lines)
cargo run -- --site ~/domains/dev.bestfreesexgames.com          # the queue loop
cargo run -- --site … --once 123 --stage 1 [--claim]           # one stage, then exit
```

It reads `<site>/storage/app/private/writer-runner/config.json`, written by
`php artisan description-writer:export-config` (run on every deploy). Nothing reads `.env`.

## Release

1. Bump `version` in `Cargo.toml` (the tag must match it, or the workflow fails) and commit.
2. `git tag v0.1.1 && git push origin main v0.1.1`. The workflow tests, builds the static
   `x86_64-unknown-linux-musl` binary in `rust:alpine` (the host is glibc 2.28, so nothing
   dynamically linked) and publishes the binary, `install.sh`, the unit and `SHA256SUMS`.

## Deploy

On the server, as the site account:

```bash
~/writer-runner/install.sh v0.1.1     # or: latest
~/writer-runner/install.sh --status
~/writer-runner/install.sh --rollback # the version before
```

It downloads and checks the release, puts it in `~/writer-runner/<version>/`, flips the `current`
symlink (the old one becomes `previous`), updates the unit if it changed, and restarts every
enabled `writer-runner@<site>`. A restart waits for the stages in flight (up to 8 min). It keeps
the last 3 versions.

**Laravel first.** When a release writes a column a migration adds, run the site's
`git pull && scripts/deploy.sh` before `install.sh`, or every stage fails on the unknown column.

**Once per server:**

1. A fine-grained GitHub token, repository `ishan911/writer-runner` only, permission
   Contents: read, in `~/writer-runner/.token` (`chmod 600`). The repo is private.
2. The script itself, the first time:
   ```bash
   curl -fsSL -H "Authorization: Bearer $(cat ~/writer-runner/.token)" \
     -H "Accept: application/vnd.github.raw" -o ~/writer-runner/install.sh \
     https://api.github.com/repos/ishan911/writer-runner/contents/deploy/install.sh
   chmod 700 ~/writer-runner/install.sh
   ```
   After that each install replaces it with the release's copy.

**Once per site:** `systemctl --user enable --now writer-runner@<site>` (after the first
install, which puts the unit in place), then in Content Writer settings switch **Engine** to
Rust (refused while there is no heartbeat). Logs: `~/writer-runner/<site>.log`.

**The web page**, per site: `WRITER_RUNNER_URL`, `WRITER_RUNNER_SECRET` and `WRITER_RUNNER_LISTEN` in the
site's `.env`, its config export, then a restart; `deploy/htaccess` in the subdomain's document root as
`.htaccess`, with that site's port. The log says `web page up`, or why not.

**Another site on the same page:** its config file's path in the home site's `WRITER_RUNNER_SITES`, the home
site's config export, then a restart. It has no unit of its own: `writer-runner@<site>` is for the home site
only. The log says `writer-runner started site=…` for each; one that fails is tried again every minute.

## Rules

- **One behaviour, two languages.** The writer rules also run in PHP (saving edits, the queue). A rule
  change lands in both, with the parity fixtures updated (`bsfg/spec/writer-runner.md`, "Parity").
  The page's "clean" rule has its own cases: `tests/fixtures/writer-page-cases.json`, a copy of bsfg's.
- **Retry only what the provider never ran** (refused connection, 429, 5xx). Never a timeout or a
  broken stream: the provider bills those whatever we do.
- Messages that reach the draft (`error`, Activity) are the PHP ones, word for word.
