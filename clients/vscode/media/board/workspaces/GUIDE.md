# Workspaces in Entomatica

Orbit, Tracks, Edition and Deck are workspaces: whole-page layouts over the same board. Lanes, Inbox, Focus and Table are the original layouts, and Lanes is the default. Every one of them shows the same tasks and offers the same actions.

Choose a layout with the tabs at the top of a workspace, with **Layout for this view** on an original layout, or in **Controls**. The shared layout is kept by the `entomatica` command, so every board and every client on this computer opens with it. A layout chosen for one view stays with that view.

## Change a workspace without code

Open **Customize** in a workspace. Change a value to see it on the board, then choose **Apply changes**. Cancel discards the edit. **Restore defaults** loads the original settings into the editor, and Apply keeps them.

**Theme JSON** shows the recipe as text. Copy it to keep a backup, or paste it into the same workspace on another computer.

| Recipe key | What you can change |
| --- | --- |
| `name` | The label on the switcher, up to 20 characters. |
| `colors` | Every listed colour, as a six-digit hex value such as `#21d4c5`. |
| `font`, `textSize`, `density` | System, serif or mono type, 13 to 21 pixels, and compact, regular or roomy spacing. |
| `navigation`, `inspector`, `composer` | Navigation at the top, bottom, left or right. Details on the right, on the left or wide. The new-task form in the centre, on the right or at the bottom. |
| `sort`, `order` | Board order, title or most recent. The five states, once each, in the order you want them. |
| `toolbar` | The order of search, customize, create and tools. Keep one of each. |
| `keys` | The keys for previous, next, open, search, create and customize. J, K and P are reserved. |
| `options` | What each workspace declares for itself, such as the number of nodes in Orbit. |

A recipe is data. Nothing pasted into the editor runs as JavaScript, HTML or CSS.

Recipes are stored in the shared look under `workspaces`, one for each workspace. `entomatica look` prints the whole look, and `entomatica look --reset` removes it. The lists a workspace keeps for one board, such as Edition's reading list and Deck's slots, are stored in that board under `ui.ws.<workspace>`.

## Make a fifth workspace in code

1. In `clients/vscode/media/board/workspaces/`, copy one pair, for example `orbit.js` and `orbit.css`, under a new lowercase name. Both files take the same name.
2. In the script, change the `id` passed to `Entomatica.register` to that name, and give it a `name` of its own. The id is what the shared look and the saved lists are stored under.
3. Add both files to `clients/vscode/media/board/manifest.js`, after `deck`. The editor and the browser harness in `test/harness.html` both build the page from this list.
4. Open `test/harness.html?layout=<id>` through a local web server to see it with sample tasks. No command runs there.

A workspace is trusted code that ships with the client. It is never loaded from a project folder, a recipe or an address on the network.

`kit.js` holds what the four share: the switcher, search, the task list, the inspector, the new-task form and the Customize dialog. A workspace's `render(ui, parts)` draws its own centre from the tasks in `ui.tasks` and reports clicks through the helpers in `ui`. It does not read files, run anything or answer a session.
