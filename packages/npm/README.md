# Entomatica

**All your AI accounts in one workspace.** A board of Claude, Codex, Grok and Antigravity tasks, every account on one board, that you can run from any terminal.

```sh
npm login --scope=@r-spring --auth-type=legacy --registry=https://npm.pkg.github.com
npm install -g @r-spring/entomatica --registry=https://npm.pkg.github.com
```

GitHub asks everybody to sign in first. The password is a [personal access token (classic)](https://github.com/settings/tokens) with the right `read:packages`.

This installs the `entomatica` command for 64-bit Windows (x64) and Linux (x64 and arm64). Nothing is compiled and nothing is downloaded after the install. On Linux, if global `npm install -g` fails with `EACCES`, use a user-owned npm prefix (such as nvm, Volta, or `npm config set prefix ~/.local`) rather than running with `sudo`. You bring the agents you already use, installed and signed in.

```sh
cd your-project
entomatica init
entomatica watch
```

`init` makes a board in this folder. `watch` opens it in the terminal: add a task, start it, and see it work.

Includes **Native Add-on System v2**: manage local companions and the capability-gated Add-on Bus with `entomatica addons ...` ([architecture](https://github.com/r-spring/entomatica/blob/main/docs/addons/v2/README.md)).

**Using VS Code or VSCodium?** Install the extension instead, from the [VS Code Marketplace](https://marketplace.visualstudio.com/items?itemName=r-spring.entomatica) or [Open VSX](https://open-vsx.org/extension/r-spring/entomatica). It brings this command with it.

- [Wiki](https://entomati.ca/wiki/): tutorials, every feature, and how it all works
- [Source, issues and releases](https://github.com/r-spring/entomatica)

Before you update, end the sessions this command keeps running: Windows does not replace a program that is in use.

No telemetry. GPL-3.0-only.
