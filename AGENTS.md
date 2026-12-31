# Entomatica

This is the single scrubbed public repository for Entomatica (`r-spring/entomatica`, site `https://entomati.ca`).

- **Strict privacy:** Never commit or push private data, personal email addresses (use GitHub noreply), personal user paths, internal machine names, secrets, or internal logs/postmortems. Run `node tools/install-hooks.js` once per clone to enable local guards, and run `node tools/privacy-check.js --all` before pushing. See `CONTRIBUTING.md`.
- Keep the Rust engine usable independently of an editor. Support Windows and Linux. Keep runtime state self-contained under `.entomatica/` and `~/.entomatica/`, separate from provider data, accounts, folders and hooks.
- Preserve visibility and user control of running sessions. Do not hide agents, implicitly grant approvals or start real provider sessions in tests.
- Give the user full transparency and control over every model call (never call providers automatically or out of sight; leave task titling to each provider's default IDE method rather than auto-title helpers), and keep the UI clean and information-dense (Robert, 2026-12-23).
- Keep code and assets licensed under GPL-3.0-only (see `LICENSE`). When adapting external code, carry forward its license and attribution.
- Build and install locally with `cargo install --path . --locked` from the repository root for the command, and `npm run package` in `clients/vscode` for the sidebar (installed with `code --install-extension entomatica.vsix --force --profile "Entomatica"`). Tagged releases are built by `.github/workflows/release.yml`.
- Follow focused checks: run the least check that covers what changed, use disposable data, and state what remained untested.
- In a Claude Code cloud session (`CLAUDE_CODE_REMOTE` is `true`), follow `docs/cloud-sessions.md`: where each check runs, how to try the sidebar in VSCodium, and pushing your own branch often.
