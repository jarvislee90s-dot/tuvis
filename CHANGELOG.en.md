# Changelog

English · [中文](CHANGELOG.md)

<!-- 本文件是 CHANGELOG.md 的英文版（2026-10-17 拆分，用户裁决）。契约：
     ① 两份文件各自单语——本文件纯英文，CHANGELOG.md 纯中文，互不混排；
     ② 版本标题 `## [x.y.z] - YYYY-MM-DD`、分区顺序与条目顺序同中文版逐条对齐；
        分区名用英文（`Engineering` 对应中文版「工程」）；
     ③ 未译条目不留占位——直接不写（网站英文页按「仅列已译版本」展示）；
     ④ 新增版本时两份文件同批更新（发版文档纪律见 docs/operations/RELEASE.md）；
     ⑤ 网站（tuvis-website）构建时按双源同步：本文件 → 英文站，CHANGELOG.md → 中文站。 -->

_Only versions translated so far are listed here; the full history lives in the
[Chinese changelog](CHANGELOG.md)._

## [0.7.3] - 2026-12-31

### Added

- **One card per OpenCode window.** Select the original terminal on desktop or mobile even when several windows share a session. The board, notifications and desktop pet use the same window state. Disconnected windows are marked, and closed windows leave the active list without switching to another window.
- **Controls reflect individual capabilities.** On macOS and Windows, Tuvis checks the current window, launch method and API support separately for sending, attachments, mode changes, stopping, questions, approvals and queue actions. Creation, first messages and history restoration have separate checks. Settings shows observer, bridge and queue consumer status.
- **Pending messages and action review.** Expand queue entries on mobile, see why they are waiting and withdraw or edit them when available. Recover text from this device’s pending list even after disconnection. Check the original restore request before opening another window.

### Changed

- **Local queuing while busy.** Send directly when OpenCode is idle with no backlog. Messages submitted while busy stay in Tuvis and are dispatched in order after the preceding turn is confirmed complete. Pause dispatch or stop the current turn and choose a pending message to send when idle. Delivered or uncertain messages are never automatically resent.
- **Shared sessions.** In verified shared sessions launched normally on macOS, mobile warns that sending, switching modes, stopping and handling forms affect the windows for that session. If sharing cannot be verified, check the original window. Drafts, unsent attachments, local queues and file access stay scoped to the original window. A stale page cannot submit to a newly selected session.
- **Mobile controls.** Fixed the preview for blank first messages on macOS. Question actions share one row and attachment guidance moved to remote settings. Tuvis drafts and items already received by OpenCode are listed separately. Legacy items without window identity require review and are never dispatched automatically.

### Fixed

- **OpenCode recovery and duplicate prevention.** Fixed stuck controls after reload, stale retractions after switching windows and dispatch after device authorization expired. Added ways to check results, end a wait and retry local cleanup. Improved turn completion detection for 2.6.6, stop receipts and retries when the agent list is temporarily busy.
- **OpenCode connection reliability.** Fixed occasional false disconnections during creation and history restoration while the original connection was still available. The operation still uses only the verified original connection, without reconnecting or replaying requests.
- **Mobile bookmark navigation.** Fixed a race that could skip an intermediate history page. Navigation loads successive pages and locates the target, allows retry after a read failure, and prevents stale results from scrolling to a previous bookmark or session.
- **Codex Desktop.** Fixed reconciliation between session logs and queue state on macOS. Force Continue rechecks the latest desktop state. History files up to 1 GiB are streamed to reduce memory use. Mobile diagnostics show the correct platform title.
- **Usage and billing compatibility.** Unknown sources are skipped when loading model settings and provider aliases. Billing rules written by newer versions are preserved so other sources can still load.

### Upgrade notes

- **OpenCode scope.** Controls cover individually verified ordinary `opencode` windows; the separately distributed `opencode-native` Rust preview has not been independently validated. Reading, sending and refreshing after Windows history restoration still await full on-device verification. Archived details remain read-only; open the verified live window instead.

### Engineering

- Unified OpenCode connection, window lifecycle and per-operation contract checks. Writes revalidate the original target and revisions. Added migrations for window, answer and device authorization records, regression coverage for multiple windows, turn dispatch and recovery, and updates to cross-platform builds, lint checks and test fixtures.

## [0.7.2] - 2026-12-20

### Fixed

- **Enabled Codex Desktop native queue sending in Release builds (macOS & Windows).** Fixed v0.7.1 official Release builds omitting `codex-ordinary-native` and the `--tuvis-nq-reader-v1` isolated reader, which caused macOS and Windows clients to fall back to the legacy Desktop IPC path and show `capability_unverified`. Added the release-capable `codex-ordinary-native` Cargo feature (`codex-ordinary-native-dev` remains as a compatible alias) and enabled it in `release.yml` and CI.
- **Built-in verified contract fingerprint (Option A).** Official builds now embed the live-verified `codex queue` contract fingerprint (`60570621…`) without pinning Codex app versions or binary hashes, so users can send immediately without running an offline registration script. Every action still performs full runtime read-only verification of the officially signed host, bundled Mach-O/EXE, live `argv`, `queue_1.sqlite` schema, and `formal` contract; upstream contract drift still fails closed, and local `evidence-v1.json` revocations or corruption always override the built-in entry.

### Upgrade notes

- **macOS Accessibility re-authorization:** The official `Tuvis.app` binary uses a separate signature from dev builds. To use narrow AX stop/continue in the official app, re-enable Accessibility permission for `Tuvis.app` under System Settings → Privacy & Security → Accessibility.

### Engineering

- Hardened macOS `evidence-v1.json` reading with `file.take(EVIDENCE_MAX_BYTES + 1)` against TOCTOU growth, and added unit tests covering built-in contract hash parity and local-vs-builtin resolution precedence.

## [0.7.1] - 2026-12-19

### Added

- **Native Codex Desktop queue sending on macOS and Windows (dev feature).** When Desktop IPC is unavailable, both platforms now share the official bundled `codex queue` route (macOS strictly selects the signed Mach-O `CodexCLI.app/Contents/MacOS/codex` and rejects shell wrappers; Windows accepts only the official packaged EXE), supporting plain text, workspace path-reference attachments, and a Tuvis local busy queue (edit, withdraw, pause/resume FIFO, idle auto-dispatch) with zero automatic fallback to legacy AX/UIA text injection.
- **macOS narrow AX stop/continue and three-state auto-resume.** Added strict window-title matching for the single-window Codex Desktop app (preventing cross-thread mix-ups) and aligned three distinct control states: **normal idle** (`Send`, auto-releasing `nq_turn_aborted` barriers and clearing `interrupt_pending`), **running** (`Stop` when empty, `Add to queue` when drafting), and **paused after interrupt** (`Continue` when empty, compact `Continue` + `Add to queue` when drafting). Added the read-only `GET /codex/stop-escape` polling endpoint carrying `barrierBlocked`, `queuePaused`, and `localQueuedCount` summaries.
- **Read-only pending cards.** The isolated reader and rollout reader now extract pending `plan`, `request_user_input`, and `require_escalated` approval notices, displayed read-only on mobile alongside the narrow stop escape entry.

### Fixed

- **Unblocked queues and composer after interrupts.** Isolated auto-release of `nq_turn_aborted` (confirmed delivered then interrupted) from genuinely unknown failures (corruption, host generation change, ambiguous user messages). Stop verification now recognizes Codex's closing reply (`task_complete` after interrupt) instead of reporting an uncertain stop, and interrupted turns no longer stay stuck in "Thinking" in the sidebar.
- **Stale state, blocked pre-upload, and high latency.** Manual reconciliation and queue-panel polling now refresh `send-info`; `ordinary_native` sessions keep the `+` button enabled for `local_path` pre-upload while temporarily unsendable. macOS AX traversal moved from $O(N^2)$ to $O(N)$ hash-bucket deduplication with a merged single-pass Stop/Continue walk plus short caches (10s PID, 1.2s escape probe, 2s host scan), and the local queue keeps a 1s cadence while pending items exist.
- **Merge regressions and UI polish.** Hid disallowed `none`-evidence chips in `CodexOperationToolbar`, hid unsupported prioritize buttons and Codex subagent chips, restored `desktop_ax` receipts, `queueOnlyBySession`, and staging drag-and-drop, and cleared `react-hooks` lint errors.

### Upgrade notes

- **Windows stays zero-UIA.** The unverified Windows UIA stop/continue path (`windows_uia.rs`) has been removed. Windows currently ships native `codex queue` sending and local queueing (still preferring Desktop IPC when available). macOS stop/continue requires Accessibility permission for Tuvis.
- **Dev feature and evidence gates.** Ordinary native queue sending remains gated behind `codex-ordinary-native-dev` / `windows-codex-ordinary-native-dev` debug features and the local `evidence-v1.json` file; Release guards remain intact.
- **Genuinely unknown actions still require verification.** Crashes, malformed rollouts, host generation changes, and ambiguous user messages keep conservative barriers until checked on the desktop.

### Engineering

- Extracted cross-platform `codex-native-queue-core` / `codex-ordinary-native-dev` Cargo features, `posix_process` / `posix_sqlite` isolated reader layers, and macOS `KernelPrimitives`; updated `dev-preflight.mjs` and `register-ordinary-queue-evidence.mjs`.
- Simplified window lookup in `macos_ax.rs` and continue handlers in `MessageComposer.tsx`, and removed 382 unrelated historical evidence files from the branch.

## [0.7.0] - 2026-12-14

### Added

