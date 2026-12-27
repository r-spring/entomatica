# Choosing a board by how you work

The biggest obstacle to fast scanning is that a fact changes shape, colour and location between views. Blue can mean Codex, Running or simply the fourth screen in Deck. An eye means Review in one place and Peek in another. A new user has to learn the legend. A frequent user has to keep relearning it.

## Who each existing design serves

| Design | Best use | What slows people down | Change first |
| --- | --- | --- | --- |
| Control Desk | Dispatching work across providers | Provider tiles, recipes and expanded decisions fill the first screen. The same urgent tasks appear again below. | Keep capacity in a single line. Bring the actual blocked tasks to the top once. |
| Lanes | Watching work move through stages | A long answer or agent tree moves the next title down. A provider edge competes with the status stripe. | Keep titles and actions aligned. Put the full answer and tree in the open card. |
| Table | Comparing a large queue | Short rows are excellent, but one expanded agent tree occupied about six ordinary rows. A dependency appeared in both Task and Now. | Use a fixed summary row and one place for the blocker. |
| Inbox | Processing one request after another | The empty inspector says only “Select a card.” At medium widths an agent badge crowded the elapsed time. | Explain what selecting does. Keep elapsed time in a reserved column. |
| Focus | Answering a question or reviewing one result | “Needs you”, “Waiting for you”, “Asked you something”, “Question” and “Now” all precede the question. | Start with the question, the wait time and a clear way to respond. |
| Orbit | Exploring a task family | Equal distances from the centre suggest a relationship even between unrelated tasks. Pages split the network. | Centre a selected parent and place actual children around it. |
| Tracks | Investigating stalls and handoffs | Provider and status repeat in both the row label and the time bar. The event log competes with the chart. | Reserve horizontal space for time. Mark waits, failures and handoffs directly. |
| Edition | Catching up after time away | The masthead and repeated lead story push the answer below the fold. Line breaks in choices disappear. | Preserve paragraphs and choices. Lead with changes since the last visit. |
| Deck | Watching a few live sessions | Slot colours look like provider or health signals. “Full card” changes the panel in place while “Open task” opens an inspector. | Label slots with numbers. Reserve colours for task facts. Name the two actions “Expand here” and “Open details”. |

## Two different reading patterns

**An experienced operator compares many tasks.** Put the same facts in the same places. Allow a short title, one current fact, a compact provider and model label, elapsed time and a primary action. A second line earns its place when it explains an exception. Keep the full conversation, file list and agent tree one action away.

**A new coder needs to know what to do next.** Start with one invitation to describe a small task. Explain where it will run and what it can change before starting. Group work by what the person needs to do. A task waiting for an answer belongs above a task still working. A finished response needs a clear path to review the changes. Opening details should never silently run anything.

## How an advanced card should read

| Position | Meaning | Visual cue |
| --- | --- | --- |
| Left edge | Task state | Amber question, blue activity, violet review, neutral clock or subdued check. Pair the shape with words. |
| First line | Identity | Stable task number, bold title and right-aligned age. Keep digits the same width. |
| Agent field | Who is working | Provider initials in a small coloured square. Model in plain text. A short meter shows effort. |
| Current line | What changed or what is blocking progress | One verb or question. Reserve red for an actual failure and show the reason. |
| Exception area | Risk and dependencies | Shield for bypass, branch for isolated work, linked task number for a dependency. Show each once. |
| Right edge | What I can do | A predictable main action, a details target and a separate Stop action for live work. |

A task can be ready for review and have failed checks. The review state stays violet and the failed check gets its own red warning. The card should preserve both facts without colouring the entire card red.

## Recommended themes

Offer two starting points in the header. Show the current theme by name and keep palette choice separate. Give each option a small preview of the same task. Keep the other views available for particular jobs, such as investigating a stall in Tracks. Switching themes should preserve the selected task, draft, filters and keyboard shortcuts.

### Starter for new coders and people new to VS Code

Build from Inbox. Replace the empty inspector with the next useful step. Keep one simple list in the sidebar. In a wide editor tab, open details alongside the list so people can still see where they came from.

1. **Start.** Show the current project and one **New task** button. Offer an editable example such as “Explain where the homepage is defined and how I can preview it.” Show the selected agent, what it can change and where it will open before the person starts. Explain Panel, Terminal and VS Code terminal in terms of where to find the session again. Put model tuning, recipes and automation under **More options**.
2. **Track.** Put **Needs your answer** first, then **Ready to review**, **Working**, **Queued** and a collapsed **Done**. Omit empty groups. Keep Stop visible on live work. When a task needs help, show the actual question and a button that names where to reply.
3. **Finish.** Open a short result with changed files and any failed checks. Explain what marking a task done does. Keep review separate from accepting edits or granting permission.

A question in the **Needs your answer** group could read this way.

~~~text
Fix the sign-in form                       4 min ago
Should the form remember the email address?
[Reply in panel]                  [Details] [Stop]
~~~

The heading supplies the state. The card spends its space on the decision. Preserve a multi-line question and its choices. If the task fails, give the recovery step first and keep technical output in Details.

### Operator for people managing many sessions

Build from Table. Use aligned columns in the editor and compact stacked cards in the sidebar. Compare the same task with the Starter example.

~~~text
? Waiting   Fix the sign-in form     [CX] GPT-5   Panel    4m
            Should the form remember the email address?    [Reply] [Details] [Stop]
~~~

In the real row, use provider initials alone with an accessible full name and put the model beside them. Reserve a fixed slot for the task number. Show the account only when there is a choice. Keep a short count of active child sessions beside the parent and expand the tree on demand. If checking a dependency is the next action, link its task number directly in the blocker line.

At sidebar width, keep state, title and age together. Put agent, model and destination on the next line. Give a blocking question priority over routine activity. Move secondary commands into an overflow menu before shrinking type. Keep the focused row in place when a session updates.

## What to change first

1. **Fix the shared visual language.** Use a question mark for input, a play symbol for running, a document for review and a check for done. Give Details one label everywhere. Use muted provider tints only inside square badges. Keep the state colour on the edge. Use a distinct outline for keyboard focus. Check that each meaning survives greyscale.
2. **Remove duplicates within a view.** Keep one task entry per list, one location for each blocker and one primary action. A count can link to the filtered tasks. It does not need a second list of those tasks.
3. **Let users tune the structure.** In the theme editor, expose field order, visibility, spacing, text size, wrapping, section order and expansion defaults alongside colours. Preview a waiting task, a failed check and a long title at both widths. Keep the action, permission warning and live session controls reachable.
4. **Evaluate each audience separately.** Ask a newcomer to start a task, leave the board, find it again, answer a question and inspect changes. Ask an operator to locate the oldest unanswered question, identify its agent and find a review with failed checks without opening cards. Record wrong clicks and missed warnings alongside time.

## Evidence and limits

These observations use the same 27 sample tasks in the nine board views, with an editor-width comparison at 1,130 pixels and narrow sidebar examples. In the sample, Control Desk's first regular card started about 570 pixels down. The Table view had ordinary rows around 35 pixels tall and one running task about 220 pixels tall. These measurements describe this sample only. The recommendations are a design critique, not results from a study with novice or advanced users.
