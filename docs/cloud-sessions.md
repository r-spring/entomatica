# Working on Entomatica in Claude Code's cloud

A cloud session runs on a Linux machine of its own (about 4 processors, 16 GB of memory and 30 GB of disk), so
builds and tests take nothing from your computer. It takes from the same Claude usage limits as local work.

## Set up once

1. Connect GitHub at [claude.ai/code](https://claude.ai/code), through the Claude GitHub app. `/web-setup` in a terminal
   also works, but it sends your `gh` sign-in to your Claude account, with every permission that sign-in has.
2. Make an environment named `Entomatica` there and add this repository to it. Leave network access on **Limited**, with
   package managers allowed.
3. Put this in its setup script. It runs the setup in the copy of the repository that the machine already has:

   ```sh
   setup=$(find / -xdev -path '*/tools/cloud/setup.sh' -print -quit 2>/dev/null)
   [ -n "$setup" ] && bash "$setup"
   exit 0
   ```

4. Choose it for sessions you start from a terminal: `/remote-env` in `claude`.

## Start and steer

Run these in the editor's own terminal, in the project's folder. Push first: the machine sees only what is on GitHub.

| To | Do |
|---|---|
| Start a task | `claude --cloud "What to do"` |
| Send it more | `claude -p "More to do" --cloud SESSION_ID` |
| Watch it, and answer it | [claude.ai/code](https://claude.ai/code), the Claude desktop app or the phone app |
| Bring it to this computer | `claude --teleport` |

The **Cloud** tab in the Claude extension's session history opens a *copy* on your computer. What you say there does
not reach the cloud session. Entomatica's board does not list cloud sessions yet.

## Where each check runs

| Check | Where | Command |
|---|---|---|
| Engine | the cloud session | `cargo test --locked` |
| Sidebar | the cloud session | `npm test` in `clients/vscode` |
| The board's page | the cloud session | `PLAYWRIGHT_CORE=/opt/entomatica-tools/node_modules/playwright-core npm run test:page` in `clients/vscode` |
| The sidebar in a real VSCodium | the cloud session | `cargo build --locked && xvfb-run -a node tools/cloud/editor.js` |
| Windows, and everything together | GitHub | push the branch, then start the `CI` workflow on it |

`tools/cloud/editor.js` opens the board with two made-up tasks, starts none of them, and leaves pictures in
`.scratch/editor`. Give it a script of your own to click through what you changed; its first lines say how.

## Rules for a cloud session

- Commit and push to your own branch often. An idle machine can be reclaimed, and what was not pushed goes with it.
- One task, one branch. Two sessions that change the same files at once lose the time they saved.
- Leave merging into `main` to the user.
- Never sign in to a provider or start a real provider session there. The tests use stand-ins.
