# What is Tuvis?

Tuvis is a desktop board for seeing and steering all your AI agents: open source (MIT), local-first, telemetry-free, available for macOS and Windows.

![Tuvis](../img/hero.png)

## Core idea: monitor → alert → act remotely

1. **Monitor**: running sessions of your AI coding tools are discovered automatically and shown on a status-light board with state, project, branch, message preview and more — click a card to focus the matching terminal directly;
2. **Alert**: state changes fire desktop notifications and sounds while the tray icon aggregates and recolors in sync — important states no longer drown in a pile of terminals;
3. **Act remotely**: with remote access on, your phone's browser opens the very same board as the desktop, so away from the desk you can still follow session progress, receive push alerts, send messages, approve plans, and even create sessions. Each tool connects through its own native, bridge, or terminal channel; operations without evidence stay closed with a stated reason.

## Nine tools, one board

Tuvis supports nine AI coding tools today. Each tool differs in how open it is, and the matrix below reports capabilities honestly (✅ supported / ◐ partial / 🧪 experimental / ❌ not supported):

| Capability                    | Claude Code | Codex CLI / APP | OpenCode                                    | Kimi Code | WorkBuddy | ZCode         | dsh           | OpenClaw | Antigravity APP / CLI |
| ----------------------------- | ----------- | --------------- | ------------------------------------------- | --------- | --------- | ------------- | ------------- | -------- | --- |
| Session monitoring (status lights) | ✅     | ✅              | ✅                                          | ✅        | ✅        | ✅            | ✅            | ✅       | 🧪 |
| Desktop notifications         | ✅          | ✅              | ✅                                          | ✅        | ✅        | ✅            | ✅            | ✅       | 🧪 |
| Skill management              | ✅          | ✅              | ✅                                          | ✅        | ✅        | ✅            | ◐ read-only  | ✅       | ◐ CLI or shared |
| MCP management                | ✅ JSON     | ✅ TOML         | ✅ JSONC                                    | ✅ JSON   | ✅ JSON   | ✅ JSON subtree | ❌          | ✅ JSON  | ◐ global JSON |
| Mobile · message viewing      | ✅          | ✅              | ✅                                          | ✅        | ✅        | ✅            | ✅            | ❌       | 🧪 App and both histories |
| Mobile · file preview         | ✅          | ✅              | ✅                                          | ✅        | ✅        | ✅            | ✅            | ❌       | 🧪 App |
| Mobile · sending & remote control | ✅ terminal injection | ✅ CLI injection / APP Desktop IPC | ✅ native channel (per-operation on Windows) | ✅ terminal injection | ❌ | ✅ official bridge | ✅ native channel | ❌ | ❌ |
| Mobile · session creation     | 🧪          | 🧪              | ✅ native on macOS / managed launch on Windows | 🧪     | ❌        | ❌            | ❌            | ❌       | 🧪 CLI only |
| Token usage collection        | ✅          | ✅              | ✅                                          | ✅        | ✅        | ✅            | ✅            | ❌       | 🧪 by form |

> Availability depends on the platform, launch method and instance. Antigravity App shows recorded steps. An active CLI session shows a summary. Both clients support read-only history. You can start a new CLI session with an initial message. WorkBuddy sessions are read-only. OpenClaw offers board monitoring only. See [Mobile remote control](./08-mobile-remote.md).

Want to try the interactions first? Open the [interactive demo](/demo) — no install needed to get a feel for the board and the phone-side flows.

### Interface language

- The desktop app **follows your system language** by default: when the system language changes, the UI follows automatically — no setup needed.
- Once you pick a language in Settings, the **manual choice wins** — later system-language changes no longer override it.
- Upgrading from an older version: older builds also cached the auto-detected system language, indistinguishable from a manual choice. This version only remembers **manual** switches — if you had manually switched the UI language, it **falls back to the system language once** after upgrading; pick it again and it sticks.
