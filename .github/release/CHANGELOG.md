# Moon changelog

Moon's desktop manifest starts at version 0.1.0. See [NOTICE](../../NOTICE) for the source history.

## Unreleased

## 0.5.0 - 2026-12-25

- Improved the Orbit chat panel: one header row, the model beside the mode, and a single context ring whose popover also shows plan limits. Limits appear outside it only from 75%.
- Added a chat history to Orbit: chats grouped by day, search inside messages, and old chats you can read without starting an agent. It replaces the Agent Chats panel, the saved chat picker and the saved messages view, so the `agent_chat.dock` setting is gone.
- Added Claude Opus 5.6, Fable 5.2, Sonnet 5.6, Sonnet 5.5 and Haiku 5.5 to the model picker. Newer models that Claude Code reports show their version, such as "Opus 5.6".
- Improved agent updates: Moon checks the default agent when it opens, at most every 12 hours, and offers new models without a restart.
- Fixed Claude Code and other agents installed with Homebrew never updating from Moon.
- Added checks to Review: choose a command, and Moon runs it after each agent turn in a sandboxed copy of the project, shows what the turn broke, and can send the failures to the agent. Try these changes leaves out one change at a time to show which ones a test guards.
- Improved the order of Review: changes are grouped into Read closely, Skim and Folded with the reason for each, and changes that need each other to build can be rejected together.
- Added locked tests, which Moon checks with your version and asks before an agent edits, and your own review rules, which you can try on changes you already accepted or rejected.
- Fixed later messages to an agent that stays running not counting as turns, so their changes could not be rewound on their own.

## 0.4.0 - 2026-12-23

- Fixed Review missing the files an agent changed when Moon had read them before the edit, because the chat's title and the agent's name were taken for two different sessions.
- Added a code graph for people: open it on any symbol to see its definition, callers and candidate tests, the reasons you rejected changes to it, and the files that usually change with it. A Symbols button in the status bar shows the language server's state.
- Added agent turns to Review: filter files by turn with `[` and `]`, tell the agent why you rejected a hunk, and rewind code, conversation or both to before any turn while keeping your own edits.
- Added Harness, Sandbox and Checks groups to Settings › Agents, where you turn context pieces on per model and see what they add.
- Improved Moon's own agent loop: it reads and edits files by exact text, stops after 40 steps and offers Continue, and shows the tokens each turn used. Optional pieces that add context, such as the source around a build error, are off until you turn them on in `native_agent.harness.pieces`.
- Improved the change history: Moon now keeps a checkpoint of every file before each agent turn, records what each turn cost, notes the edits you save yourself, and removes reviewed history after seven days or above 500 MB.
- Fixed an approval gap where an agent could edit a file that runs code later, such as `build.rs` or a Git hook, and then have it run by an allowed command without asking. Allowed commands now run in a sandbox, and editing protected files asks first.
- Updated the README with rewind, the command sandbox and the code graph.
- Fixed the Settings window on macOS, where the close, minimize and zoom buttons covered the Search settings field.

## 0.3.0 - 2026-12-20

