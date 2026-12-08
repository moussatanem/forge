# Forge desktop UI

The desktop app (`apps/desktop`) is a thin client of the `forged` daemon. It draws state and
sends requests; processes, PTYs, git and storage all live in the daemon. This page describes the
layout and how to move around it.

## 1. Principles

- **A terminal, not an IDE.** Shells and agents are terminal tabs. There is no editor, no file
  explorer and no language tooling. Review is read-only.
- **Terminal behaviour wins.** Keys, scrollback, splits, copy/paste and TUIs work as in any good
  terminal. App shortcuts are chosen so they do not take keys a shell or TUI needs (see
  [Keymap](#9-keymap)), and a "terminal keys first" mode turns nearly all of them off while a
  terminal is focused.
- **Layers, not modes.** Rich views (agent transcript, diff, inbox, control room) sit on top of or
  next to the terminal. Closing them returns to the terminal.
- **The daemon owns state.** Quitting the app never stops a shell or an agent. Reopening the app
  reattaches to everything still running.
- **Keyboard first.** Every action has a shortcut from one keymap table.

## 2. Layout

```
+-----------+--------------------------------------------+-----------+
| Sidebar   | Tab bar                                    |           |
|           +--------------------------------------------+ Agent     |
| Projects  | Main area: tabs, each a tree of split      | panel     |
|  worktree | panes (terminal, agent, diff)              | (agent    |
|   agent   |                                            |  tabs     |
| Shells    |                                            |  only)    |
+-----------+--------------------------------------------+-----------+
| Status bar: connection, live agent activity, keys mode, Inbox N    |
+---------------------------------------------------------------------+
```

- **Sidebar.** Projects (git repositories) contain worktrees; each worktree lists its agents.
  A worktree row shows its branch (or short commit), a dot with the number of changed files,
  bold text when something there needs attention, and an agent count. Below the projects sits
  **Shells**, the workspace for terminals not tied to a worktree; agents whose worktree is
  unknown appear under "Other". A filter box narrows everything. "Add project" opens a folder
  picker and registers the repository containing the folder.
- **Main area.** Tabs for the active workspace, each holding a tree of split panes.
- **Agent panel.** For agent tabs: plan, files changed, and a slot for the timeline. Collapsible.
- **Status bar.** Connection state, what the current worktree's agents are doing, the keys mode
  toggle, and the Inbox button with its pending count.
- **Overlays.** Command palette, jump palette, composer, inbox slide-over, control room.

## 3. Navigation

A **workspace** is either one worktree or Shells. Exactly one workspace is shown at a time;
clicking a worktree or Shells in the sidebar (or using the jump palette) switches to it.

- Each workspace keeps its own tabs and splits. Switching away does not close or stop anything:
  its terminals stay attached and keep running, and come back exactly as left.
- New terminals open in the worktree's directory (Shells: the daemon's default directory).
- Agents open as tabs in their own worktree's workspace.
- A worktree you are not looking at shows a bold name and a dot when one of its agents updates
  or needs you. Unread marks are UI-only and clear when you switch there.
- The **jump palette** searches projects, worktrees, agents and tabs across all workspaces.

## 4. Tabs and panes

A tab holds a tree of split panes. A pane is one of:

- **Terminal**: a shell on a daemon-owned PTY (xterm.js, WebGL renderer).
- **Agent**: an agent session (see [Agents](#6-agents-as-terminal-tabs)).
- **Diff**: the read-only worktree diff (see [Review](#7-review)).

Split right/down, move focus between panes, and drag a tab onto the edge of a pane to split it.
Closing a tab never stops an agent: the agent keeps running and its row stays in the sidebar and
control room; open it again from there. Stopping or removing an agent is a separate, explicit
action.

## 5. Composer

`New worktree or agent` opens one dialog that replaces separate "new worktree" and "new agent"
steps.

- **Run in**: *Worktree* (default) or *Folder*.
- **Worktree**: pick a project, optionally a name, branch and base ref (default: the project's
  default base), then the agent. Forge adds a worktree on a new branch so the agent never touches
  your checkout. The daemon picks the final names; the branch preview is a hint.
- **Folder**: run directly in an existing folder (the Demo agent offers a fresh scratch folder).
- **Agent**: any detected harness, the Demo agent, a custom command (the argv is previewed), or
  **Blank terminal** (a shell in the new worktree, no agent). Missing harnesses show an install
  hint; none is ever launched implicitly.
- **First prompt** (optional): handed to the agent when it starts.

The flow is: create the worktree, wait until it is ready, start the agent in it, open its tab.
If the worktree is created but the agent fails to start, the worktree is kept; the dialog offers
to start the agent again or remove the worktree. Nothing is deleted automatically.

## 6. Agents as terminal tabs

Every agent is a tab in its worktree's workspace.

- **Terminal (PTY) agents** show their live terminal; you type into it directly. Status is
  inferred from the terminal and marked as estimated.
- **Structured (ACP) agents** show a terminal-styled transcript with thoughts, tool calls, diffs
  and a prompt box.
- `Agent: Toggle Terminal / Activity` flips an agent between its terminal and its activity view
  where both exist.
- The **right panel** shows the plan, files changed and a slot reserved for the flight-recorder
  timeline. It collapses with its button.
- The **control room** is an overlay listing all agents as cards (status, activity, folder or
  worktree, prompt, interrupt, stop, remove).

## 7. Review

`Review Worktree Diff` opens a **diff tab** for the active worktree: changes against the merge
base with the worktree's base ref (editable in the toolbar). It is read-only, lazy and bounded:

- A file tree with status and `+/-` counts; file sections expand on demand and load their hunks
  when opened (the daemon applies size budgets and reports truncation).
- Untracked files are included.
- A `+` on a line sends a note to an agent in the same worktree, quoted as `path:line` plus your
  text. If the agent cannot take a prompt right now the error is shown; nothing is queued
  silently.
- There is no commit, push, stage or edit action. Use a terminal tab for git.

## 8. Inbox and status bar

The **Inbox** slide-over (status bar button or `Toggle Inbox`) lists what agents are waiting on:
permission requests with `Allow once`, `Always` and `Reject`, and attention items (for terminal
agents, an excerpt of the question on screen). `Go to agent` jumps to the agent's tab and focuses
its terminal, so you can answer by typing. The panel does not dim the terminals. Esc closes it
only while focus is inside it, so Esc in a terminal still reaches the program.

The status bar shows the connection (daemon version, reconnecting, incompatible), a summary of
the current worktree's agents ("N working, M waiting"), the keys mode toggle, the Inbox count,
and tab, session and agent totals.

## 9. Keymap

One table (`apps/desktop/src/renderer/src/keymap.ts`) drives shortcuts, hints and the command
palette. On macOS every app shortcut uses Cmd. On Linux it uses Ctrl+Shift (or a non-character
key) so plain Ctrl+letter stays with the shell.

| Action | macOS | Linux |
| --- | --- | --- |
| Command palette | Cmd+K | Ctrl+Shift+K |
| Jump to worktree or agent | Cmd+J | Ctrl+Shift+J |
| New worktree or agent | Cmd+N | Ctrl+Shift+N |
| New tab | Cmd+T | Ctrl+Shift+T |
| Close tab | Cmd+Alt+W | Ctrl+Alt+Shift+W |
| Next tab | Cmd+Shift+] | Ctrl+PageDown |
| Previous tab | Cmd+Shift+[ | Ctrl+PageUp |
| Split right | Cmd+D | Ctrl+Shift+D |
| Split down | Cmd+Shift+D | Ctrl+Shift+E |
| Close pane | Cmd+W | Ctrl+Shift+W |
| Focus next pane | Cmd+] | Ctrl+Shift+] |
| Focus previous pane | Cmd+[ | Ctrl+Shift+[ |
| Reattach or retry pane | Cmd+Shift+A | Ctrl+Shift+A |
| Review worktree diff | Cmd+Alt+D | Ctrl+Alt+Shift+D |
| Focus sidebar | Cmd+1 | Ctrl+Shift+1 |
| Control room | Cmd+2 | Ctrl+Shift+2 |
| Toggle inbox | Cmd+3 | Ctrl+Shift+3 |
| Toggle sidebar | Cmd+B | Ctrl+Shift+B |
| Toggle terminal keys first | Cmd+Alt+K | Ctrl+Alt+Shift+K |
| Interrupt focused agent | Cmd+. | Ctrl+Shift+. |
| Agent: toggle terminal / activity | Cmd+Shift+J | Ctrl+Shift+Y |
| Remove focused agent | Cmd+Shift+Backspace | Ctrl+Shift+Backspace |
| Inbox: allow once | Cmd+Shift+Y | Ctrl+Shift+O |
| Inbox: always allow | Cmd+Alt+Shift+Y | Ctrl+Alt+Shift+O |
| Inbox: reject | Cmd+Shift+X | Ctrl+Shift+X |
| Inbox: go to agent | Cmd+Shift+G | Ctrl+Shift+G |
| Reload window | Cmd+Shift+R | Ctrl+Shift+R |
| Toggle developer tools (dev builds) | Cmd+Alt+I | Ctrl+Shift+I |

### Protected keys

A binding may never take a key combination a terminal program needs. A test checks the whole
table against these rules.

- **Linux:** Ctrl+letter, digit, `[ ] \ ^ _ @` or Space without Shift; Alt+anything unless
  Ctrl+Shift is also held; Ctrl+Alt+letter without Shift; Ctrl+Shift+C and Ctrl+Shift+V (copy and
  paste).
- **macOS:** every Ctrl and Alt combination (only Cmd combinations are used).
- **Both:** Esc, Tab, Shift+Tab, plain F1 to F12, arrow keys, Home, End, PageUp, PageDown, and
  Ctrl or Alt with an arrow.
- **One documented exception:** on Linux Ctrl+PageUp and Ctrl+PageDown switch tabs.

### Terminal keys first

`Toggle Terminal Keys First` (also the "keys:" button in the status bar) is a persisted
preference. While a terminal is focused with it on, only the command palette and this toggle are
intercepted; every other key goes to the terminal. Shortcuts work as usual when focus is outside
a terminal (sidebar, dialogs, diff).

## 10. Where the old views went

| Before | Now |
| --- | --- |
| Activity bar (terminals, agents, inbox) | Sidebar (projects, worktrees, Shells); no activity bar |
| Terminals view | Shells workspace and each worktree's tabs |
| Agents view | Control room overlay; agents are also tabs and sidebar rows |
| Inbox view | Inbox slide-over |
| New agent dialog | Composer (worktree or folder, harness, first prompt) |
| Per-agent diff of tool calls | Still shown in the agent transcript; worktree diff is its own tab |

## 11. Persistence

- **Layout** (workspaces, tabs, splits, active tab, active workspace) is saved by the app to the
  daemon's `ui.state` under a versioned key (version 2). A version 1 layout migrates into Shells
  without losing tabs. Terminals reattach to their sessions and replay recent output; panes
  whose session is gone show a notice with a retry action.
- **Preferences** (terminal keys first) live in the same store.
- **Projects and worktree records** (base ref, whether Forge created it) live in the daemon, not
  in the app, so they survive app restarts and are shared by every client.
- Unread marks are not persisted.
