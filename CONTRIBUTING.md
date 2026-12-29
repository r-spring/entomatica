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

All code in this repository is licensed under **GPL-3.0-only** (see `LICENSE`). When adapting code or behavior from `r-spring/entomatical` or another source, carry forward the attribution comment with:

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
