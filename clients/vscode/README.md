<p align="center">
<a href="https://robertspring.ca"><img src="https://img.shields.io/badge/robertspring.ca-5B5BD6?style=for-the-badge&logo=firefoxbrowser&logoColor=white" alt="My website: robertspring.ca"></a>
<a href="https://buymeacoffee.com/r.spring"><img src="https://img.shields.io/badge/Buy_me_a_beer-FFDD00?style=for-the-badge&logo=buymeacoffee&logoColor=black" alt="Buy me a beer"></a>
<a href="https://ko-fi.com/rspring"><img src="https://img.shields.io/badge/Ko--fi-FF5E5B?style=for-the-badge&logo=kofi&logoColor=white" alt="Support me on Ko-fi"></a>
<a href="https://github.com/sponsors/r-spring"><img src="https://img.shields.io/badge/Sponsor_on_GitHub-EA4AAA?style=for-the-badge&logo=githubsponsors&logoColor=white" alt="Sponsor on GitHub"></a>
<a href="https://github.com/r-spring/entomatica"><img src="https://img.shields.io/badge/Star_this_repo-24292F?style=for-the-badge&logo=github&logoColor=white" alt="Star this repo"></a>
</p>

<p align="center"><img src="https://raw.githubusercontent.com/r-spring/entomatica/main/clients/vscode/media/icon.png" width="96" alt=""></p>

<h1 align="center">Entomatica</h1>

<p align="center"><b>All your AI accounts in one workspace. One extension to rule them all, and in the dark theme bind them.</b></p>

<p align="center">
<a href="https://marketplace.visualstudio.com/items?itemName=r-spring.entomatica"><img src="https://img.shields.io/badge/VS_Code-Marketplace-0078D4" alt="VS Code Marketplace"></a>
<a href="https://open-vsx.org/extension/r-spring/entomatica"><img src="https://img.shields.io/open-vsx/v/r-spring/entomatica?label=Open%20VSX" alt="Open VSX version"></a>
<a href="https://github.com/r-spring/entomatica/releases/latest"><img src="https://img.shields.io/github/v/release/r-spring/entomatica" alt="Latest release"></a>
<a href="https://github.com/r-spring/entomatica/blob/main/LICENSE"><img src="https://img.shields.io/github/license/r-spring/entomatica" alt="License"></a>
<a href="https://github.com/r-spring/entomatica#no-telemetry"><img src="https://img.shields.io/badge/telemetry-none-2ea44f" alt="No telemetry"></a>
<a href="https://github.com/r-spring/entomatica#built-in-rust-for-solo-coders"><img src="https://img.shields.io/badge/built_in-Rust-B7410E?logo=rust" alt="Built in Rust"></a>
<a href="https://entomati.ca"><img src="https://img.shields.io/badge/web-entomati.ca-5B5BD6" alt="entomati.ca"></a>
<a href="https://entomati.ca/wiki/"><img src="https://img.shields.io/badge/wiki-how_it_all_works-0E7490" alt="Wiki: how it all works"></a>
</p>

**Want to use every AI sub across multiple providers through one interface, instead of constantly switching back and forth?**

**Want to track the progress of your tasks without constantly reading walls of text and tab switching?**

**Want to just do the work, without having to bend over backwards to accommodate stupid UI decisions by out-of-touch engineers at the major AI companies?**

### YEAH, ME TOO! That's why I made this.

It's not an extension, it's a total conversion mod in the old video game modder sense, for VS Code and VSCodium. It takes all those different prompt input boxes and puts them in one damn tab, with all the info you need and so much more. Claude, Codex, Grok and Antigravity, every account, one board. And it's not a harness: your agents stay your agents.

