# Session Dashboard

The dashboard is Tuvis's main screen: sessions from nine AI coding tools on one board, traffic-light states telling you at a glance who is waiting for you.

![Session dashboard](../img/dashboard.png)

## Board layout

- **Top-bar status summary**: "N sessions" on the left is the total card count; when items need your attention, a red "N pending" counter appears on the right.
- **Four top-level tabs**: Messages (this page) / Resources / Usage / Output Speed — switched within the same main window, and each page keeps its own state; session summaries, filter chips and clear-finished belong to the Messages page, while resource entries live in Resources.
- **Right of the tab bar**: a "clear finished cards" button lights up when finished cards exist — one click sweeps all green cards away; next to it sits the notification bell (Chapter 6).

1. Open the main window — it lands on the Messages tab by default;
2. Check the "pending" counter first; if it is not 0, handle the red cards first;
3. Cards are read-and-cleared: hit "clear finished cards" to wipe the board.

## Session card: four things at a glance

1. **Tool badge**: the source tool as icon + name at the top of the card;
2. **Project & branch**: the project directory name (truncated when long, hover for the full name) and the git branch;
3. **Status light**: red = awaiting approval / your input, yellow = running, green = finished; unread sessions get a halo around the light — click the X at the top-right to mark as read, or let an away-card tuck itself away (it re-appears when state changes);
4. **Last message preview**: a two-line summary of the final message; fine print at the bottom shows **CPU usage, runtime**, and the number of running sub-agents.

> 💡 Cards sort by "waiting → running → idle" priority, so the sessions that need you most sit on top; the "Open on computer" button at a card's bottom-right resumes that session in the terminal with one click.

### Antigravity sessions and status lights

**Antigravity APP** and **Antigravity CLI** have separate cards even in the same project. Each card shows the title and a preview of the latest recorded user message or assistant reply. Hidden reasoning, tool arguments and results are excluded. A blocked subagent is identified on its parent card.

Yellow means running. Green means the turn finished normally. Red indicates an approval, question, plan review, cancellation, interruption or failure. The card shows the reason. Incomplete evidence may leave the status unknown. Some App versions report only running or idle while waiting for input. Check the original window in that case. Silence or an old plan file alone does not trigger a warning. Cards stay until the host exits, 24 hours pass without confirmed activity, or you dismiss them on the desktop.

## Filter by tool

![Filter by tool](../img/dashboard-filter.png)

A row of chips above the cards: "All" on the far left, then eight tools (Claude Code / Codex / OpenCode / Kimi Code / WorkBuddy / ZCode / dsh / Antigravity) — single-select, click to filter, auto-wrapping when they overflow. Your choice is remembered locally — the app reopens on the tool you last picked.

> 💡 OpenClaw does not support message alerts, so it is not in the filter chips (its sessions still appear under "All").

> 💡 Chip icons and labels share one source with the card badges — recognize a face once and find it everywhere.

> 💡 Usage and Output Speed have their own tabs. Output Speed includes a separate Codex visible-text tokenizer estimate, with reference units kept apart from native metrics. See "Output speed" in Chapter 11 for operation and limitations.

## Click a card: jump to the terminal

1. Click a session card and Tuvis brings the matching terminal window to the foreground;
2. When one project has multiple windows and several candidates match, a picker lets you choose the target;
3. Forms that do not support jumping say so in place — Tuvis never fakes a successful jump.

Terminal support:

| Terminal     | Support                            |
| ------------ | ---------------------------------- |
| iTerm2       | ✅ AppleScript                     |
| Terminal.app | ✅ AppleScript                     |
| tmux         | ✅ pane selection + terminal focus |
| Wayland      | ❌ Graceful fallback message       |

Terminal tools (Claude Code / Codex CLI / OpenCode / Kimi Code) resolve through process-tree and window-content disambiguation; **same-project dual-open jumps land directly**: for Kimi / OpenCode, the window title is matched against the session title (kimi `state.json` title / OpenCode DB title) after normalization — a unique hit locks onto the window, so dual terminals no longer raise a picker. On Windows, resolution also stamps a one-shot identity marker onto the target terminal title (` — Tuvis:xxxxxxxxxxxx`, cleared automatically after focus) for positive locking; markers never stack, and when the card↔terminal pairing is uncertain (same-project multi-open) the app **raises a picker rather than risking the wrong window**, and focus refusals surface an explicit error instead of failing silently.

Desktop APP tools (Codex APP, WorkBuddy) support deep-link jumps: `codex://threads/<id>`, `workbuddy://chat/<id>` (session-level). The handler is verified before dispatch and foregrounding is verified after; on failure it falls back to APP-level focus (macOS AppleScript / Windows nearest-ancestor) without marking the session read. ZCode is a single-window multi-tab app — its jump simply focuses the unique window (cards carry the host pid, zero ambiguity). dsh's jump focuses (or opens) the dsh web tab in your browser.

## Adaptive refresh

Scans run roughly every two seconds during session activity, every ten seconds while watched or remotely connected but idle, and every thirty seconds in eligible away states. Running tools without reliable event coverage retain the ten-second fallback. The main window, pet, tray and phone share snapshots; returning focus requests a refresh. No cadence setting is required. Dismissal, reading and archiving update the display immediately and roll back on failure.
