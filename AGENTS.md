# Entomatica

This is the single scrubbed public repository for Entomatica (`r-spring/entomatica`, site `https://entomati.ca`), which supersedes `r-spring/entomatical-public`. The original Entomatical app has its own repository, release channel and live data. Work here must never publish to or install over that app.

- **Strict privacy:** Never commit or push private data, personal email addresses (use GitHub noreply), personal user paths, internal machine names, secrets, or internal logs/postmortems. Run `node tools/install-hooks.js` once per clone to enable local guards, and run `node tools/privacy-check.js --all` before pushing. See `CONTRIBUTING.md`.
- Keep the Rust engine usable independently of an editor. Support Windows and Linux. Keep new private runtime state separate from the original app's data, accounts, folders and hooks.
- Preserve visibility and user control of running sessions. Do not hide agents, implicitly grant approvals or start real provider sessions in tests.
- Give the user full transparency and control over every model call (never call providers automatically or out of sight; leave task titling to each provider's default IDE method rather than auto-title helpers), and keep the UI clean and information-dense (Robert, 2026-12-23).
- Carry forward GPL-3.0-only attribution and license text when adapting code: record the source path relative to `r-spring/entomatical`, repository, revision, license and changes.
- Build and install locally with `cargo install --path . --locked` from the repository root for the command, and `npm run package` in `clients/vscode` for the sidebar (installed with `code --install-extension entomatica.vsix --force --profile "Entomatica"`). Tagged releases are built by `.github/workflows/release.yml`.
- Follow focused checks: run the least check that covers what changed, use disposable data, and state what remained untested.
- In a Claude Code cloud session (`CLAUDE_CODE_REMOTE` is `true`), follow `docs/cloud-sessions.md`: where each check runs, how to try the sidebar in VSCodium, and pushing your own branch often.
