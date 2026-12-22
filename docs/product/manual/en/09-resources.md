# Resource Management

One unified repository for Skills, MCP servers and plugins — assign resources within each tool’s supported scope, and a health check catches whatever goes wrong.

## Opening the resources page

On the main screen, switch from the session board to the **Resources** tab. The page offers two views — by type (Skill / MCP / plugin) and by tool; on first launch it imports skills already installed in each tool's directory (including the read-only shared source `~/.agents/skills/`), and later installs are picked up via the "Rescan" action.

![Resources page (Skill overview)](../img/resources.png)

## The Skill library

The global repository (SSOT) lives at `~/.tuvis/skills/`; what each tool reads is a **three-layer symlink mapping**:

```
~/.tuvis/skills/brainstorming/                  ← Layer 1: global repository
  ↓ ~/.tuvis/active/<tool>/skills/brainstorming ← Layer 2: tool-level activation
      ↓ <tool>/<sub-agent>/skills/brainstorming  ← Layer 3: sub-agent-level activation
```

- **Install / enable & disable**: install new skills on the resources page and enable or disable them per tool independently;
- **Assign to sub-agents**: tick a separate skill subset for the sub-roles of multi-agent tools (e.g. OpenCode) — sub-agent assignment is bounded by the tool-level enablement, and disabling a tool automatically cascades, breaking all of its sub-agent links;
- On Windows the links are implemented as junctions, on Unix as symlinks; dsh is read-only (it can be enabled or disabled, but nothing is ever written into its configuration).

## MCP management

After you add a server in the MCP section, Tuvis writes each tool's configuration file in its **native format**: JSON (Claude Code / Kimi Code / WorkBuddy / OpenClaw), TOML (Codex), JSONC (OpenCode), or a nested JSON subtree (ZCode's `mcp.servers` — reads and writes touch only that subtree, preserving unknown keys and key order). dsh does not support MCP configuration writes yet.

## Plugin management

The plugin section manages a mix of "files + configuration", and support varies by tool (some tools are file-only or not supported yet) — the UI states each tool's capability boundary honestly.

## Program location (four CLIs)

In **Settings → Tools**, each row for Claude Code / Codex CLI / Kimi Code / OpenCode carries a **Program location** section. It answers one question: **which program does Tuvis actually execute when launching, restoring or injecting into a session?**

- **Automatic resolution**: a path you chose manually wins; without one, Tuvis searches OpenCode's canonical install location / the `OPENCODE_BINARY` environment variable → the system PATH → known install locations (`~/.local/bin`, `~/.cargo/bin`, `~/.bun/bin`, and on macOS Homebrew plus `/usr/local/bin`). On Windows the PATH merges the process environment with the user-level and machine-level registry values, so a GUI that inherited only half the PATH after a tool upgrade no longer looks like "not installed".
- **What it shows**: the resolution source, the actual absolute entry, whether it is a command wrapper (`.cmd` / `.bat`), and the version. The version is probed **only when you press refresh**; "unknown" means the probe failed or timed out — **not** that the entry is broken or the version mismatched.
- **Manual selection**: accepts local absolute paths only, and the path must be an executable entry. OpenCode rejects `.cmd` / `.bat` as its launch entry: when the npm layout contains a real `opencode.exe` Tuvis resolves to it, otherwise it refuses rather than executing the wrapper.
- **Clear (back to automatic)**: removes the manual setting and returns to automatic resolution.
- **No silent fallback**: if a manually chosen path is deleted, renamed or loses its executable bit, resolution and launch both fail outright instead of quietly switching to another binary on PATH — that would swap out the target you pointed at.

Phones only receive the ids of ready tools, never local paths or versions; program location is visible and editable in desktop settings only.

## Supported tool configs

For reference, where each tool keeps its skill directory and MCP configuration, and whether its status Hook channel is supported:

