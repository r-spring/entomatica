# Board interface review

The main source of clutter was the space above the first task. A narrow Control Desk showed a provider grid, five detailed recipe buttons and a decision list before the task columns. Opening New task showed the recipes again, above the prompt. The sidebar could also run out of room for Settings. The changes below keep the prompt and the next decision easier to reach.

## Choosing a look

The comparison image in the media folder, **board-themes.png**, shows the same sample tasks in three 416-pixel Lanes sidebars. From left to right they are Paper, Spruce and Graphite.

| Theme | Best fit | Visual choices |
| --- | --- | --- |
| Paper | Reading longer task descriptions | Warm light background, serif type, fine borders |
| Spruce | Following a few active tasks | Dark green surfaces, round cards and a lime primary action |
| Graphite | Scanning a queue | Compact spacing, square cards and lavender actions |

Use the theme menu in the board header. The board remembers the layout separately, so changing colours leaves your task arrangement in place.

## What changed

| Area | Finding and change |
| --- | --- |
| Board header | Four workspaces replaced the standard header. The same theme menu now moves into each active header. Extra actions can wrap without covering the first row. |
| VS Code title bar | Open Board in Editor stays visible. Add Task, Settings and full-text Search Tasks live in the view menu. Full-text search includes answers. The board's search filters its visible task list. |
| Control Desk | Recipe details could push decisions below the fold. Narrow boards use compact recipe names and keep the details in the tooltip. Expand Recipes in New task to apply or manage presets. |
| Lanes | A blocked task could name the same dependency twice. The tile now omits the identical status line while retaining the dependency chip. |
| Inbox and Table | A visible search field replaces the extra magnifier in the board header. The search shortcut remains available. |
| Focus | Opening a task with a live terminal could interrupt rendering when the key buttons were created. Each button now keeps its own keyboard focus identifier. |
| Orbit, Tracks, Edition and Deck | The theme name and search field competed for space. In narrow sidebars search gets its own row. Tools offers Customize when its toolbar button is absent. Workspace colours explicitly changed in Customize keep priority. |
| New task and editing | The destination menu uses Panel, Terminal and VS Code terminal, in that order when supported. Terminal survives closing the editor. Closing the VS Code terminal ends that session. Existing task and provider choices are preserved. |
| Edit theme | Search finds settings by group or label. Style an individual part includes card actions, form fields, menus, accounts, notifications, chat and layout-specific regions. |

## Editing without losing control

**Theme editor…** moves, resizes, restyles and hides parts on a sample board in a tab of its own ([how it works](vscode.md#layouts-and-themes)). The steps below are for **Edit theme…**, the list of settings on the board itself.

1. Choose **Edit theme…** in the header. Duplicate a saved theme to keep the original.
2. Open **Style an individual part**. Choose a part from the list or use **Pick on board**. Click a visible element to select similar elements. The action underneath stays idle. Escape cancels the picker.
3. Change text colour, background, text size or corners. Clearing a field restores its inherited value. Use the other groups to set density, fonts, status colours and visibility.
4. Name and save the theme to share it across boards. Export makes a portable JSON file. Cancel preview discards unsaved edits.

The editor controls the board webview. VS Code owns its window chrome, native menus and terminal, and each provider owns its conversation panel. Protected actions remain available. Keyboard bindings, message delivery and switches that change launch behaviour stay in Settings. High contrast keeps editor colours.

The review used the real board page with sample tasks. It covered the nine layouts, narrow headers, the composer, theme preview and saved styles. It did not exercise live provider sessions or an installed extension.
