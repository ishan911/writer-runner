# Later, not started: own login, own API keys and a balances page

## Context

Today people reach the writer page through a signed link from the bestfreesexgames (bsfg) admin. The page asks bsfg on every change whether they are still an admin, and it uses the API keys in bsfg's `.env`. With several sites connected, the page should stand on its own.

**Your decisions**
- **Logins and API keys** both go in the writer's own `.env` file on the server. Changing one means editing the file and restarting.
- **Two kinds of account:** owners see the keys and balances page; writers do not.
- **Own login only.** The link in the bsfg admin stays, but opens the login page.
- **Real balances only**, no estimates.
- **No phone code** for now.

## What can be shown for each provider

Checked in the providers' own API docs, 2026-12-28:

| Provider | Remaining balance | What the page shows |
|---|---|---|
| GPTZero | Yes, `GET /v3/usage-stats` (`credits_left`, `credits_used`, `cycle_end`, `plan`) | Credits left and used, plan, renewal date |
| OpenAI | No documented endpoint. Only spend, and only with a separate admin key | Key works or not (`GET /models`, free), out of credit or not, billing link |
| Phrasly | None in the docs pages read | Result of the last real call, out of credit or not, billing link |

- "Out of credit" comes from real calls: OpenAI `insufficient_quota`; Phrasly 402, or 429 without `Retry-After`.
- Phrasly has no free test call, so after a restart it says "not used yet" until the first text.
- `credits_left` is empty on GPTZero's Enterprise plan. The page then shows credits used only.

## How it will work

One file per writer program: `~/writer-runner/<site>.env`, mode 0600, for example `dev.bestfreesexgames.com.env`.

```
WRITER_SESSION_SECRET=…                      # 32+ characters
WRITER_USER_1="danny|owner|Danny|$argon2id$…"    # login | role | name | scrambled password
WRITER_USER_2="anna|writer|Anna|$argon2id$…"
OPENAI_API_KEY=…
PHRASLY_API_KEY=…
PHRASLY_DETECT_KEY=                          # optional, else PHRASLY_API_KEY
GPTZERO_API_KEY=…
```

- `writer-runner add-user` asks for the details and password and prints the line to paste. Passwords are never stored readable.
- **No silent fallback:** a missing key is an error that names it. bsfg's key is never used instead.
- **bsfg keeps its own keys** in its `.env` for its other AI tools (tag names, FAQs, game approval checks). When you replace a key, replace it in both places.
- **Dev and live** have separate files, so separate logins and keys.
- **If bsfg's website is down**, you can still log in and write for jerkdolls. The program still needs bsfg's exported settings file and database.

## Changes

### 1. writer-runner (0.10.0)
- **New `src/env.rs`:** reads the file (`dotenvy`), checks users, secret and permissions, and puts the keys over `cfg.raw` in `main.rs` before connected sites are loaded. `OpenAi`, `Phrasly`, `Detector` and `Caps::beside` then need no change.
- **`src/web/auth.rs`:** replace links (`read_link`, `UsedLinks`) with password checks (`argon2`), one at a time to save memory. Reuse the signed `__Host-writer` cookie and its 12 hours. The cookie also carries a fingerprint of the password, so changing a password or removing a person signs them out after the restart.
- **Wrong passwords:** 5 per login and address, then a 15-minute wait, plus an hourly limit per login. One answer for a wrong name and a wrong password.
- **`src/web/mod.rs`:** `/login`, `/logout`, and `/api/account` for owners only; `/auth` goes. The existing `own_page` check also covers login. New `login.html` and `login.js`.
- **`src/web/laravel.rs`:** every site gets the same signed-name call; the user-number signature and the `/me` check go. `/api/start` still asks bsfg for the "not connected yet" names, but works without an answer.
- **`src/providers/mod.rs`:** remember each provider's last success or failure, hooked in where `send_with_retry` returns.
- **New `src/web/account.rs`:** the balances, kept for 5 minutes, with a Refresh button. Keys show only their last 4 characters.
- **Page:** "Keys and balances" (owners) and "Log out" in the header. Everyone sees a warning when a provider is out of credit.
- **Regenerate meta on bsfg** moves to `pipeline/meta_again.rs`, as jerkdolls already does, so the page's OpenAI calls all use the writer's key.
- **`deploy/install.sh`:** refuses this version when a site has no `.env`, before anything is switched.

### 2. bsfg
- **`RunnerSignature` and `VerifyWriterRunner`:** also accept the signed name (same format as jerkdolls). The old form stays until live's writer is updated.
- **History:** a name matching exactly one bsfg admin is recorded as that person, otherwise as "AI Writer". This affects the record only, never the permission.
- **`WriterRunsLinkController`:** redirects to the login page once a setting is on; live keeps its current link until then.
- **`ExportRunnerConfig`:** unchanged for now, as live's older writer still needs the keys in it. Removing them is a `docs/BACKLOG.md` row for after live moves.

### 3. jerkdolls
No change: it already accepts signed names.

### 4. Documentation
`bsfg/spec/writer-runner.md` (login, keys, "Connecting a site"), `bsfg/docs/BACKLOG.md`, and the writer-runner README (the `.env`, adding a person, replacing a key).

## Order

1. bsfg accepts both signatures, with tests.
2. writer-runner, with tests.
3. **Dev, when you say so:** bsfg first, then the `.env`, then the program. I copy the three keys over on the server without displaying them. You run `add-user` yourself, so I never see your password.
4. Live later, as a separate step you approve.

## Verification

- **`cargo test`:**
  - right and wrong passwords, waiting after 5 tries, removed person, changed password, an old cookie
  - a writer is refused `/api/account`; no full key appears in any answer or log
  - a missing key is an error, never taken from bsfg's file
  - balances against a mock server: normal, empty `credits_left`, 401, out of credit, provider down
  - jerkdolls works while bsfg's website does not answer
- **bsfg:** its writer tests, with both signature forms and the name matching.
- **Local, in a browser:** both programs with a fake AI: log in, switch site, balances page, log out.
- **On dev:** log in, compare GPTZero's credits with its dashboard, and check that refreshing uses no credits (its docs are not clear on that). One paid text (about $0.08) only with your go-ahead.

## Risks

- **A login page open to the internet** without a phone code: one leaked password is enough to spend credit. Use long, unique passwords. Full keys are never shown on the page.
- **Restarts:** adding a person or changing a key pauses writing for up to 8 minutes while current texts finish.
- **Everyone is logged out once** when this goes in.