| Tool        | Skill Directory              | MCP Config                         | MCP Format                          | Hook Support                                             |
| ----------- | ---------------------------- | ---------------------------------- | ----------------------------------- | -------------------------------------------------------- |
| Claude Code | `~/.claude/skills/`          | `~/.claude.json`                   | JSON                                | ✅ (PascalCase)                                          |
| Codex CLI   | `~/.codex/skills/`           | `~/.codex/config.toml`             | TOML                                | ✅ (PascalCase)                                          |
| OpenCode    | `~/.config/opencode/skills/` | `~/.config/opencode/opencode.json` | JSONC                               | ❌                                                       |
| OpenClaw    | `~/.openclaw/skills/`        | `~/.openclaw/openclaw.json`        | JSON                                | ❌                                                       |
| Kimi Code   | `~/.kimi-code/skills/`       | `~/.kimi-code/mcp.json`            | JSON                                | ✅ (PermissionRequest / PermissionResult)                |
| WorkBuddy   | `~/.workbuddy/skills/`       | `~/.workbuddy/mcp.json`            | JSON                                | ❌ (status derived from heartbeat + JSONL)               |
| ZCode       | `~/.zcode/skills/`           | `~/.zcode/cli/config.json`         | JSON (nested `mcp.servers` subtree) | ❌ (status derived from SQLite message-stream tail)      |
| dsh         | ◐ read-only access + start/stop | N/A (probed unsupported)        | N/A                                 | ❌ (status derived from lock cross-check + event stream) |

> Note: `~/.agents/skills/` is the cross-tool shared directory of the Agent Skills open standard (read directly by codex / zcode and other compliant tools). Tuvis's skill activation directory for codex is the private `~/.codex/skills/`; `.agents` serves only as a read-only shared import source (source label `agents-shared`) — Tuvis scans it into the repository, with no tool attribution, no linking, and never writes to it (sole exception: one-time migration of Tuvis-created legacy links).

## Kimi Code data directory redirection

Kimi Code supports redirecting its data root with the `KIMI_CODE_HOME` environment variable (default `~/.kimi-code`; early versions used `~/.kimi`, which the app still falls back to automatically). Note that Tuvis reads the environment variable of **its own GUI process**:

- On macOS, an app launched from the Dock / Spotlight does **not** inherit `export KIMI_CODE_HOME=...` written in shell config files (`.zshrc` and the like);
- To make it take effect on the GUI side, run `launchctl setenv KIMI_CODE_HOME <path>` and restart Tuvis, or set the variable globally for your user.

## Tool toggle management

A dedicated settings section decides which tools Tuvis monitors and manages:

- **Row-style toggle list**: icon + name + installed badge; changes are staged locally and batch-saved, with a confirmation dialog listing the restore/rollback items and an unsaved-changes leave guard;
- **Unchecking = full restore**: symlinks become real files, MCP entries are removed from the tool's config, and unread cards are cleared; the SSOT repository and the DB assignments are kept, and re-checking rebuilds everything per the original assignments (partial failures auto-rollback — re-saving retries idempotently);
- **Unchecked tools are fully hidden**: session scanning skips them, notifications are muted, resource/preset UIs hide them, and guarded commands return structured, localized errors.

## Import from a manifest

Resources can be imported in bulk through an extension manifest: after validation passes they all land in the SSOT repository, then get assigned to tools as needed.

## Health check & drift handling

Manual changes on disk — by you or by other tools (extra / missing links and the like) — make the ledger and the disk **drift** apart. The "Health Check" card at the top of the Resources tab lists the differences by group, each fixable in one click:

| Group | Meaning |
| --- | --- |
| L1 missing link | The ledger says enabled, but the disk has neither link nor real directory |
| L2 placeholder | The ledger says enabled, but the disk holds a real directory of the same name |
| L3 extra link | The disk has a Tuvis link, but the ledger has no enablement record |
| L4 foreign link | The disk link points at some other target (a user-made external link) |

Items that can be repaired automatically get one-click handling; ones that cannot be handled safely (such as L4, or an L2 whose real directory content disagrees with the ledger) are honestly flagged as "needs manual handling" — your directories are never deleted silently. The **Settings → Tools & Health Check** section holds a read-only summary and a "Run health check now" entry.

> 💡 When a skill "suddenly stops working", run a health check before hunting anything else — most cases are drift caused by links being rebuilt or overwritten by hand.

## Antigravity resource management (P1)

Antigravity is registered as a separate tool family on the Resources page, with App and CLI installation state, scopes and write boundaries shown independently (Plan A unified entrypoints):