- **One remote workspace.** Choose from six layouts for the board, conversation and details. Navigate one pane at a time on narrow screens or resize panes on wide screens. Return to your reading position and draft. Sort by time, project or status, choose full or compact cards independently, pin sessions and reorder projects.
- **A shared composer and session settings.** Native links, receipts and errors appear above the input. Attachments, session options and the main action sit below it. Open the summary to inspect the model, reasoning effort, mode and permissions available for the tool. During a supported turn, clear the draft to stop or type a message to queue it.
- **Consistent question and approval cards.** Browse up to six options per page without losing selections. Long commands and plans are paginated. Where supported, complete a questionnaire locally and submit it as a group. The client checks the original request and shows only approval decisions offered by the host.
- **Reading and navigation.** Collapse tool calls and results, or group activity when turn ownership is known. Copy a whole message or one code block and jump back from a file preview. Create sessions or preview history from the board, then resume, unhide or delete archived records where supported.
- **Separate remote appearance.** Preview themes, light and dark modes, brand accents, text size and interface scale on the web. Desktop preferences remain independent. Improved contrast for dialog titles and labels in dark mode.

### Fixed

- **Queues and attachments.** Pending items offer Send now, Edit and Withdraw where available. Interruptions require confirmation. Automatic handoff requires a verified natural end to the previous turn. Fixed cross-tab draft conflicts, late receipts clearing newer drafts and image uploads getting stuck at 100%.
- **Claude Code and Kimi Code.** Improved macOS terminal targeting, image and text delivery and Return handling. Fixed an iTerm2 script compilation error. Claude recognizes plan, command and file approval choices and improves questionnaire submission and turn interruption. Kimi can display the model and reasoning effort read from the bound terminal footer.
- **Codex and OpenCode.** Distinguished plain-text questions in Codex CLI from native approvals and asynchronous questions in the desktop app. Fixed queue pause and withdrawal ownership. OpenCode now shares the mode entry and combined Send/Stop button and can hold messages locally while dispatch is paused.
- **ZCode and DSH.** Fixed rejected drafts after a page refresh and turn interruption in ZCode. Added collaboration mode detection for macOS build 4.2.0.11320. DSH separates ordinary questions from execution approvals and offers Allow once or Reject for eligible Bash escalation requests.

### Upgrade notes

- **Refresh remote pages after upgrading.** Edit the remote theme on the web. File previews have a 20 MiB limit. Tool-specific upload limits still apply.
- **Check uncertain outcomes before retrying.** A host, project or session change may require a fresh read. Stopping a turn may pause local dispatch. Review pending items before resuming. Change unverified Kimi modes and permissions in Terminal.app directly.
- **DSH approval scope.** Bash requests for `workspace-write` and `danger-full-access` require the verified macOS 0.2.2-rc.5 package, automatic adaptation and a live request matching the recorded command. Use the official console for plans, session-wide control and other unverified requests.

### Engineering

- Updated queue migrations and startup checks, strengthened pairing, target verification and duplicate prevention, and added packaging checks for the Claude Hook helper on macOS, interactive component samples and cross-client regression tests.

## [0.6.9] - 2026-12-10

### Added

- **Native OpenCode control on Windows.** OpenCode sessions on Windows now go through the official native HTTP/SSE path: real message bodies, tool progress, pending forms and the native queue are readable, and per-operation admission opens sending (with attachments), approvals, grouped answers, stopping a turn, Build/Plan switching and queue retraction. This applies only to the registered OpenCode v2.4.3 managed service; explicit `--server` forms stay read-only. Same-SID dual windows, generation changes and lost receipts are checked read-only against the original action and never resent automatically.
- **Shared program location for four CLIs.** Settings → Tools adds a "Program location" section that resolves the real entry for Claude Code / Codex CLI / Kimi Code / OpenCode (explicit choice → known install locations / environment variable → PATH), with manual absolute-path selection, reset-to-automatic, and on-demand version probing. Phone session creation, desktop session restore and detection all consume the same frozen absolute entry instead of searching by bare name again.
- **OpenCode session creation and history restore on Windows.** Phone creation can perform a managed launch of a plain `opencode`: it validates directory identity, claims only this generation's single new window, and confirms success through native `Opened` observation plus first-message readback, deduplicated per directory by request ID. History restore opens the original session only — no new session, no first message.
- **Four-dimension usage trends and cost trends.** The usage trend supports model / tool / channel / project / all views with stacked and separate modes, keeps the top five by window total and folds the rest into "Other"; expanding the tail changes neither buckets, totals nor axes. The API-equivalent cost card gains a cost trend bar chart sharing view, time range and currency with the detail table, with honest unpriced and coverage labels.

### Fixed

- Provider evidence in the usage channel / model dimensions and cost detail is clearer: merged raw providers are listed in full, and groups containing unlabelled sources are flagged.
- OpenCode configuration writes now refuse explicitly on concurrent edits, dangling links and backup-permission problems instead of silently overwriting external changes.
- Codex async question-card fault-injection tests now use per-thread state, removing intermittent failures caused by parallel tests interfering with each other.

### Upgrade notes

- **Windows OpenCode has prerequisites.** Enable "OpenCode remote control" in desktop settings and complete plugin installation; native writes then apply only to the registered v2.4.3 managed service started as a plain `opencode`. Manual `--server` forms are read-only, and `--standalone`, the OpenCode Desktop GUI and remote addresses are out of scope.
- **Some Windows operations still await on-device acceptance.** Always allow, upstream retraction, upstream queue promotion and the three local queue forms currently hold only isolated or synthetic contract evidence and open as the UI reports. The Windows history-restore read / send / refresh loop is not yet accepted on a real machine.
- **A manually chosen program path never falls back.** When the chosen path stops working the app reports an error rather than silently switching to another binary on PATH; clearing the choice returns to automatic detection.
- **Usage costs are estimates.** Amounts are API-equivalent estimates, not actual bills; missing prices show "—" rather than 0, and coverage shows unknown when it cannot be established.

### Engineering

- The Windows native path now carries its full evidence gates: kernel TCP ownership, private named-pipe peer verification, per-window route revisions, the v2 frozen action ledger and the arbitration tables; migrations gained a six-state recovery branch for `legacy_arbitration_ref` holds left by earlier builds.
- Archive primary keys include `agent_type` so different tools can no longer overwrite each other's same-SID rows; CI restores Windows GNU all-target Clippy, macOS regression coverage and the remote fixtures.

## [0.6.8] - 2026-11-24

### Added

- **DeepSeek Harness (DSH) remote control.** Select a Desktop or Web instance in the desktop remote settings. One switch guides plugin installation, host restart, and authorization. Turning it off revokes access before waiting for the host to exit and uninstalling the plugin. A failed close can be retried.
- **Native DSH sessions on mobile.** Send text and file or image attachments, check delivery receipts, stop the current turn, and submit answers to an ordinary question group. Navigate with Previous and Next, preview files and deliverables, and browse read-only subagent details on macOS.
- **Official DSH session settings and console.** View and change permission, model, and reasoning settings while the session is idle. Open the selected instance's official console in a new tab through the existing remote entry while keeping the original draft and scroll position.
- **Native OpenCode controls on macOS.** The official native route handles sending, stopping, interaction, and uploads with the bound workspace and native queue state. Native writes are unavailable on Windows.

### Fixed

- The Windows update dialog now scrolls its notes in short windows and keeps the title, close button, and update actions visible.
- Codex Desktop remote stops and queue state reconcile more reliably. Priority sends, resuming an empty paused queue, and switching message sources give clearer results.
- OpenCode attachments use the exact verified workspace. Process termination is rejected when process ownership cannot be established.

### Upgrade notes

- To start using DSH on mobile, select and enable a host in the desktop remote settings, then follow the installation and authorization status. Changing the model or reasoning effort also changes the host profile default. Handle execution and plan approvals in the official console.
- Isolated macOS Desktop verification covered sending and settings readback. Windows Web instance attribution is unavailable. Native Windows behavior, macOS Web writes, and real console round trips across the four remote channels await validation.
- Remote OpenCode writes on macOS use the native route. See the product manual for setup.

### Engineering

- Consolidated DSH sending and revocation fixtures, removed the retired console listener and business filters, and updated the bilingual manuals, capability matrix, and release notes.

## [0.6.7] - 2026-11-22

### Added

- **Skip and restore Codex async questions**. Skip and restore single-question cards in Tuvis. Eligible Windows sessions can attempt to close the desktop card, with separate results shown for Tuvis and Desktop.
- **Answer while Codex is running**. In supported sessions, submit an async answer while the current task continues.
- **Remote file previews**. Paired devices can preview regular files the operating system allows Tuvis to read.

### Fixed

- **Codex blocking question cards**. Navigation between questions is clearer, and you can collapse and reopen the whole card in the current tab.
- **Codex messages and queues**. Delivery confirmation, feedback when prioritizing a message, and queue progression are clearer. Formal answers dismiss the matching card more reliably, and question states are more stable in long sessions.
- **Remote message list**. Expand and load-history controls follow the visible message source, with more consistent links back to file references and the latest message.

### Upgrade notes