![A task goes from New task to Queued, Running, Review and Done on the board](https://raw.githubusercontent.com/r-spring/entomatica/main/docs/media/board.gif)

## Why not just switch editors?

I want to work in VS Code/Codium because I hate walled gardens and golden jail cells. I love the flexibility and customization, and I have spent too much time getting it just how I like it to switch to T3 Code, Cursor or Windsurf, which are all great in their own ways but have huge drawbacks too. Or worse yet, the craptastic IDEs farted out by Anthropic, Codex, Google and the rest.

If you feel the same way, start using it. It works with the big four providers pretty seamlessly, and you'll find an option or a solution for the pain points of long-horizon development in an IDE.

## Works out of the box

1. Install **Entomatica** from the [VS Code Marketplace](https://marketplace.visualstudio.com/items?itemName=r-spring.entomatica) or [Open VSX](https://open-vsx.org/extension/r-spring/entomatica).
2. Click the Entomatica button (two stacked diamonds) in the activity bar, then **Create board**.
3. Choose **New task**, pick an agent, and go.

The engine comes inside the extension on 64-bit Windows (x64) and Linux (x64 and arm64). You bring the agents you already use, installed and signed in. On anything else, [build the command from source](https://github.com/r-spring/entomatica/blob/main/docs/reference.md#build-and-install) first. Want only the command, for a terminal? The wiki has [every way to install it](https://entomati.ca/wiki/install.html).

## Want the whole story? There's a wiki

This page is the short version. **[entomati.ca/wiki](https://entomati.ca/wiki/)** has the rest:

- **Tutorials**, step by step: your first task, two agents side by side, several accounts, and scripting the board.
- **Every feature**, each on its own page, with every setting and every command.
- **How it all works** under the hood: the engine, the board's database, the live feed, the panels, and what it does and doesn't touch on your computer.

## Make it yours

**Fourteen layouts.** Starter, Operator, Control Desk, Lanes, Inbox, Focus, Table, Orbit, Tracks, Rundown, Rails, Timesheet, Edition and Deck.

![The same tasks in all fourteen layouts](https://raw.githubusercontent.com/r-spring/entomatica/main/docs/media/layouts.gif)

**New to managing agents?** Open **Themes → Theme editor…** and try a [beginner theme](https://github.com/r-spring/entomatica/blob/main/docs/vscode.md#beginner-themes) on sample tasks. **First Steps** puts questions first. **Team View** shows who is working on what. **Catch Up** brings replies, checks and changed files together after a break.

**Eleven palettes, and your own.** Try Paper for warm light, Spruce for soft edges or Graphite for compact rows. In **Theme editor…**, drag parts, resize them or change their appearance, then save your theme or export it as a file. **Edit theme…** has colors, fonts and sizes in a list.

![The board in nine of its themes](https://raw.githubusercontent.com/r-spring/entomatica/main/docs/media/themes.gif)

**Don't like my interface? Build your own.** The whole engine is a command you can script. `entomatica follow` streams the live board as JSON, and it is the same feed this extension is drawn from. See [Clients](https://github.com/r-spring/entomatica/blob/main/docs/reference.md#clients).

## Native Add-on System v2

Want analytics, model-selection advice, workflow helpers, or 3D spatial monitor companions plugged straight into your board—without fragile provider hooks, polling hacks, or hidden LLM calls? Entomatica ships **Native Add-on System v2**:

- **4 tiers, 16 opt-in capabilities.** Every permission is explicit and grouped by risk: **Tier 1** sanitized telemetry (`telemetry.*`, salted opaque IDs with zero prompts, paths, or titles) → **Tier 2** local workspace, process, activity, multi-board, and pull-only inspection streams (`board.*`, `inspect.ondemand`) → **Tier 3** confirmation-gated host actions (`action.*`) → **Tier 4** declarative UI slots and CSP-sandboxed panels (`ui.slots`, `ui.panel`).
- **Local Bus v2 protocol.** Managed bundles and standalone companions talk to the Rust engine over a per-user Windows named pipe (current-user-SID DACL) or Linux Unix socket (`0600`) with constant-time 256-bit token auth, atomic `grant_epoch` revocation, single-use snapshot cursors, and zero silent network or prompt leakage.
- **Verified Rust core, full CLI & native VS Code UI.** Built with a pure zero-I/O Rust core backed by Kani bounded proofs, 14 `entomatica addons ...` CLI commands, and a native **Settings → Add-ons** manager hosting declarative slots and live `--ea-*` theme-synced panels.

Read the [Add-on System v2 architecture](https://github.com/r-spring/entomatica/blob/main/docs/addons/v2/README.md) or the [Add-on System v2 release writeup](https://github.com/r-spring/entomatica/blob/main/docs/addons/v2/release-writeup.md).

## You stay in control

- **Nothing runs out of sight.** Every session opens where you can watch it, type into it and stop it.
- **You set the permissions.** Each task shows its agent's own permission modes. New tasks start on the most permissive one, then on whatever you last used for that agent. You can set a fixed default for each agent in Settings.
- **Work stays separate.** Give a task its own git worktree, and its changes stay on their own branch until you bring them in.
- **Boards from elsewhere start nothing** until you trust them.
- **No provider passwords, API keys or sign-in tokens are stored.** Each agent keeps its own sign-in; Entomatica keeps only random local IPC and panel adoption keys in `.entomatica/` and `~/.entomatica/`.

## No telemetry

Entomatica sends no usage data to me or anyone else. Your board is a file in your project. Your agents talk to their own providers, as they always do, and Entomatica asks each agent's own program how much of your allowance is used (set `entomatica.usage.refreshMinutes` to 0 to turn that off). Otherwise it goes online only for things you set up, such as downloading a speech model for dictation or linking an Asana task.

## Built in Rust, for solo coders

The engine is written in Rust and runs without an editor too: `entomatica watch` shows the live board in any terminal. It is made for one person running a lot of AI help: several agents at once, several accounts each, how much of each allowance is left, and one place that says who needs you.

## Please complain!

If you think I missed something, [PLEASE COMPLAIN](https://github.com/r-spring/entomatica/issues)! I'm just one guy, but I'll do my best to include it or fix it, especially if you [buy me a beer](https://buymeacoffee.com/r.spring) or [sponsor me on GitHub](https://github.com/sponsors/r-spring). I only have so many tokens to burn, but I really will do my best. You don't even have to be nice about it :D

<p align="center">
<a href="https://buymeacoffee.com/r.spring"><img src="https://img.shields.io/badge/Buy_me_a_beer-FFDD00?style=for-the-badge&logo=buymeacoffee&logoColor=black" alt="Buy me a beer"></a>
<a href="https://ko-fi.com/rspring"><img src="https://img.shields.io/badge/Ko--fi-FF5E5B?style=for-the-badge&logo=kofi&logoColor=white" alt="Support me on Ko-fi"></a>
<a href="https://github.com/sponsors/r-spring"><img src="https://img.shields.io/badge/Sponsor_on_GitHub-EA4AAA?style=for-the-badge&logo=githubsponsors&logoColor=white" alt="Sponsor on GitHub"></a>
<a href="https://github.com/r-spring/entomatica"><img src="https://img.shields.io/badge/Star_this_repo-24292F?style=for-the-badge&logo=github&logoColor=white" alt="Star this repo"></a>
</p>

---

[Wiki](https://entomati.ca/wiki/) · [Extension guide](https://github.com/r-spring/entomatica/blob/main/docs/vscode.md) · [Command reference](https://github.com/r-spring/entomatica/blob/main/docs/reference.md) · [Contributing](https://github.com/r-spring/entomatica/blob/main/CONTRIBUTING.md) · [GPL-3.0-only](https://github.com/r-spring/entomatica/blob/main/LICENSE)

<sub>The recordings show the real board with made-up tasks.</sub>