- **Matrix & compact card entrypoints**: in the "By Kind" view's Repository modal, the Skill matrix includes an **Antigravity** column at the end—clicking its icon opens a scope dialog for "Shared by App and CLI", "CLI only", "Sync", or "Revoke", and the MCP tab provides a "Manage Global MCP" button at the top. The "By Tool" view shows a compact Antigravity card with App/CLI install status, Global MCP modal, Projects & External sources modal, and a managed-copy summary. The main "By Kind" page only displays banners when manual recovery or cleanup residue warnings are active;
- **Independent install detection**: App and CLI are probed separately; an existing data directory is never proof that either side is installed;
- **Skill scopes**: only "Shared by App and CLI" (`~/.gemini/config/skills/`) and "CLI only" (`~/.gemini/antigravity-cli/skills/`) are offered. There is no App-only global directory. Shared assignment and cross-scope migration show a confirmation with the current scope, target scope and affected hosts; cancel performs zero writes;
- **Read-only sources and project objects**: project `.agents/skills`, `~/.agents/skills`, compatible Gemini directories, plugins, rules, agents and hooks are listed with origins. Project sources are read only after the user chooses a directory and registers it as a project object; the backend resolves registered projectId values only, never arbitrary paths from the frontend, and never scans every project;
- **Same entity, conflicts and deployment state**: multiple entries for one real entity merge; same-name different entities show "source conflict". Managed entries separately show external modification, pending sync, both-sides conflict, deployment missing and host reload required. External modifications only show a safe hint and a "Recheck" action, with no sync/force-overwrite control and assignment/migration entry points closed; missing targets are not rebuilt by ordinary rescans, are recovered through explicit sync, and hide assignment/migration entry points; ownership conflicts preserve the scene;
- **Managed copy and recovery**: selected skills are copied as complete packages into the chosen scope with source/target digests and a revision. Assign, migration, revoke, repository updates, explicit sync and preset switches share the managed engine. Deploy/migrate/revoke persist a recovery log before destructive steps, and ledger/assignment/phase commit in one transaction. Startup and rescan actually inspect and recover unfinished transactions; failures preserve logs and scene for retry. Repository-update sync returns a structured report and never masquerades as a healthy managed state after failure;
- **Tool toggles**: disabling Antigravity first saves an independent snapshot of current assignments and scopes; re-enabling restores original scopes without relying on a preset base snapshot and never hard-codes shared;
- **Skill write policy (macOS / Windows)**: both macOS and Windows use event-triggered managed full-package copy for Skill assign, sync, migrate, revoke, and Skill-bearing presets; other unsupported platforms keep read-only discovery and global MCP file management;
- **Global MCP**: manages `mcpServers.<name>` in `~/.gemini/config/mcp_config.json`. The UI distinguishes configured, enabled/disabled and unknown connection state, never claiming connected. Create, field-level edit (command/args/cwd/serverUrl/url/env/headers), enable/disable and remove are available; edits merge only explicitly changed fields while preserving unknown fields, auth, tool restrictions and untouched env. Redacted placeholders cannot be written back. Writes keep a backup of the original file, detect concurrent external edits with zero overwrite, and on read-back failure restore only if the file still contains this write; otherwise external content is preserved. When concurrent conflicts require manual recovery, the lock persists across full app restarts until you verify preserved files and click "Verified & Re-read Config" (bound to the visible revision and record set) from either Resources or Presets, which marks any open draft in the other panel stale. The backend returns a minimal redacted DTO and never sends oauth/unknown fields or real env values;
- **Presets**: Antigravity presets support mixed Skill + global MCP items. Apply prechecks resources, scopes, target conflicts and MCP first, records persistent progress per step, and on any failure rolls back changed skills and MCP in reverse order. Restore defaults uses complete base deployment records to restore missing skills with original scopes, restores the original MCP file only when not externally modified, and never destroys the base snapshot while restore is incomplete; if cleanup residue remains after commit, the UI shows the full copyable path separately without reporting the operation as failed. Presets containing plugins or unsupported kinds are rejected at preflight with zero writes;
- **Extended resources**: plugins, Rules, custom Agents and Hooks are read-only discovery. Project or compatibility sources never overwrite a same-name global service; a configured entry does not imply a live connection or hot reload.