- **Windows Codex Desktop**. The latest package confirmed for remote control is `OpenAI.Codex 26.1106.6628.0`, with a [public installation record](https://github.com/openai/codex/issues/60812) by November 11, 2026. Later releases changed IPC, and some may fail to connect or accept remote actions. Tuvis is working on support for newer releases. If affected, temporarily return to that package or another version you have verified.

### Engineering

- Extended regression coverage for question-state migration, background recovery, message delivery and queues. Consolidated duplicate test fixtures and design specs.

## [0.6.6] - 2026-11-06

### Fixed

- **Codex Desktop async answers**: recognise both Windows installation layouts and newer question ID syntax. On 26.1103.3517.0, submitting a formal answer on either side dismisses the matching card on the other side.
- **Question visibility and archiving**: an empty question field on a regular assistant message no longer hides pending cards. Formal answers are matched by conversation and question ID. Archive and restore older groups on the remote page while keeping its drafts.

### Engineering

- **Answer state reliability**: migrate existing hints, use observation versions and an owner commit fence to reject late writes, and reject replay of invalidated answers. Add IPC, SQLite, contract-shape, and mobile regression coverage.

## [0.6.5] - 2026-11-04

### Added

- **ZCode Windows integration closeout (build probe)**: on Windows, Tuvis reads the installed
  ZCode desktop app's 4-segment PE file version (location discovered via the uninstall table →
  protocol handler → common default dirs → running process), so the capability key now matches
  `3.17.2.9661` and capabilities such as collaboration mode open as candidates (a single bounded
  confirmation on first real use) instead of a whole-board grey-out. Live Windows matrix
  (2026-11-04): send / Q&A (single, multi, free text) / interrupt / model & thinking level /
  collaboration mode all pass, and the local outbox was also exercised against Windows 3.17.2.
- **ZCode dual-path network fallback (Windows live forensics)**: the OAuth exchange and terminal
  token go through the system proxy first and retry once over a direct connection on transport
  failure (a system proxy that is on but tunnelling nothing no longer blocks authorisation); the
  relay WebSocket tries direct first (half the upgrade budget, so a hung direct attempt cannot
  starve the fallback) and then tunnels through the system proxy via HTTP CONNECT — TLS
  verification stays on the same stack as direct. SOCKS proxies are rejected explicitly (SOCKS
  credentials are never sent as Basic auth to a non-HTTP endpoint).
- **ZCode explicit "Apply" for model & thinking level**: provider/model/level dropdowns only
  stage a local pending choice; clicking "Apply" submits the full triple once — the point of
  effect is explicit, and on a weak network a failed submit keeps the staged values for an
  immediate retry (mirroring the collaboration-mode "Apply" interaction).
- **ZCode phone outbox and single-item priority**: while a turn is running, sending stores the
  message in the local Tuvis outbox first (expanded by default, position + 20-grapheme preview),
  with edit, retract, "stop the current turn and send only this item", and explicit resume.
  An enqueue is not an official acceptance; the official queue remains a separate read-only
  view. Edit snapshots survive a lost response / refresh, and a non-empty draft is never
  overwritten without choose replace / merge / cancel; an unknown stop result sends nothing and
  never re-stops or resends under a new ID.
- **ZCode provider-scoped model selection and R10 collaboration modes**: choose a provider,
  then a model and a level that belongs to that provider, and submit the full triple once. Adds
  Plan / Confirm before changes / Autonomous / Full access (Auto edit read-only compatibility),
  with an extra confirmation for Full access; the confirmed label follows only a fresh,
  normalized mode (`planEnabled=true` means Plan), and an ACK never upgrades the label
  optimistically.
- **ZCode stable signed debug build entry (R02 engineering item)**:
  `pnpm build:macos:signed-dev` reads an existing certificate name from
  `TUVIS_APPLE_SIGN_IDENTITY` and builds a same-identity debug `.app` through Tauri bundle
  configuration. It never installs certificates, reads private keys, changes ACLs, or launches
  the app. Real Keychain prompt counts still require four separate on-device scenarios.

- **ZCode authorization restores automatically (credential reuse)**: after a successful
  ZCode authorization the account JWT is written to this machine's system credential vault
  (macOS Keychain / Windows Credential Manager / Linux Secret Service); startup restores it
  read-only and then applies the existing three automatic-connect conditions (remote master
  switch on + automatic-connect intent on + a valid saved link). **The first upgrade from an
  older version requires one fresh authorization** (older versions kept authorization in
  memory only); after that, restarts restore it automatically with no repeated OAuth.
  "Disconnect" stops the current connection and auto-connect but **keeps the credential**;
  "Forget authorization" deletes the credential and **keeps the link**; changing / deleting
  the link never requires re-authorization. The JWT lives only in the system vault +
  controlled memory — never in settings / the database / a file, and never in logs, error
  messages, or phone responses; the relay short-lived token is still fetched fresh per
  connection, memory-only, and discarded after use. Real-vault / real-OAuth / real-restart
  on-device acceptance has not run yet; see the acceptance report.
- **ZCode unified control (official bridge)**: ZCode now drives sessions through the
  official bridge — the desktop completes **BigModel** authorization and connection in the
  ZCode card under **Settings → Remote Access → ③ Tool-specific configuration** (official
  credentials stay on this machine, **the JWT lives in memory only**, terminal tokens are
  fetched fresh each time, and the phone holds no credential or short-lived token), connects
  to the official host over a **single relay**, projects workspaces / sessions onto the board
  with exact session binding, and on the phone reuses the same composer, question cards,
  approval cards, interrupt and model / thought controls as the other tools. Every control
  action goes through an **action ledger with actionId idempotency** (single-send, an ACK
  timeout conservatively recorded as "result unknown", never auto-resent); sending, Q&A
  (single / multiple choice / free text), approval replies, interrupt, and model /
  thought-level switching are all wired in; the board, messages and file previews never
  depend on control succeeding — losing control never blocks reading.
- **ZCode unified control opens per host evidence (capability boundary, stated honestly)**:
  all eight control capabilities **stay closed by default** in production builds and open one
  by one only after host evidence; approvals cover only **replying to an existing card** —
  sending from Tuvis to trigger a permission card produced a **negative result** across
  repeated runs (no card appeared), so that send is not treated as approval protection; the
  host end state for multi-select / free text / interrupt is not live-verified (single-select
  and interrupt currently have an acceptance receipt only), the ZAI channel has source and
  simulated evidence only, and Windows has not been built or run; unverified capabilities say
  so in place and never open just because sending works.
- **ZCode capabilities open per build (silent build-level capability resolution)**: on top
  of the earlier "everything closed by default", build-level capability resolution ships —
  the evidenced known build (`3.16.2.8769`) opens capabilities straight from a static table
  (send / model / thought level / approval reply confirmed, single-select / interrupt as
  candidates, multi-select / free text closed per contract); an **unknown build** (e.g.
  after an official upgrade) no longer goes fully grey: capabilities whose interface shape
  and real target match open as **candidates** first, and your **first real use** of one
  runs a bounded confirmation (after the send, watch for 5 seconds for the host state to
  advance — never resends, never sends any test message); a confirmed use sticks, an
  explicit failure degrades that build + capability, and a timeout stays a candidate.
  Capability keys invalidate and recompute automatically when the build / protocol changes,
  and the confirmation ledger lives in the local database storing structured verdict
  markers only (message content / questions / answers / credentials / links are never
  recorded). The UI shows only "available / unavailable + an in-place reason" — there is no
  probe page, probe button, or compatibility badge. Real-machine unknown-build verification
  and send-fingerprint advancement forensics have not run yet; see the acceptance report.
- **"Disconnect and take back" from the phone on conflict**: opening the ZCode official
  page kicks Tuvis into "connection conflict" — the mobile ZCode control area then shows a
  "**Disconnect and take back**" button: one tap drops the conflicting connection and
  immediately reconnects with the saved authorization (credentials kept, no re-OAuth, no
  second confirmation dialog), restoring "paired" on success; it tries **once** — if the
  state is still conflict it only hints to close the official page first, and on failure
  shows the localized reason for the frozen error code in place. It never loops.
- **ZCode official remote link configuration with per-state phone hints**: the remote
  settings gained a "③ Tool-specific configuration" section whose first release is a
  single collapsed ZCode card — it stores the official remote-control link produced by
  the ZCode app's "mobile remote control" on this machine (strict format checks: only
  https on the official host with a versioned /remote/vN path and a non-empty sid;
  errors are shown in place, malformed values are never distributed, and the full link
  never enters logs); paired phones read the same value through a read-only endpoint.
  The card's "Saved · connection pending" state only means the link passed format
  checks — **saved ≠ connected**. On the phone, a ZCode session's board, messages and
  files keep working; the composer explains the link state in place (not configured /
  needs updating / connection pending), keeps the draft, and never fakes a send.
- **ZCode session read recovery**: main session IDs written by newer ZCode builds
  (`session_` + 32 hex chars) used to be rejected wholesale by the read gate; they are
  now accepted alongside the legacy shape (`sess_` + UUID) — original IDs are preserved
  verbatim, never rewritten or merged; all other read gates (interactive, 24h window,
  caps) are unchanged. ZCode attachment reference numbers are now aligned with the
  final rendered message sequence (numbered after multi-part expansion and tail
  trimming), so "jump to latest reference" no longer lands off-target; file-only
  messages keep their files and honestly carry no message sequence number.

### Changed

- **ZCode outbox panel only shows while visible messages exist**: a bare paused state (0 items)
  no longer occupies the panel permanently; the pause semantics after interrupt/priority are
  unchanged (messages queued afterwards still need a manual resume); the restart review card
  keeps its "show whenever review items exist" behaviour — unconfirmed barriers anchor on
  accepted items that are invisible, so gating the card by visible count would deadlock the
  barrier with no UI to clear it.
- **ZCode control errors now surface the frozen code**: the generic `ZCODE_CONTROL:*` fallback
  message appends the frozen code (e.g. "(offline)", "(needs_auth)") instead of one
  un-actionable "unavailable" line for everything.
- **Home header badges unified**: the clear-finished (green) and notification-bell (red) badges
  share identical geometry, font size/weight and hover, keeping only the colour distinction
  (green = clearable finished, red = unread notifications).
