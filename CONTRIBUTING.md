# Contributing to Entomatica

Website: https://entomati.ca · Project rules: [AGENTS.md](AGENTS.md) · License: GNU GPL v3 (`GPL-3.0-only`)

## Privacy and git hygiene

This repository (`r-spring/entomatica`) is public. Never commit or push private data, secrets, API keys, personal email addresses, personal user paths, internal machine names, or internal session logs/postmortems.

- Install the local commit/push guards once per clone:
  ```sh
  node tools/install-hooks.js
  ```
- Run the full repository check before opening a PR or pushing:
  ```sh
  node tools/privacy-check.js --all
  ```
- Commit with a GitHub noreply email address, not a personal email.

## Licensing and attribution

All code in this repository is licensed under **GPL-3.0-only** (see `LICENSE`). When adapting code or behavior from an external source, carry forward the attribution comment with:

- source path relative to the upstream repository (not a local ignored folder),
- repository name,
- branch/revision,
- license (`GPL-3.0-only`), and
- a short summary of changes.

## Design rules and transparency

- Keep the Rust engine usable independently of an editor on both Windows and Linux.
- Never hide running agent sessions, implicitly grant approvals, or call model providers automatically or out of sight.
- Leave task titling to each provider's default IDE method rather than auto-title helpers.
- Do not start real provider sessions in automated tests; use stand-ins and disposable temp directories.

## Checks

Run focused checks that cover what you changed, and note in your PR what remained untested:

- Rust engine: `cargo check --workspace --locked --tests` (and the specific test covering your change)
- VS Code client: `npm test` in `clients/vscode`
- Privacy guard: `node tools/privacy-check.js --all`

### Board performance and stability

In `clients/vscode`, run `npm run test:performance` with the same Chromium and Playwright setup as `npm run test:page`. It compares full and incremental updates at 100, 1,000 and 5,000 tasks. Set `BOARD_BUDGET_MS=16` on a quiet reference machine to enforce a 16 ms median for 1,000 tasks. Timings cover message handling through browser layout and exclude the engine, transport and paint.

`npm run test:soak` replays 2,880 updates representing eight hours on a 1,000-task board. It samples retained JavaScript heap, DOM nodes, listeners and cumulative Chromium main-thread task time. Set `BOARD_REALTIME=1` for an eight-hour wall-clock run. Both modes use invented tasks and start no providers.

## Publishing the Rust command

Keep the versions in `Cargo.toml` and `clients/vscode/package.json` in sync.
Pushing a `vX.Y.Z` tag runs the release checks, compiles the crate and creates
the GitHub release. The same workflow then publishes `entomatica` immediately.
Publishing a release directly on GitHub also triggers the crates.io job.
The package includes its LongHoriZen sources. Its standalone test crates stay private.

The crates.io trusted publisher for `entomatica` is `r-spring/entomatica`,
workflow `release.yml`, environment `release`. GitHub supplies a short-lived
credential after the package checks pass. No stored Cargo token is needed.

Running **Release** by hand with an empty input rehearses the build without
publishing. To retry just crates.io for a published release, run
`gh workflow run release.yml --ref main -f crates_tag=vX.Y.Z`. This checks out
the released tag, leaves GitHub assets alone and skips an already published
version. Run `bash packages/crates.test.sh` to exercise the safeguards offline.
