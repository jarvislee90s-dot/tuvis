<div align="center">

# Tuvis

**Your desktop mission control for AI coding agents**

Monitor, jump to, and manage Claude Code / Codex CLI / OpenCode / OpenClaw / Kimi Code / WorkBuddy / ZCode / dsh sessions — from your desk or your phone.

[![Release](https://img.shields.io/github/v/release/jarvislee90s-dot/tuvis)](../../releases/latest)
[![Downloads](https://img.shields.io/github/downloads/jarvislee90s-dot/tuvis/total)](../../releases)
[![Platform](https://img.shields.io/badge/platform-Windows%20%7C%20macOS-blue)](../../releases/latest)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Discord](https://img.shields.io/badge/Discord-join%20us-5865F2?logo=discord&logoColor=white)](https://discord.gg/2PBUDYuD5)
[![QQ Group](https://img.shields.io/badge/QQ%20Group-1131682176-12B7F5)](https://qm.qq.com/q/mgDUzWheCs)

English · [中文](README.zh-CN.md)

[Features](#features) · [Capability Matrix](#capability-matrix) · [Quick Start](#quick-start) · [Roadmap](#roadmap) · [Community](#community)

<img src="docs/images/product-forms-en.png" width="820" alt="Tuvis product forms — one desktop board and one phone, the two forms of the command deck, lights always in sync" />

<b>Now adapted for iPhone Duo.</b>

<img src="docs/images/duo-unfold-en.gif" width="820" alt="iPhone Duo concept — the command deck unfolds from a 5.4″ cover screen into a 7.6″ two-pane view" />

<i>Concept demo · Not an official Apple page · iPhone Duo is a trademark of Apple Inc.</i>

</div>

## Why Tuvis

- **One board for every agent** — real-time 🔴🟡🟢 traffic-light status for nine AI coding tools (CLI and desktop apps alike), aggregate tray icon, tool filter chips
- **Leave the desk, stay in the loop** — the same board in your phone's browser over four channels (LAN / quick tunnel / own domain / domain-free Tailscale Funnel), PIN-protected; status changes push to your phone in ~2 seconds
- **Act from your phone** (experimental) — browse the board, conversations and details in one workspace, then send or queue messages, answer questions and review requests where supported.
- **Resources managed once** — Skills / MCP servers / Plugins live in one repository and are mapped into every tool automatically (symlinks + config-format conversion); preset groups switch a whole stack in one click
- **A usage ledger that tells the truth** — token & API-equivalent cost accounting for seven tools in one ledger, with explicitly documented, honestly disclosed semantics
- Built with [Tauri v2](https://v2.tauri.app/) + [React 19](https://react.dev/) — local-first: your data stays in `~/.tuvis/` on your machine

## Features

Step-by-step documentation lives in the **[user manual](docs/product/manual/en/01-overview.md)** (13 chapters). The README is the porch; the manual is the house.

| Feature                              |                                                                                                                                                                                                                            | Manual                                                     |
| ------------------------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------- |
| 🎛️ **Session monitoring dashboard**  | Adaptive traffic-light board: status, project, branch, last message, CPU — click a card to jump straight to the session's terminal or app window                                                                           | [Ch. 4](docs/product/manual/en/04-dashboard.md)            |
| 📶 **Remote access & mobile board**  | The same board on your phone, over four simultaneous channels with per-channel setup wizards and one permanent address option                                                                                              | [Ch. 8](docs/product/manual/en/08-mobile-remote.md)        |
| 📱 **Remote control** (experimental) | Choose from six layouts for the board, conversation and details. A shared composer and consistent question and approval cards put supported actions within reach, including stopping a turn, adjusting settings and starting a session. | [Ch. 8](docs/product/manual/en/08-mobile-remote.md)        |
| 🕵️ **Sub-agent observatory**         | Live sub-agent chips, a dedicated sub-agent board and execution details in the session view (Claude Code)                                                                                                                  | [Ch. 5](docs/product/manual/en/05-subagent-observatory.md) |
| 🐰 **Desktop pets**                  | tuvis-3D & Foxbell watch your sessions with status cards and voice alerts; open pet format for custom imports                                                                                                              | [Ch. 7](docs/product/manual/en/07-pet.md)                  |
| 🧮 **Token usage ledger**            | One ledger for seven tools: overview, trends, distribution, API-equivalent cost estimates, CSV export                                                                                                                      | [Ch. 11](docs/product/manual/en/11-usage.md)               |
| ⚡ **Output speed (TPS)**            | Locally sampled streaming TPS + inclusive response throughput, four-range chart with hover readouts; zero speed-test requests                                                                                              | [Ch. 11](docs/product/manual/en/11-usage.md)               |
| 🖥️ **Four-tab desktop workspace**    | Main window tabs: Messages / Resources / Usage / Output Speed — each tab keeps its own state                                                                                                                               | [Ch. 11](docs/product/manual/en/11-usage.md)               |
| 🔔 **Notifications & sound**         | Change-based desktop notifications with deduplication + Web Audio chimes, clickable to jump to the terminal                                                                                                                | [Ch. 6](docs/product/manual/en/06-notifications.md)        |
| 🚀 **Launch at login**               | Shows the real OS-side state (no local cache); silent tray start when auto-launched                                                                                                                                        | [Ch. 6](docs/product/manual/en/06-notifications.md)        |
| ⚡ **Quick terminal jump**           | Click a card, land in the right terminal tab — even with the same project open twice                                                                                                                                       | [Ch. 4](docs/product/manual/en/04-dashboard.md)            |
| 🧩 **Extension resource management** | Skills / MCP servers / Plugins in one SSOT repository, auto-imported and format-converted per tool                                                                                                                         | [Ch. 9](docs/product/manual/en/09-resources.md)            |
| 🎚️ **Preset groups**                 | Bundle skills + MCP + plugins into named presets, apply or revert in one click from the tray                                                                                                                               | [Ch. 10](docs/product/manual/en/10-presets.md)             |
| 👥 **Sub-agent resource allocation** | Allocate resource subsets to sub-agents; tool-level disable cascades down automatically                                                                                                                                    | [Ch. 9](docs/product/manual/en/09-resources.md)            |
| ✅ **Tool toggle management**        | Decide which tools Tuvis monitors and manages; unchecking fully restores and hides the tool                                                                                                                                | [Ch. 9](docs/product/manual/en/09-resources.md)            |
| 🩺 **Signal health**                 | Hook trust-gate self-check per tool, with honest per-tool reasons instead of a bare "unregistered"                                                                                                                         | [Ch. 12](docs/product/manual/en/12-troubleshooting.md)     |

## See it in action

<table>
  <tr>
    <td align="center"><img src="docs/product/manual/img/mobile-board.png" alt="Mobile session board" height="380" /><br><sub><b>Mobile board</b> — the same traffic-light board in your phone's browser</sub></td>
    <td align="center"><img src="docs/images/mobile-detail-v0.5.0.png" alt="Session detail page" height="380" /><br><sub><b>Session detail</b> — messages, files and sub-agents in one view</sub></td>
    <td align="center"><img src="docs/images/mobile-approve-v0.5.0.png" alt="Remote approval card" height="380" /><br><sub><b>Remote approvals</b> — approve tool calls &amp; plans from your phone</sub></td>
  </tr>
  <tr>
    <td align="center"><img src="docs/product/manual/img/usage-dashboard.png" alt="Token usage dashboard" height="230" /><br><sub><b>Usage ledger</b> — tokens &amp; costs for seven tools, honestly accounted</sub></td>
    <td align="center"><img src="docs/images/foxbell-pet.png" alt="Desktop pet" height="230" /><br><sub><b>Desktop pets</b> — status cards &amp; voice alerts in the corner of your screen</sub></td>
    <td align="center"><img src="docs/images/remote-settings-v0.6.0.png" alt="Remote access settings" height="230" /><br><sub><b>Remote access</b> — four channels, each with its own setup wizard</sub></td>
  </tr>
</table>

## Capability Matrix

<!-- capabilities:start (generated; run pnpm sync:capabilities) -->

14 capability rows × 9 tools (✅ supported / ◐ partial / 🧪 experimental / ❌ not supported).

Single maintained source: [`docs/capabilities.json`](docs/capabilities.json), shared with the website.

| Capability | Claude Code | Codex CLI / APP | OpenCode | Kimi Code | WorkBuddy | ZCode | dsh | OpenClaw | Antigravity APP / CLI |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| Session monitoring (status lights) | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | 🧪 status lights and preview |
| Desktop notifications | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | 🧪 |
| Skill management | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ◐ read-only | ✅ | ◐ CLI or shared |
| MCP management | ✅ JSON | ✅ TOML | ✅ JSONC | ✅ JSON | ✅ JSON | ✅ JSON subtree | ❌ | ✅ JSON | ◐ global JSON |
| Plugin management | ✅ | ✅ | ✅ | ◐ file-based | ❌ | ❌ | ❌ | ✅ | ❌ |
| Status hooks | ✅ | ✅ | ❌ | ✅ | ❌ | ❌ | ❌ | ❌ | ◐ observation only |
| Mobile · message viewing | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ❌ | 🧪 App, CLI and both histories |
| Mobile · file preview | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ❌ | 🧪 App and CLI previews |
| Mobile · sending & remote control | ✅ terminal injection (experimental) | ✅ CLI terminal injection / App Desktop IPC · native queue | ✅ native · per-operation on Windows | ✅ terminal injection (experimental) | ❌ | ✅ official bridge | ✅ native channel | ❌ | ❌ |
| Mobile · session creation | 🧪 experimental | 🧪 experimental | ✅ native on macOS / managed launch on Windows | 🧪 experimental | ❌ | ❌ | ❌ | ❌ | 🧪 CLI only |
| Token usage collection | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ❌ | 🧪 by form |
| Mobile · sub-agent observatory | ✅ | ❌ | ❌ | ❌ | ❌ | ❌ | ◐ | ❌ | ❌ |
| Mobile · DSH console | ❌ | ❌ | ❌ | ❌ | ❌ | ❌ | ◐ | ❌ | ❌ |
| Output speed (TPS sampling) | ◐ approximate | ◐ response only | ◐ plugin | ✅ | ✅ | ✅ | ✅ | ❌ | 🧪 generation, throughput and TTFT |

The remote workspace brings messaging, queues, questions and approvals together. Available actions depend on the tool, platform and session. Claude Code supports terminal questions and approvals. Kimi Code shows read-only model and reasoning settings on macOS. ZCode offers session settings and stop controls through its official bridge. WorkBuddy sessions are read-only. OpenClaw supports board monitoring only. Existing Antigravity sessions are read-only. You can open the official App instance manually and configure CLI sharing on macOS. You can start a new CLI session with an initial message.

Codex CLI uses the terminal and offers answer cards only for verified question panels. Codex App prefers desktop IPC and falls back to the official native `codex queue` channel (plain text, workspace path attachments, and busy local queue auto-handoff, enabled in dev mode under evidence gates). macOS also provides title-verified narrow AX stop/continue and three-state auto-resume; Windows removes UIA stop/continue and stays zero-UIA.

OpenCode supports native queuing, stopping, questions and approvals. The model is read-only. On Windows, individual writes require a registered v2.4.3 managed service launched with plain `opencode`. Explicit `--server` sessions are read-only. Windows history restore and some actions await on-device verification.

DSH offers native questions and the official console. Verified official macOS builds allow one-time approval or denial only for Bash requests for `workspace-write` or `danger-full-access`. Handle plans and session-wide permissions in DSH. Windows native controls and macOS Web writes await verification. Windows Web lacks instance binding.

<!-- capabilities:end -->

## Quick Start

**Just want to use it?** Download the latest installer from [**Releases**](../../releases/latest) — Windows (NSIS installer) and macOS are available. First-run setup requires no command line.

<details>
<summary><strong>Build from source (developers)</strong></summary>

Prerequisites: [Node.js](https://nodejs.org/) ≥ 18 · [pnpm](https://pnpm.io/) ≥ 8 · [Rust](https://www.rust-lang.org/tools/install) ≥ 1.77 · [Tauri v2 CLI](https://v2.tauri.app/start/prerequisites/)

```bash
git clone https://github.com/jarvislee90s-dot/tuvis.git
cd tuvis
pnpm install
pnpm tauri:dev      # development mode (Rust + Vite HMR)
pnpm tauri:build    # release build (Windows NSIS installer)
pnpm check          # format:check + lint + build
```

- **macOS dev builds**: before the first "resume session" window focus, allow Tuvis to control Terminal / iTerm2 once under System Settings → Privacy & Security → Automation (TCC may not prompt automatically).
- **Helper binaries are feature-gated**: `pnpm tauri:dev` / `pnpm tauri:build` already include the required features; standalone builds need `--features hook-listener` (see [AGENTS.md](AGENTS.md)).

</details>

## Roadmap

- **Linux support**
- **Kitty & WezTerm terminal jump**
- **Remote control beyond experimental** — full tool coverage for injection & session creation

## Community

Two hangouts, same team behind both — feedback gathered there is triaged monthly into the public backlog.

| QQ group (中文)                                                                                                                                     | Discord (international)                                                                                                                   |
| --------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------- |
| <img src="docs/images/community-qq.png" width="180" alt="QQ group QR code" /><br>Group **1131682176** · [join link](https://qm.qq.com/q/mgDUzWheCs) | <img src="docs/images/community-discord.png" width="180" alt="Discord QR code" /><br>[discord.gg/2PBUDYuD5](https://discord.gg/2PBUDYuD5) |

Prefer staying on GitHub? **[Discussions](../../discussions)** is the public feedback pool (Ideas / Q&A / Announcements) and **[Issues](../../issues/new/choose)** is for bug reports. When reporting a problem, please include the app version, the in-app **error code** (every error carries one since v0.5.8, English & 中文), and steps or screenshots.

> The **only official distribution** of Tuvis is this repository's [GitHub Releases](../../releases) — downloads offered anywhere else are third-party redistributions. Brand usage guidelines: [TRADEMARK.md](TRADEMARK.md).

## Contributing

Pull requests are welcome! Please read [AGENTS.md](AGENTS.md) for the project architecture and development guidelines first, then fork → branch → PR.

## License & Legal

Released under the [MIT License](LICENSE). Forks and derivatives are welcome — keep the original copyright notice, and optionally note “based on Tuvis” with a link back so users can identify the upstream; brand-name and logo boundaries are described in [TRADEMARK.md](TRADEMARK.md).

Tuvis is an independent open-source project, not affiliated with or endorsed by Anthropic (Claude / Claude Code), OpenAI (Codex), OpenCode, OpenClaw, Moonshot AI (Kimi Code), WorkBuddy, ZCode, dsh, or any other product it monitors. All product names and trademarks belong to their respective owners and are used here solely to describe compatibility.