- **ZCode sends now go through official unified control (behavior change)**: the legacy
  ZCode session-send path is retired (M11) — old channel requests to send into a ZCode
  session now return **409 `official_control_required`**, pointing at official-bridge
  unified control; there is no headless-injection fallback and no silent downgrade to
  "delivered". The board, messages and file reading paths are unaffected.
- **Headless injection and compatibility send default to on (upgrade note)**:
  `remote.headless_enabled` and `remote.compat_send_enabled` now resolve to **on** when
  the settings hold no choice of yours (key absent — fresh installs or upgrades without
  a stored value); users who explicitly turned a switch **off keep it off**, and invalid
  values (e.g. empty) still resolve to off — never guessed into on. No table-wide
  migration and no fabricated toggle audit; the existing timeout (600000 ms), concurrency
  cap (2) and the compatibility-send guards (read-chain verification / build / device /
  pending queue) are unchanged.
- **Remote settings page rearranged into a fixed four-section order**: ① General
  (including headless injection) → ② Channels → ③ Tool-specific configuration
  (Codex APP / ZCode collapsible cards) → ④ Access & security (including the device list)
  → Injection audit.
- **Access PIN masked by default**: the 4-digit PIN box in settings starts masked, with
  an eye button toggling reveal / mask; leaving the block, switching settings blocks, or
  the window losing focus restores the mask automatically — display only; the PIN value,
  storage and pairing are unaffected.

- **Default README switched to English**: `README.md` is now the English version
  (content moved in from `README.en.md`); the Chinese source-of-truth moved to
  `README.zh-CN.md`, with language-switcher links at the top of both files. The
  `AGENTS.md` bilingual asset table, project tree, and the README pin in the
  `usage-partial-coverage-lock` test were updated accordingly.
- **README facade rewrite and dual community channels**: both READMEs were rebuilt as
  facade pages (hero trio, feature table linking into the manual, a 2×3 screenshot
  gallery, and a community section), with the former release-level details migrated
  into 8 chapters of the 13-chapter user manual (16 files across zh/en,
  `docs/user-manual/{zh,en}/`); two community channels went live — QQ group
  `1131682176` and Discord (`discord.gg/2PBUDYuD5`) — with stable links and QR images
  checked into `docs/images/` (expiring group-QR screenshots are never inlined);
  `AGENTS.md` gained a "documentation division of labor" discipline (facade / manual /
  ledger responsibilities are mutually exclusive).

### Fixed

- **ZCode send first-use confirmation always timed out on hosts that never advance the
  fingerprint**: the Windows 3.17.2 `state.updated` patch carries no `logEpoch:seq`, so the
  "last user message fingerprint changed" criterion was always false and 3/3 first-use
  confirmations landed `timeout_5s`; an equivalent causal evidence path was added — the
  receipt's `sendAdmission inputId` is matched exactly against `executionTerminal inputId`,
  confirming only when both are present and equal (a finished turn from another send never
  confirms this one).
- **ZCode interrupts never landed in the ledger**: the local-queue stop (including priority
  interrupts) bypassed the confirmation registration, so the interrupt capability could never
  gather live evidence; registration is now in place and the window re-arms after ACK (the
  dispatch internally includes bounded control re-sync waits that could have consumed most of
  the window registered at submit time).
- **ZCode upgrade budget starved by a slow token**: the relay upgrade budget used to start
  before the terminal token fetch, so one slow token left both paths with a zero budget and an
  immediate offline; the budget now starts after the token is in hand.
- **ZCode phone outbox recovery and provider/plan-card usability**: after a restart, an
  accepted send whose terminal state cannot be proven shows "Results to review" and pauses
  the outbox; while unreviewed, "Resume queue / Send this one" are explicitly rejected, and
  "Confirm and resume queue" only clears the barrier and continues items that have not been
  sent — the old message is never resent. Provider availability is no longer pre-judged by Tuvis:
  the catalog's `available`/`availabilityKnown` fields do not block selection; Tuvis sends
  the full triple and surfaces the host's real error. Plan approval (`ExitPlanMode`/`plan_approval`) now has a dedicated native approve
  action for the exact host `approve` option and a feedback box that keeps plan mode and
  sends text back to the agent; failures stay honest and never fabricate a frame. Both
  desktop paths were verified; mobile remote acceptance is pending reconnect.
- ZCode credential restore no longer reads the OS keychain unconditionally at startup:
  only a saved official link, enabled remote, and the auto-connect intent allow it;
  otherwise the hub stays in needs_auth/needs_config, avoiding repeated Keychain prompts
  from dev builds.
- **ZCode review fixes (providers / recovery / mode guards)**: the production read
  path now sends every provider group and refreshes the catalog on a live provider switch; editing with a known draft asks first, and
  cancelling no longer retracts the original item or deletes its recovery snapshot;
  Unknown / stop / dispatch / restart barriers get manual-review actions that never
  resend or re-stop and still require an explicit queue resume; Selection and Mode
  writes now require confirmed idle with no pending; a same model under another
  provider no longer borrows the current provider's levels; Mode opens only for a
  known build and is wired into first-use confirmation / failure degradation. A
  non-current provider with no `available` field is conservatively disabled.
- **Crash when toggling remote or hot-restarting a channel (Windows)**: turning the
  Remote Access master switch off or hot-restarting a channel could abort the whole
  process (0xc0000409 crashes, observed three times on 2026-10-23) — the stop path of
  the Codex APP desktop IPC spawned its shutdown from a synchronous command thread
  with no async runtime, and the panic crossed a no-unwind WebView2 callback boundary;
  the shutdown is now spawned via the app runtime, so toggling no longer crashes the
  app.
- **Updater install network fallback and honest errors**: the install layer had no
  network fallback (the discovery layer does) — when the system proxy broke
  mid-install, the download timed out reaching GitHub directly and only reported a
  manifest verification failure. Installation now runs two hops: the plugin's default
  pipeline first (10s connect timeout), then on transport-class failures a retry
  through a no-proxy client pinning DoH-resolved addresses for github.com and both
  release asset hosts. Errors are flattened through the full source chain, so the
  failure toast shows the actual cause.

### Engineering

- ZCode probe machinery closeout: `mode` joined the permit whitelist (its permits channel
  already exists); `queue_*` are deliberately excluded — `execute_queue_write` explicitly
  refuses T8.2 permit relaxation, so issuing permits would burn them for nothing; the permits
  threading precondition is documented in comments. Windows probe unit tests added: uninstall
  `DisplayName` "ZCode 3.17.2" suffixed form (prefix match, not equality), PE version read via
  unaligned access (fixes an alignment UB), four value-string shapes; four end-to-end WS tunnel
  cases (exact CONNECT line / 403 rejection / Proxy-Authorization header / garbage response);
  three auth dual-path cases (dead primary → direct succeeds with a single exchange consumed,
  both paths failing → offline).
- ZCode credential-reuse acceptance: `wire_e2e` uses a shared fake persistent store and
  **rebuilt** AuthService/Hub instances to verify "OAuth still once, terminal token / WS
  re-fetched after restart, zero upstream after disconnect or forget, capability gates not
  widened on restore"; the acceptance report, unified-design addendum, contract +
  `contract.json` persistence note, and the zh/en manual are updated in the same batch.
  Real system-vault / real OAuth / real restart acceptance still needs macOS / Windows /
  Linux on-device runs; platforms not run stay `awaiting_platform_validation` / `not_run`
  in the report and are never marked PASS.
- Gate cleanup for the A package: one closure in `tests/zcode_config_remote.rs` replaced
  with a function reference (new clippy `redundant_closure` warning; test-only, no
  behavior change).
- B-package evidence artifacts landed: the ZCode official-bridge decision document
  (`docs/superpowers/decisions/2026-10-24-zcode-official-bridge-contract.md`, including
  line-number auth-chain evidence from the pinned source SHA), a fake-relay Vitest suite
  (`tests/remote/zcodeBridgeRelay.test.ts`), and the `scripts/zcode-bridge-probe` skeleton;
  all forensic/test assets, no product behavior change.

## [0.6.4] - 2026-11-02

### Upgrade notes

- **Legacy pause exception**: pause rows without a target-turn binding remain paused and require explicit resume. Automatic relay applies only when the target turn can be checked for terminal evidence.

- **Adaptive session refresh**: active sessions use roughly 2-second scans, watched or remotely connected idle sessions roughly 10 seconds, and eligible away states roughly 30 seconds. Running tools without reliable event coverage retain the 10-second fallback. Existing settings need no migration.
- **Background usage collection no longer depends on an open page**: visibility triggers collection with short-window deduplication; background deadlines use the configured interval plus a two-minute buffer (12 minutes by default). Manual collection remains available.