- Improved accessibility: with Reduce Motion on, every animation becomes a 120ms crossfade into its final state; VoiceOver reads the Files tree as a tree with rows such as "retry.rs, added, changed by Claude Code, not reviewed, 2 errors", names the agent editing a tab, and reads agent avatars as "Claude Code, working"; with Increase Contrast or the Eclipse theme, borders and pane and dock seams are 1.5px and focus glows are replaced by solid rings.
- Improved speed checks: opening the Files panel on 50,000 files, the first Search result and each tab animation frame now have budgets enforced in tests (`make perf`), and every design card has visual goldens in Nocturne, Daymoon and Eclipse.
- The Files panel marks files an agent changed and you have not reviewed yet with ◐.
- Rewrote the README around what sets Moon apart from VS Code, Cursor and Zed, with fresh screenshots.
- Improved workspace flows: ⌘⇧E opens the Files sidebar and closes it again from the tree, and side panels slide in and out; ↵ on a search result opens a preview and flashes the match while focus stays in the results; moving files to Trash, dragging them to another folder and Replace all each offer Undo for 8 seconds; dragging over a folder opens it after 600ms; workspaces with more than six folders start collapsed; a lost remote connection is retried five times with growing waits. Review now opens as a tab in the editor area, Orbit floats over the editor in narrow windows, and the debugger's empty state offers Create debug.json with a link to learn about debug configs.
- Improved the workspace panels: the Files panel has a root switcher, an always-visible name filter with All, Changed, Agent and Problems chips, root headers with branch and change pills, git letters instead of coloured names, a Changed view and one-root focus (⌃⌥R); Search streams results with a phase loader, previews replacements inline, asks before replacing in more than 50 files and can undo, and scopes to a folder from the Files panel; the Moon Bar groups results with one-run match highlights and a final Ask row; the title bar gets a project button and switcher (⌃⌥P) and the branch picker warns inline about uncommitted changes; the Git, Outline, tab bar and dock gain their empty, loading, conflict, push-failed and exit-code states.
- Improved the window frame: the title bar shows "project ⎇ branch", a Moon Bar with symbol hints and live agent status that opens Orbit; editor tabs get a sliding terminator underline (Harvest while an agent edits) and distinct marks for unsaved, pending review and agent editing; the activity bar has neutral counts and a sliding selection bar; the status bar reads "Ln 46, Col 61", "✓ No problems" or "⊗ 2 ▲ 5" with a progress line, a running-agent item and a Restart action for a crashed language server; an empty pane shows "Nothing lit yet" with ⌘P and ⌘I hints; the bottom dock has Terminal, Problems and Output tabs; and the crash-recovery toast only appears when files were restored.
- Improved Home: recent projects form a constellation joined by dotted lines with branch, last-opened time and pending review under each star, the RECENT list shows the same projects, AGENTS shows each agent's real status such as Sign in, and the actions add Clone repository, New file and an import from VS Code or Cursor. Empty panels and Home with no projects use the new moon illustrations.
- Improved first-run setup: a moonlit art column with orbiting satellites, a five-phase moon stepper with Back, Skip setup and Continue ↵, a Moonrise welcome, theme cards with live previews, Match macOS appearance and editor font size, a Keymap step that finds VS Code, Cursor, Zed, JetBrains and Sublime Text, agent cards with status pills and Sign in or How to install, and a full-window First light where ready agents dock on the orbit.
- Improved the startup splash: a soft moonrise with a radial glow and horizon, a phase line that names the real startup step, slow-start and startup-error states with Show log, safe mode and Quit, a crossfade into the workspace, and artwork for Daymoon and Eclipse. Added `--safe-mode` to start without extensions.
- Improved the title bar and empty pane with the theme-aware small Moon mark, and widened the default sidebar to 320px.
- Improved Moon controls, Home, empty panels, review actions, agent tab markers, and the app icon.
- Fixed the install script when a release only published per-platform SHA-256 checksums, and updated the Homebrew cask to 0.2.0.
- Improved updates: Moon now checks for, downloads and installs new releases automatically, and confirms when you already have the latest version.
- Improved the Orbit rail and header: one round avatar per agent whose state is a shape (an orbiting dot while it works, a dot for "Needs you", ▲ for sign-in, ⊗ for an error), a new-session button and a usage ring at the bottom of the rail, and a panel header with the agent, model, usage ring and menu. The panel opens 400px wide and overlays the editor in narrow windows.
- Improved Orbit chat: an empty state with three suggestions, Ask, Edit and Agent modes inside the composer, a send button that lights up only when there is something to send, YOU and agent labels, one-line tool calls, approval requests that expand with Allow once (⌘↵), Always allow and Deny, and a Changes card with Review (⌘R). On Linux and Windows, Ctrl-R opens the review and Ctrl-Enter and Ctrl-Shift-Backspace answer a pending request.
- Improved agent errors and toasts: a failed session shows a card with what happened, the real cause, whether your unreviewed changes are kept, up to three log lines and one next step such as Restart session or Open settings; agent toasts carry the provider's logo, and "needs you" toasts stay until you choose Allow or Deny.
- Improved review: each hunk has a header with its file, line counts, Reject and Accept; the Review panel lists files in a 280px column with ◐ or ✓ per file, shows the agent's reason, and moves to the next hunk after each decision (J and K to move, E to edit a hunk). After the last decision Moon says "Changes accepted. They're yours now." and closes the review after two seconds.
- Improved Settings, dialogs, notifications and menus: Settings has eight flat pages (Appearance, Editor, Keymap, Agents, Terminal, Git, Extensions, Accounts) with search that also matches JSON keys, settings grouped in cards, no profiles, and an Open settings.json link on every page; destructive confirmations such as discarding Git changes or deleting permanently darken the window first, focus Cancel and name the count ("Discard 4 files", ⌘⌫); the notification center opens with ⌘⇧' on every platform, shows "All quiet" when empty and marks notices as read; context menus put agent actions first and tooltips appear below their control after half a second; empty panels share one style whose illustration breathes once.

## 0.2.0 - 2026-12-18

- Added agent review with per-hunk diffs, reversible accept/reject actions, feedback, and commit safeguards.
- Added the Orbit rail, inline Ask hand-off, session modes, and agent labels at the last edited line.
- Added the Grok agent provider and routed every provider through a shared permission gate.
- Added the Home window, five-step first run, unified Moon Bar, Night mode, and startup splash.
- Added the notification hub with channel routing, sounds, and actionable prompts.
- Improved accessibility for agent activity and review, including Reduce Motion and Increase Contrast defaults.
- Added Vietnamese locale support and lunar-phase progress indicators themed with Moon colors.
- Verified updates with Moon's own minisign signatures and shipped `install.sh` plus a Homebrew cask recipe.
- Improved the project README for contributors, leading with native performance and the plugin kernel.


## 0.1.0

- Added project onboarding, recent workspaces and agent availability checks.

- Added the Moon desktop identity, themes, and command-line launcher.
- Added the Standard, Minimal, and Creator desktop profiles.
- Set automatic app updates to off by default.