- **The queue now relays automatically** — a queue frozen by an interrupt/cancel resumes in its original order as soon as the stopped turn is confirmed finished (matching Codex's own behaviour). It stays frozen only when that turn never reaches a confirmed end.
- **"Send first" (prioritise) no longer requires a paused queue** — even on an unpaused queue it stops the running turn, then sends that one message; when the desktop is idle it sends straight away.
- **Messages sent while paused are queued instead of rejected** — no more "queue is paused, send failed". They join the queue with a position and can be prioritised or sent on resume.
- **Legacy "delivery outcome unknown" records no longer freeze the whole queue** — such a record only protects itself from automatic resend.

- **WorkBuddy subagent history is backfilled automatically** on first collection. If a JSONL with an existing cursor is truncated/rewritten, that round reports an error and preserves the old ledger for a future file-scoped rebuild; it never clears the whole ledger.

### Added

- **Shared scan bus and adaptive refresh**: the main window, pet, tray and phone reuse one versioned session snapshot. Activity, visibility and remote connectivity set the cadence; file events can wake scans early, reducing duplicate process and session scans.

- **Queue prioritise and re-edit**: each queue row shows position, a body preview, the character count, and Prioritise / Edit again / Retract. Prioritise (two-step confirm) stops the target turn when running, confirms its end, then sends that single message while the rest stay paused. Edit again restores the original text only after the server confirms retraction, and asks before replacing an existing draft.
- **Combined sending when idle**: once the current turn ends naturally or the queue is explicitly resumed, consecutive queued messages from the same device and conversation are sent together in their original order separated by a blank line. Oversized content is split into batches; an unknown result asks you to verify the whole batch.
- **Consolidated queue area**: pause explanation, resume entry and blocked reason now live in the queue area, collapsed to a one-line summary; the summary distinguishes "waiting for the turn to finish" from a genuine "needs manual check".
- **Compact async question cards** with a single "other groups" entry.

### Fixed

- **Cards returning after dismissal, reading or archiving**: single, batch, pet, jump and mobile actions share settlement. Post-write scan epochs and version arbitration reject stale snapshots; failures and timeouts restore authoritative state while preserving other pending actions.
- **Missed multiwindow and usage refreshes**: main and pet visibility are tracked separately. Restoring visibility triggers collection; settings use receipt-backed refresh and reject older responses. Collection is coordinated across windows, and manual collection or interval changes reschedule background deadlines.
- **Event coverage and safe cleanup**: all active session event files are monitored. Runtime hook availability determines fallback cadence. Startup reconciliation, batching and follow-up scans preserve events; stale files are quarantined and rechecked before deletion so concurrent new events are retained.
- **CPU sampling and dsh hot scans**: expensive process fields are limited to candidate PIDs. Per-PID cumulative CPU and independent time windows separate status sampling from display updates; one exiting candidate does not discard other valid samples. dsh caches generation paths and deduplicates unchanged unknown-generation warnings.
- **WorkBuddy deletion and read lifecycle**: deleted state is respected by the board, unread pool and compensation. Read DB-only completed cards remain absent until new activity; failed first-green writes retry within the current completion turn without duplicate notifications or stale read-state suppression.

- **Async answering wrongly disabled on newer Desktop builds**: contract detection now verifies structure and reference relationships instead of minified variable names, so renames no longer disable it while real protocol changes are still refused.
- **Formal answers with trailing whitespace kept questions pending**; they now reconcile correctly.
- **A delivered message reported as "unknown"**: when the desktop echoes its own message id but the turn contains exactly one message whose body matches what was sent, it is treated as delivered (ambiguous or cross-turn matches remain unknown).
- **The queue not resuming after a stop**: once the interrupted turn reaches a terminal state, the queue relays automatically.
- **Stop/prioritise timing**: a stop that has been accepted but whose state frame has not arrived yet no longer fails immediately — a 3-second window followed by a 4-second grace period is applied first.
- **Stale pause/barrier records accumulating**: terminal release now clears every barrier on the thread that has terminal evidence, and a successful prioritise no longer locks out the next one.
- **Capability display flicker across reconnects**: the handshake ticket is now an updateable, consumable generation ticket, and inherited display is only trusted after verifying the package content SHA.
- **Stop idempotency**: a stop attempt is persisted before the first possible write, so cancellation or crash windows cannot emit a second interrupt.

- **WorkBuddy 5.9.3 subagent usage was under-collected**: enumerate and incrementally read `subagents/agent-*.jsonl` with a cursor per file; subagents are recorded as their own sessions (`is_subagent=1` + parent UUID), tokens count toward totals while session/turn counts stay parent-only; history is backfilled on first read and parent numbers remain unchanged.
- **WorkBuddy cards disappeared when the heartbeat froze**: presence is now file + live pid + matching sessionId even when the heartbeat is written only once; `working` stays Processing, while completed / DB-only cards use the 300-second fallback. The old 90-second freshness filter is removed.
- **WorkBuddy completion unread and notifications**: normal completion produces an unread row immediately; a stale leftover heartbeat waits 300 seconds. Notification freshness uses a dedicated turned-green time so a restart/compensation notice is not suppressed by old parent business activity.
- **WorkBuddy file-lookup permission failures**: usage collection uses strict lookup; permission/IO/directory-enumeration failures surface as `usage-source-io` instead of "no usage"; fallback scanning follows symlinked project directories.
- **WorkBuddy subagent identity collisions**: inline, degraded and cached identities are all validated, including deleted historical main sessions; degraded IDs use the `workbuddy-subagent:<file_key>` namespace so a parent or another main session is never marked as a subagent.
- **WorkBuddy rescan duplicate accounting**: when a file with an existing cursor is truncated/rewritten, the round refuses additive writes and preserves the old ledger/cursor; the error points to a future file-scoped rebuild instead of silently re-reading from zero.

### Engineering

- The scanner now owns single-flight admission, initial successful snapshot waiting, action refresh deadlines, panic recovery, poisoned process-snapshot rebuilding and worker-generation execution rights. In-flight slow scans are not forcibly restarted.
- Added runtime identity, reason counters, failure backoff, restart and wait metrics, atomic stats files, and stable-process-tree measurement tools. Historical or simulated results are not presented as measurements of this release.
- **One maintained capability matrix**: `docs/capabilities.json` generates both READMEs, and the website reads the matching application tag. Drift checks keep support states, cell details and the Codex CLI/APP note aligned.

- WorkBuddy pending-unread retry snapshots now survive restarts with platform atomic replacement and `.bak` fallback; failed loads retry and cannot overwrite the old snapshot before loading completes. Windows uses `ReplaceFileW`/`MoveFileExW`.
- Added WorkBuddy identity/lookup regressions: deleted main sessions stay reserved, symlinked directories are followed, permission recovery works, and cached conflicts are refused.
- Added the missing `signature_applied` column to `codex_send_batch_members` for libraries created before it existed (idempotent, legacy rows default to unsigned).
- Queue pause rows gained `pause_turn_id`, binding the stopped turn so terminal evidence can release them automatically.
- Merged two barrier predicates that had the same meaning but different criteria into one parameterised predicate.

## [0.6.3] - 2026-10-28

### Upgrade notes

- **Codex Desktop adaptive control is now the main path**: Codex Desktop actions are gated **per operation by contract evidence**, not by a whole-build allowlist. Unknown Desktop builds enable auto-adapt by default and attempt plain sends under target/state/protocol guards; destructive actions (interrupt, approvals) remain behind a read-only probe and evidence gates. Desktop sessions never fall back to headless; unsupported actions stay closed with a stated reason.
- **Queue pause is protection, not a fault**: after an interrupt/cancel the outgoing queue stays paused until you explicitly choose "Resume queue" or "Send this one first"; an ordinary refresh never deletes an old pause.

### Added

- **Codex Desktop adaptive control (0.6.3 flagship)**: plain messages, blocking Q&A (multi-question / multi-value / free text), command and file approvals (accept / decline / cancel the turn), targeted interrupt, and idle async answers are unlocked per operation. Uncertain contracts close the action with a reason — no guessing, no blind sends. The phone exposes adaptation details with evidence sources and an auto-adapt switch.
- **Grouped async questions: one card, one submit**: questions from the same source share a card; previous/next keeps drafts and the last question submits the whole group once. Answered groups close automatically and do not return after refresh. Options and free text are mutually exclusive; a restored draft never submits an answer that is not visible.
- **Red approvals / blue questions, effective-card dock, queue-pause notice**: approval and question cards are visually distinct; only currently answerable groups or groups with a local action stay docked, the rest collapse to one row; pause/resume entries and reasons are shown in place.

- **Output Speed dual-metric page (same-window four tabs)**: the main window gains an "Output Speed"
  tab — a combined "tool · model · channel" list on the left (search / filter by tool / sort by
  name, speed or session count, ascending or descending) and a large chart plus four metric tiles on the right
  (current-mode speed / avg first-token wait / total time / total tool time). Four switchable
  ranges (15 min / 1 h / 5 h / 24 h — 5 h by default) bucket by the local wall clock with
  completion attributed to `(from, to]` and clipped edge buckets; hover for a bucket reading,
  click to pin a snapshot (rolling-window refreshes never wash out a pin or a hover), empty
  buckets are never drawn as 0 or estimated, and broken measured lines get a gray dashed
  connector only (legend: "dashed connects only, no samples"). **Two independent metrics**:
  stream output speed (TPS, 1000 × Σ streamed output ÷ Σ generation ms) and response throughput
  incl. waiting (tokens/s, 1000 × Σ response output ÷ Σ response ms including waiting), each
  with independent validity and its own n, aggregated as Σ/Σ; the six native sources
  (DSH / ZCode / Kimi / WorkBuddy Mac / Claude / OpenCode) each cover a valid subset of both,
  with capabilities labeled honestly at the source level. **Codex joins with log-approx response
  throughput** — log input/generation boundaries aligned by native response IDs (prominently
  labeled "incl. waiting · log-approx"); its stream generation window and per-response
  first-token latency stay unavailable (the matching tile shows "—", never a turn-level
  stand-in). Total tool time counts only reliably attributed values (most sources currently
  show "—"; the usage page's original work-activity statistics are unaffected). Ranges query and
  aggregate raw facts from the last 24 hours with no early down-sampling; collection runs about
  every 5 s while visible and about every 600 s in the background, and queries never trigger
  source scans or benchmark requests. This entry **supersedes** the "Recent TPS short-window
  sampling (standalone block)" entry below: the standalone block is replaced by this page, and
  Codex changes from "no TPS in this version" to log-approx response throughput; the sampling
  principles (not full coverage, gaps never drawn as 0, one-click setup with a natural restart)
  carry over.

- **WorkBuddy string-number compatibility and old-cursor recovery**: when the total/ttft/completion
  fields of WorkBuddy Mac's qua.end records are integer strings, the old parser skipped the whole
  source — they are now accepted through unified number normalization (empty / boolean /
  non-integer / NaN / overflow are rejected and diagnosed per field, never defaulted to 0 and
  never routed through floats); after the upgrade, an EOF cursor written by an older version
  triggers one **bounded 24-hour recovery** (batched checkpoints, stable-key dedup, facts and
  cursor committed in one transaction, failed batches advance nothing, and only new bytes are
  read once recovery completes) — speed facts only; the old token/cost ledger and other sources
  are untouched.

- **Codex response observation**: Codex subscription-log records carrying a native `response_id`
  and integer `output_tokens` are now parsed into waiting-inclusive response observations under
  "same-response association" (deduplicated once per host across files / copied history;
  interleaved tool and generation items, failures/cancellations and unattributable fragments
  produce nothing, and whole-turn durations never fill holes); incremental reads advance a
  per-file byte cursor plus pending boundaries in one transaction, at most 200 observations per
  batch, with per-source read/parse budgets; auth is never read, model / API / gateway
  configuration is never changed, and no model process is started to produce readings.

- **Recent TPS short-window sampling (standalone block)**: the usage dashboard gains a standalone
  "Recent TPS" block — a sampled-throughput curve for the last 2 min / 10 min / 1 h / today, plus
  "Latest completed call" / "Latest turn" sample metrics (sample model time / tool-call time /
  avg first token / TPS) and per-source states. Each point takes only valid calls **completed**
  within the 120 seconds before it (at most 20 per curve), with point TPS =
  1000 × Σ output tokens ÷ Σ generation ms; sampling is not full coverage, gaps are never drawn
  as 0, nothing is interpolated, the x-axis is the actual sampling time, only the last 24 hours
  are kept, and no multi-day TPS is offered. Everything is on-device sampling — **no benchmark
  requests are ever sent** — and "Refresh" only reads existing facts; the TPS range is fully
  independent of the token/cost ranges. First-version sources: ZCode / dsh / Kimi (native
  read-only, following the usage master switch), Mac WorkBuddy, Claude (native-event-approx
  after a one-time statistics setup) and OpenCode (observer plugin); **Codex has no TPS in this
  version** (no reliable per-call generation window — honestly marked in the source states), and
  the WorkBuddy Windows route produces no TPS yet (insufficient evidence). **Upgrade notes**:
  Claude and OpenCode require a **one-click install** of the statistics config / observer plugin
  inside the "Recent TPS" block and a **natural restart** of the respective tool (Tuvis never
  restarts your Harness for you); installs never touch API/auth/provider configuration,
  sensitive telemetry headers show masked values only, and uninstalling handles only Tuvis's own
  entries while your later edits are kept and reported.

- **Optional share-image modules**: the export settings dialog gains an "Image modules" block —
  group distribution is a multi-select over the four dimensions (by tool / project / provider /
  model, one Top-6 section per selected dimension); "API equivalent cost" (estimated total + top
  rows) and "Work summary + pet speech bubble" (tools grid + portrait/bubble) toggle
  independently; the overview + trend chart are **always included and cannot be turned off**.
  Choices are saved as soon as checked, remembered in this device's browser localStorage only,
  and affect the exported image only — the "Copy text" summary is unchanged.

- **Orientation-aware default layout on the mobile page**: the remote session detail
  now picks its default view by viewport aspect ratio — wider than 1.2× the height
  (landscape) opens with messages on the left and the file pane on the right, while
  portrait and near-square viewports default to the chat-only view. Rotating or
  resizing re-evaluates once; the four layouts (messages only / file only /
  side-by-side / stacked) stay manually switchable from the split bar. The default
  layout when opening a file in portrait is unchanged, and while a file is open in
  full-screen reading mode, rotating or resizing keeps it full-screen.

### Changed

- **Usage record cards gain a header and request counts**: each tool card on the Records tab now has a three-column header (provider display name / tokens / requests), shows the **request count** to the right of tokens on every row, and adds a totals row (token and request totals) at the bottom.
- **Output speed page polish**: the detail series name became a dropdown that switches the selected series directly; hovering a list row shows the full series name **instantly** (no more native-title delay); the "Total tool time" tile explains on hover why it reads "—" (tool time cannot yet be attributed to a single model call, never zero-filled; all-tool totals live in Usage → Work activity).
- **Main window default size is now 900×750** (minimum still 800×600): the landscape ratio keeps the speed page's list and chart side by side without squeezing, and the usage board scrolls vertically for browsing.
- **Main-window four-tab navigation and unified desktop theme**: the main window is reorganized
  into four top-level tabs — Messages / Resources / Usage / Output Speed (Messages by default;
  Settings keeps its own standalone window and entry). Switching pages keeps each page's state
  and never stops session monitoring or notifications; **the standalone usage-window entries are
  folded into a tab** — the former title-bar usage button, the pet minibar's "Details »" and the
  tray "Details" entry now wake the main window and select the Usage tab (no usage-dashboard
  window is created anymore), and legacy entries such as `/usage` keep compatibility redirects;
  the desktop theme is unified (light = pure-white base with the original blue-violet accent,
  dark = cool-graphite base with indigo/violet accents — revised from flat fog-silver after
  device feedback; restrained glass on navigation and dropdown overlays only, dialogs are now
  solid cards, with solid fallbacks when the system asks for reduced transparency or the
  engine lacks backdrop-filter; mobile, pet transparent surfaces and share-image layouts stay
  independent). **Upgrade notes**:
  after upgrading, reach Usage and Output Speed from the main window's tabs; the cross-window
  detail entries change from "opens a new window" to "wakes the main window and selects the tab".

- **Codex APP compatibility is evidence-per-operation**: shipped / current-package contract match / local observed success replace whole-build registration. Unknown builds still send only under target/state/protocol guards, and destructive actions do not turn on with auto-adapt by default.

## [0.6.2] - 2026-10-26

### Upgrade Notes

- **One-time UI language reset**: older versions cached the auto-detected system
  language in the same local key as manual choices, so the two could not be told
  apart. From this version on, only manual choices are remembered. After
  upgrading, desktop users who had manually switched the UI language will fall
  back to the system language once — pick your language again and it sticks
  (no longer overridden by system-language changes). Users who never switched
  manually will notice no difference.
- **Compatibility path for unknown Codex desktop builds (experimental) is on by
  default**: unknown Desktop builds used to be a flat "not unlocked". The mobile
  app now defaults to "Compatibility sending (experimental)" for them and runs an
  automatic **read-only probe** first (15-second server-side hard cap, evidence
  via the bundled schema) before unlocking send/status — while the probe runs the
  UI only shows a "probing" skeleton and never concludes "not unlocked" up front.
  Disable "Compatibility sending" in Settings if you do not want it. Destructive
  capabilities such as interrupt and approvals are not part of the default and
  remain evidence-gated.

### Added

- **Compatibility path for unknown Codex desktop builds (experimental)**: mobile
  capabilities are reported honestly via a three-state badge — **verified** (that
  Desktop build has real-device evidence), **compatibility sending (experimental)**
  (unknown builds: send/status on by default; destructive capabilities such as
  interrupt and approvals remain evidence-gated), and **locked** (the server
  explicitly states it is unavailable). The compatibility path ships with the
  read-only probe and "probing" skeleton; Settings offers a "Compatibility sending
  (experimental)" switch with the risk note (messages may be delivered to the
  wrong session — use at your own risk).
- **UI language auto-follow**: the desktop app follows the system language by
  default and tracks system-language changes live; a manual choice always wins
  and is no longer overridden. The phone's UI language is delivered from the
  desktop and can be overridden on the phone (manual choice wins).
- **Stop the Codex desktop turn from the phone**: while a desktop turn keeps running, the mobile outgoing-queue panel gains a "Stop the desktop turn & continue" action — it interrupts the turn currently running in desktop Codex, and **work that turn has not finished is lost** (the confirmation says so before anything is sent); once the turn stops, the queue continues on its own. Verified on macOS `26.1013.40934`; other Desktop builds are unverified and stay disabled.

### Changed

- **Default README switched to English**: `README.md` is now the English version
  (content moved in from `README.en.md`); the Chinese source-of-truth moved to
  `README.zh-CN.md`, with language-switcher links at the top of both files. The
  `AGENTS.md` bilingual asset table, project tree, and the README pin in the
  `usage-partial-coverage-lock` test were updated accordingly.
- **README facade rewrite and dual community channels**: both READMEs were rebuilt as
  facade pages (hero trio, feature table linking into the manual, a 2×3 screenshot
  gallery, and a community section), with the former release-level details migrated
  into 8 chapters of the 13-chapter user manual (16 files across zh/en,
  `docs/user-manual/{zh,en}/`); two community channels went live — QQ group
  `1131682176` and Discord (`discord.gg/2PBUDYuD5`) — with stable links and QR images
  checked into `docs/images/` (expiring group-QR screenshots are never inlined);
  `AGENTS.md` gained a "documentation division of labor" discipline (facade / manual /
  ledger responsibilities are mutually exclusive).

### Fixed

- **Crash when toggling remote or hot-restarting a channel (Windows)**: turning the
  Remote Access master switch off or hot-restarting a channel could abort the whole
  process (0xc0000409 crashes, observed three times on 2026-10-23) — the stop path of
  the Codex APP desktop IPC spawned its shutdown from a synchronous command thread
  with no async runtime, and the panic crossed a no-unwind WebView2 callback boundary;
  the shutdown is now spawned via the app runtime, so toggling no longer crashes the
  app.
- **Updater install network fallback and honest errors**: the install layer had no
  network fallback (the discovery layer does) — when the system proxy broke
  mid-install, the download timed out reaching GitHub directly and only reported a
  manifest verification failure. Installation now runs two hops: the plugin's default
  pipeline first (10s connect timeout), then on transport-class failures a retry
  through a no-proxy client pinning DoH-resolved addresses for github.com and both
  release asset hosts. Errors are flattened through the full source chain, so the
  failure toast shows the actual cause.

## [0.6.1] - 2026-10-22

### Changed

- **Unified fixed-address setup completion**: Tailscale and Cloudflare Own domain use timelines that collapse only after real public board verification, retaining address, copy/open, QR and setup-details actions. Later failures keep the summary; historical completion never implies current availability.
- **Cloudflare Own-domain wizard**: for domains already on Cloudflare, guide tunnel creation, Token entry, confirmed connection, browser-side hostname binding and access verification. A live process alone is not a connected tunnel, and changed configurations require fresh verification.
- **First-install remote setup**: installations without a historical database enable Remote Access and launch at login by default, with device signatures off. Channels remain manual; upgrades retain their settings, and switches stay off after users disable them.
- **Tailscale installer experience**: packages are saved in the system Downloads folder. The wizard aligns actions on a vertical timeline, marks completion in green, shows file paths only after verification, reveals manual download only after automatic download fails, and reuses verified legacy packages; temporary downloads become clickable packages only after checksum verification.

### Fixed

- **Tailscale enable wrap-up**: enabling Funnel from the wizard now persists the channel switch and writes an audit entry, so the wizard completes after public verification and the channel restores after a relaunch (previously the flag was never written and the completion gate could not be met).
- **Approval link retention**: the browser approval link returned by first-time enable is no longer cleared by ordinary same-config status refreshes; config changes, channel off or master off still invalidate stale links and in-flight receipts.
- **Separate DNS waiting from repair**: confirmed missing public records show continuous elapsed time and an estimate of around ten minutes, with automatic read-only checks and no repeated retry action. Ordinary verification no longer resets Funnel; an explicitly confirmed re-enable performs repair. Enabled macOS extensions require no further action, and a stopped backend no longer implies missing approval.
- **macOS Tailscale installation**: the install action opens the system installer and rechecks status when Tuvis regains focus. Cancellation stays incomplete; installer failures retain exit codes and stdout/stderr instead of showing a blank error.
- **Re-verification process hint**: while the automatic re-check runs after a channel is re-enabled, the summary shows a spinner with the expected timing (usually within a minute); it clears itself once verification passes, letting users tell normal waiting from a fault.

## [0.6.0] - 2026-10-21

### Added

- **Codex APP mobile control and message/file links (experimental)**: view message
  content and runtime status, send and queue messages, handle command approvals, and
  answer Plan-blocking questions from a phone. Capabilities are unlocked per exact
  Desktop build: Windows `26.1013.4894.0` supports send/status/command approval/Plan
  Q&A; macOS `26.1013.40934` supports send/status. `permissions` remains disabled.
  When Desktop is absent, the compatible exec path is used only if H3 is enabled;
  otherwise the request is refused honestly. Recognized file paths in message text
  open the preview; uploaded/referenced images, generated images under
  `~/.codex/generated_images/<threadId>/`, and files changed or viewed appear in the
  file panel with accurate source labels. A file entry jumps to its latest message
  reference within the current tail and at most four earlier pages (up to 50 messages
  per page). Previews read the current file on disk; historical file versions are not
  retained.
- **Codex session image extraction**: the file pool now reads `event_msg.local_images`
  so user-uploaded or referenced local images can appear in the panel (#69).
- **Token dashboard V2 and cost estimates**: refreshed usage summaries, trend and
  distribution views, provider aliases, model pricing from curated public sources,
  USD/CNY estimates, hourly cost calculation, and a separate cost CSV export.

### Changed

- **Sub-agent completion-report toggle extended to codex / kimi / opencode** (#152).
- **Codex APP message signature is off by default**: when the setting is off, Codex APP
  paths no longer carry the `[mobile name]` source marker by default; enable it in
  desktop Settings → Message signature. actionId idempotency is unchanged.
- **Usage formatting follows the locale**: English UI uses K/M/B and min/s/ms instead
  of Chinese number formats.

### Fixed

- **ZCode no longer reports completion while background work is unsettled**: synthetic
  notification messages no longer affect status or preview (#61 Task 3/4, PR #169).
- **Codex file-pool seq now aligns with message entries**, fixing ordering shifts
  (PR #168).
- **Sub-agent notifications / board / presets**: PR #167 cleanup; the parent card's
  sub-agent badge is recomputed from the same source (#134); the sub-agent-level preset
  entry is restored with distinct empty/unsupported states (#66).
- **Codex Q&A cancel now supports Esc** with explicit destructive-action wording
  (#80, PR #166).
- **Remote hardening**: escaped ingress hostnames parse correctly; saveToken gains a
  busy guard; named-parser config-line priority and charset handling are hardened.

### Engineering

- Split the bilingual changelog and backfilled v0.5.6–v0.5.8 English entries; added
  `nameEn` to the capability matrix; translated the remaining 7 English manual
  chapters; corrected the OpenClaw matrix cells.
- Added `CHANGELOG.en.md` to the website-notification trigger paths, so English-only
  changelog updates also trigger a website rebuild.

## [0.5.8] - 2026-10-16

### Added

- Added a built-in 3D tech-rabbit desktop pet as the new default, with a fresh 3D asset
  set and four voice groups of four original lines each; it is pre-selected on first use
  and sorted first in the built-in list. Built-in pet directories and descriptors were
  consolidated into a single registry (a uniform `public/pet/<dir>/` layout — adding a
  built-in pet now means creating a directory and appending one registry row). Legacy
  unprefixed activation pointers are normalized on read, upgraded installs keep their
  existing selection, and previously imported external pets with clashing names remain
  manageable.
- Errors now carry error codes across the board: failures in the Rust layer (remote,
  commands, services, inject, etc.) and the mobile network layer are unified as "error
  code + bilingual message", with a new CI gate that scans for hardcoded on-screen
  Chinese strings to prevent regressions (#123/#150/#157). Quote the error code in a bug
  report and the failure can be pinpointed.
- Added "session artifacts" as a fourth source for the file panel: artifact links and
  inline file references are scanned from session bodies (plain text and inline
  backtick paths, excluding triple-backtick code blocks) and wired into desktop and
  mobile from one shared implementation; preview honors an extension whitelist,
  existence filtering and rank-based fallback merging, and Codex sessions pass their
  working directory through as the base for resolving relative paths.
- The Codex trust gate became a persistent in-app action card instead of a one-shot
  system notification after registration (showing the card is not the same as clearing
  it — only "Copy command" or "Don't remind me again" dismisses it, and the card carries
  the `/hooks` command text as a fallback when the clipboard is unavailable). The reason
  a hook is not registered is stated as-is (on macOS Kimi shows "this platform does not
  ship a Hook channel yet — nothing to do"), and the signal-health section moved into
  the "Tools & Health" block in Settings.
- Tool badges refreshed to official artwork: DSH, Kimi, OpenClaw, WorkBuddy and others
  were redrawn from official sources, unifying the design language across all platforms
  (#149/#153/#154/#156).

### Changed

- Pet physics-based falling now defaults to off after every app restart (it can still
  be turned on within a session and cross-window sync is unchanged; per the user ruling
  of 2026-10-13).
- Dropped the OpenClaw option from board filters since message notifications are not
  supported for it; the card badge remains, and any leftover OpenClaw filter falls back
  to "All" automatically.

### Fixed

- Root-cause fix for false external-link reports on preset L4: with a symlinked HOME or the
  macOS `/var→/private/var` alias in play, self-created links are no longer misreported
  as external; ships with both universal and native defenses (#64).
- The injection key blacklist is now enforced at the Injector engine entry point, so
  all three legacy macOS channels go through the same check, closing the bypass gap
  (#79).
- Corrected the expected sha256 of the cloudflared macOS `.tgz`, fixing "External
  domain (no domain required): installer checksum verification failed".
- Remote "cannot connect" failures no longer auto-reset the Funnel: transient glitches
  now self-heal within a minute or two instead of wiping a perfectly good configuration;
  onboarding copy and diagnostic logs were updated to match.
- End-to-end fix for nested skills on Windows: skill id/name slash conventions are now
  uniform, and existing backslash ids are migrated automatically from the DB inventory —
  no manual action required.
- Cleared all pre-existing failures in the full Windows regression suite (11 + 1);
  win32 disambiguation logic was extracted and refactored, and identity markers now
  come from a single source of truth (#57).

### Engineering

- Checked the local gate script `ci-backend-local.sh` into the repository, mirroring
  the CI backend job (#127/#128).
- Switched the website-sync trigger to `peter-evans/repository-dispatch` (the
  previously referenced action does not exist under its official organization and failed
  silently).
- Annotated stale claims in historical docs (#131); added misuse guards around
  `tokens_used` and documented the invalidation conditions of `wait_child_bounded`
  (#97/#126); the settings layout lock now allowlists by value, with QR, copy and hint
  tiers put on record (#124/#125); removed the dormant API (#64).

## [0.5.7] - 2026-10-13

### Added

- Launch at login: a new "Launch at login" card in the Settings "Notifications & Pet"
  block, with a matching checkbox under the tray's "Show window" item — both share one
  read/write path (the `flip_and_sync` single point), so the checkbox state stays
  consistent in both places. The source of truth is a live read of the OS-side state
  (the Windows registry Run key across both HKLM/HKCU hives, plus the
  `Explorer\StartupApproved\Run` enable/disable markers written by Task Manager; macOS
  LaunchAgents) rather than local KV storage, so the UI cannot drift from reality;
  failures roll back and are reported honestly instead of claiming success. Autostart
  passes `--tuvis-autostart`, the main window slips quietly into the tray, and the pet
  still follows along. Uninstall cleanup has known limits: the NSIS hook only clears the
  HKCU entries of the user who ran the uninstall (leftover elevated HKLM entries are
  backstopped by write-after verification of the in-app switch); macOS has no uninstall
  hook, so the LaunchAgent plist must be removed by hand.
- Filter the desktop board by tool: an "All" chip plus eight single-select tool chips
  were added under the board tab bar; their icons and labels come from the same source
  as the card badges (chip background and selected state use the theme primary, which is
  not the same value as the badge background), and the filter semantics match the
  existing mobile `filterByAgent` (mobile already had filtering; this closes the gap on
  desktop). The choice is remembered in localStorage (dirty or invalid values fall back
  to "All"), the count bar always reflects all sessions, and an empty result names the
  tool honestly instead of showing a blank board.
- A "Show pet on startup" switch for the desktop pet, on by default and backward
  compatible via petConfig save sanitization (older saves without the key get the
  default true). This reverses the v0.5.6 behavior: startup visibility used to read
  `loadVisible()` (staying hidden if it was hidden last time) and is now decided by this
  switch, so users who had stashed the pet will find it showing up on every launch after
  upgrading.

### Changed

- Settings page reorganized: top-level section titles gained a primary color bar and
  larger type, and all 13 settings cards were unified with a gray header strip; the
  sections were reordered to Notifications & Pet → Appearance & Skins → Remote Access →
  Usage Stats → Tools & Health → Data Management, with Notifications & Pet as the
  default; on the remote end the appearance card is now always expanded, and on desktop
  its title was clarified to "Desktop appearance" to avoid ambiguity.

### Fixed

- Opening directories/files failed with `os error 6` in the installed build: a GUI
  process built with `windows_subsystem = "windows"` has no console, so child processes
  spawned for system actions such as "open directory / open MCP config file" reported
  an invalid handle. stdio is now explicitly nulled before spawning, and a
  `spawn_detached` single point consolidates every such spawn (directory/file opening,
  the deep-link `cmd /C start` fallback, and the window-marker helper exe). The root
  cause remains unconfirmed (the `detached` module docs list two candidate mechanisms
  and state plainly that "which one the explorer incident hit is still unexplained";
  real-machine handle-slot evidence is still needed); the one-click resume window path
  goes through the empty `ConsoleMode::OwnConsole` arm with stdio inheritance semantics
  and `CREATE_NEW_CONSOLE` unchanged verbatim (same-shape hardening, not re-verified on
  a real machine this round).
- Write actions on Codex APP sessions went down the wrong channel: the APP form (the
  ChatGPT desktop GUI) has no console, so the CLI keystroke-sequence channel that
  mode/permission switching and Q&A answering rely on simply does not work for it
  (confirmed on a real machine: `AttachConsole 0x80070006`, zero screen-read deliveries,
  Q&A `aborted:select`). Until the protocol arm lands, the four write endpoints
  `session-mode/switch`, `session-mode/menu`, `session-question/answer` and
  `session-approve` return 409 `app_form_pending` for sessions with
  `form=App ∧ tool=codex` before any terminal screen read or injection, and write an
  audit line (through the `audit_app_form_pending` single point); the mobile client then
  shows "APP sessions must take the protocol channel for this action — under
  development, please operate inside the APP" to guide users back to the APP. The CLI
  form is untouched and read-only endpoints are not gated. Note: `/session-send` and its
  queued insertion are a separate pre-existing path, already blocked for the APP form by
  `inject/routing.rs` with 403 `app_form`, and are not part of this new gating. A
  permanent hint was added under the Settings "Tool management" card
  (`settings.tools.boardRemoteNote`, bilingual): "Unchecked tools never appear on the
  board and cannot be messaged remotely".
- The launch-at-login registry entry silently failed when the path contained spaces:
  the Run value written by the upstream plugin is unquoted, so enabling failed on spaced
  paths while the status query still reported enabled. The value is now rewritten in
  place to a quoted form after enable (the pure `quoted_run_command` function plus
  boundary unit tests), rolling the entry back on failure; also added HKLM/HKCU
  dual-hive scanning, write-after verification on disable, and NSIS uninstall-hook
  cleanup of `Run\Tuvis` and `StartupApproved\Run\Tuvis`. (This item is hardening done
  while the same-release feature was being built; the feature does not exist in v0.5.6
  or earlier.)
- The desktop pet popped back up on its own a while after being stashed: v0.5.6
  created the window with `.visible(true)` right away, so once the UI had hidden it via
  `loadVisible()`, the 5-second startup fallback could not tell "not shown yet" from
  "the user wants it hidden" and called `show()` again, with nothing to hide it
  afterwards. Visibility is now governed by the authoritative `PET_PAGE_SPOKE` marker
  (`set_pet_visible` sets it, successful creation clears it, reuse keeps it, and the
  startup fallback checks it first), so a hide triggered by closing the follower is no
  longer forced back open, while the deadlock rescue path is preserved. Known
  limitation: the tray arm bypasses `set_pet_visible` (window-level direct show/hide),
  so within the roughly 5.8s narrow window the fallback may not respect a tray-initiated
  hide.

### Docs

- Truth-first rewrite of all 13 chapters of the user manual (full Chinese plus English
  skeletons — en/06-presets actually fell back from finished prose to a skeleton, while
  the other English chapters had been placeholder templates all along), with real-machine
  screenshots added, screenshot placeholders eliminated, and the manual mounted at the
  website's `/docs`.
- Added `docs/capabilities.json` as the structured source of the capability matrix
  synced with the website; in the README's multi-device capability matrix, OpenClaw's
  "view from phone" and "file preview" columns were corrected to ❌ based on real
  testing.

## [0.5.6] - 2026-10-11

### Added

- Tuvis branding applied across the board: app icons at every size on Windows and macOS
  were unified with the Tuvis visual identity in the rename batch, and the remote board's
  brand row and the PWA manifest were re-skinned to match.
- Remote Codex mode/permission switching with a screen-read loop: the Plan ↔ Act mode pair
  is a direct two-chip selector (a tap sends shift+tab; the current tier is highlighted and
  not clickable), and the four permission tiers are direct chips as well (read-only /
  default / auto-approve / full trust, including the second confirmation and proxy press
  for Full Access); the result is read back from the terminal screen, and the card
  highlight follows it.
- Full screen-read chain for the Codex Q&A panel: a two-phase machine covering
  multi-question, single-choice and Other-notes cases, guards against misreading the
  scroll-back region, plus a last-question zeroing gate and a two-condition submit gate;
  the Q&A card and the terminal always stay on the same question.
- Codex notes line synced by screen read: note text in the terminal is echoed live into the
  mobile input box (re-read after paging and after every action), and all three remote
  actions are in place — send, clear and overwrite (an input-line readiness gate plus a
  clear loop of at most two tabs, reading the screen after each press).
- Overwrite/clear lit up on the Claude multi-select card: once text has been written, the
  card offers Edit / Overwrite / Clear (the key sequences were settled on a real machine on
  2026-10-03; a previously missed flag had kept them dark).
- Graceful degradation for the approval card: when an approval is detected but the terminal
  dialog cannot be read, Allow / Deny are disabled and re-read automatically every 2.5s,
  becoming available only once options are visible (so a multi-select question panel can no
  longer be hit by approval keys).

### Fixed

- Codex mode read backwards: with the two-row status bar, Plan was read as Default (the
  bottom-up scan stopped at the shortcut row) — it is now judged from two sources (the
  status-bar row window plus the event row).
- Codex notes chain revived: the "notes are not persisted" behavior measured on 0.160.0 did
  not reproduce on 0.162.1, so remote free-form answering was restored and rewritten around
  the new semantics (clear = double tab; wait for the input line to mount before typing;
  verification failures now reconcile silently instead of flashing red).
- Silent reconciliation of cross-question races: paging to another question or submitting
  in the terminal while a verification window is open (legitimate terminal-side actions) no
  longer raises a red error — the page refreshes to realign the card and the input box.
- The Claude multi-select panel no longer masquerades as an approval dialog: options
  carrying checkbox marks make the dialog parser refuse to emit choices (a checkbox guard);
  the version drift where claude 2.1.287 stopped writing pending questions to the
  transcript is on record as issue #140.
- Self-healing migration for the renamed hooks: entries registered by pre-rename versions
  under the old `~/.mam` path are rewritten to the new `~/.tuvis` spec on startup (removing
  both the orphan-entry hook error and the silent failure of the question channel), and
  parsing now tolerates the BOM in codex's hooks.json that had broken registration.
- Notes starting with a digit are no longer invisible: notes such as "3 suggestions" were
  wrongly skipped as option lines — with the exclusion rule now sharing its source with the
  option-line parser, they are read as usual.

### Docs

- Added a secondary-development guide to both READMEs (forks must keep the MIT copyright
  notice; upstream PRs are welcome) along with a header hero image; the capability matrix
  moved to the end as a master table (12 capability rows × 8 terminals), with descriptions
  calibrated to this release's capabilities.
