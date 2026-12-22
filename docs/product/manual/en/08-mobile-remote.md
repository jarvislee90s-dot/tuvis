# Mobile Dashboard & Remote Injection

**Fresh-install defaults**: with no historical database (including legacy-brand data), Remote Access starts enabled, the release app attempts to register launch at login once, and remote-message device signatures are off. Enable individual channels as needed; upgrades keep their previous state. Turning a switch off is respected on later launches. Launch-at-login status reflects the operating system; a failed registration can be retried in Settings.

**Tailscale installer and manual installation**: on macOS and Windows, packages are saved in the system Downloads folder, including redirected Windows folders. The wizard follows a vertical timeline, with actions on the right and completed steps in green. The actual path and “Open downloads folder” appear only after download and verification; the pinned official “Download manually” link appears only if automatic download fails. If the installer cannot open, double-click the verified package from its downloads folder. On macOS, clicking “Install Tailscale” opens the system installer automatically; follow its instructions and authorization prompts, then return to Tuvis and click “Refresh status”. Cancelling does not mark installation complete.

**Both fixed-address wizards**: Own domain assumes your domain is already on Cloudflare and guides you through tunnel creation, Token entry and a confirmed connection, browser-side hostname binding, and board-response verification. External domain (Tailscale) follows its installation and enablement steps. Once required steps and public board verification pass, the timeline collapses and the address, copy/open actions, and QR code stay in the channel card; “View setup steps” reopens it. Later failures keep the summary with the previous address clearly marked unavailable; open and QR actions pause without restarting installation.

**Waiting for public DNS**: when the local board and Funnel are ready but public records are absent, the wizard shows elapsed time and an estimate of several minutes, potentially around ten minutes, while checking read-only about once per minute. No repeated retry is needed; overdue waits provide troubleshooting. Refresh and ordinary checks never reset Funnel; the explicit “Re-enable” repair retains configuration ownership safeguards. An enabled macOS extension needs no further action; a stopped backend first calls for checking the Tailscale client.

Step away from the desk and the dashboard comes with you — this chapter covers watching sessions from nine tools in a phone browser and replying remotely.

## What remote access is

The mobile board is the desktop dashboard served as-is to your phone's browser: the same traffic-light cards for nine tools, session details, approvals, and Q&A. Same WiFi uses direct LAN connection; across networks use a tunnel — one-click guided setup for Tailscale (Funnel, permanent address) or a Cloudflare quick tunnel / your own domain.

The board is served directly by the desktop process (local-first): data never leaves your machine and nothing is hosted on a third-party platform — the tunnel only forwards the connection.

## Four channel cards

**Settings → Remote Access** offers **four channel cards, each with its own switch and usable simultaneously**:

| Channel card                         | When to use                                                   | Notes                                                                                                                                                                                                                                            |
| ------------------------------------ | ------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| 📶 LAN                               | Phone and computer on the same WiFi / cable (**recommended**) | Fastest; requires the access PIN; **your own browser on this computer uses this card's address too** (its switch must be on)                                                                                                                     |
| 🔀 Quick tunnel                      | You're away and your phone is on cellular                     | Public, no signup (Cloudflare); **address changes every time it's enabled**                                                                                                                                                                      |
| 🌐 Own domain                        | You want a stable entry point                                 | Needs a Cloudflare account (free plan works) + a Tunnel Token; the address is **permanent** once configured — Tuvis downloads and supervises cloudflared for you, with a step-by-step guide in Settings                                          |
| 🛰 External domain (no domain needed) | You don't have a domain but still want a permanent address    | **No domain required**: the card's wizard walks you through installing Tailscale and enabling Funnel to get a **permanent** address like `https://<machine>.<tailnet>.ts.net/m`; you only install and sign in to Tailscale once on this computer |

**The access PIN applies to this computer too**: loopback access is **no longer PIN-free** — opening the board from this machine's own browser is treated exactly like a remote device (enter the PIN once, then remembered for 180 days). "This machine" is **no longer a channel card**: it is just one way to connect, using the address shown on the "LAN" card.

The PIN applies to **all four channels** (**including access from this computer**): enter it once per device for **180 days**, and after a PIN change every device must re-enter it.

## Connecting a channel

How to connect: confirm "Enable Remote Access" is on → enable the channel you want → click its card to reveal the address / QR code (**the link already contains the PIN, so scanning fills it in automatically**) → open it on your phone (**the URL must end with `/m`**). **The first run of "External domain (no domain needed)" goes through the card's wizard**: click "One-click setup" and it walks through detect → download from the official source with checksum verification → install (the system installer opens on macOS; an MSI wizard opens on Windows) → sign in to Tailscale (Tuvis turns the authorization link into a button; you finish in the browser) → turn off "block incoming connections" → enable Funnel → **reachability verification** — no command line at any point; on macOS you also approve Tailscale's system extension once in System Settings, and the first Funnel enablement may additionally need one browser approval (or none at all).

**The address is only shown after it passes a real check from outside the tailnet**: while verifying or not yet effective, the card honestly reports "taking effect" and gives the expected wait for the situation (several minutes, potentially around ten minutes, for public DNS; about 1–2 minutes when recovering after boot) — it never puts a dead link in front of you. Once verified it is re-checked periodically (about once a minute, less often when idle) and continues read-only checks on failure; an explicit repair requires your confirmation. The address never changes, paired devices never need re-pairing, and **Tuvis restores the channel automatically on every boot** (it waits for the Tailscale backend to be ready before re-enabling, so it never wipes a config that is still coming back).

> **Stated honestly**: the platform notes inside the wizard match the implementation — on Windows only the second half has been tested on a real machine (detect, enable, revoke and restart recovery after "installed / signed in"), while the **install and sign-in flow has not been run end to end**; on macOS the **write paths** (enable / revoke / self-heal) are **not yet verified on a real machine** either (read-only probing has been). The wizard says so on the spot per platform and does not pretend the whole flow has been verified.

## Enabling remote access

1. Confirm Remote Access is enabled in the tray right-click menu, or open **Settings → Remote Access**;
2. Inside **Settings → Remote Access**, enable channels as needed (LAN / quick tunnel / own domain / external domain (no domain needed) — independent switches, can run together);
3. An address is shown only after it has been verified reachable from the public side; enabled channels auto-restore after a reboot;
4. The tray menu shows the address directly, like `http://192.168.x.x:9420/m`.

![Settings → Remote Access (channels / access password / devices)](../img/remote-settings.png)

## Opening the board on your phone

1. Open the given address in your phone's browser (**it must end in `/m`**); scanning the QR code is recommended — the link already contains the access password and scanning fills it in;
2. Enter the access password on first visit, then password-free for 180 days; no app install needed;
3. First-time pairing, password changes, and device management (rename / kick, up to 10 devices) all live in **Settings → Remote Access**.

![Mobile board (interactive demo)](../img/mobile-board.png)

The screenshot above shows the site's interactive demo.

## Set up the remote workspace

- Choose from six layouts for the board, conversation and details. Thumbnails mark the active layout and explain unavailable choices. Drag dividers to resize panes. After zooming or switching to one column on a narrow screen, reopen the conversation to resume reading.
- Sort by time, project or status without changing the tool filter. Full cards and compact rows both show selection, unread messages and running status. Pinned sessions appear once. Drag projects into your preferred order, which survives refresh. Preferences are saved per host. Tabs can change sorting, density and pins independently.
- Preview the remote skin, light or dark mode, accent and font size. Expand reasoning, calls and results, or collapse execution sections when turn boundaries are known. Copy a whole message or one code block without the folding controls. Open files or subagents in details and follow available links back to the source message.
- To start a session from the board, choose a tool and project and optionally enter a first message. Check the host and folder, then follow startup progress. Preview history read-only before resuming the original session, moving it back to the board or confirming archive deletion. Returning preserves filters. After a timeout or restart, check the original launch or resume task before trying again.

## What your phone can do

- **See the cards**: traffic-light session cards for all nine tools; state changes push in about 2 seconds (banner + sound + vibration), degrading to 3-second polling if the stream drops;
- **See the files**: the file panel aggregates session files with preview (markdown / code / images) and split-screen layouts; four sources — beyond "uploaded by me", "tool reads", and "tool reads & writes", there is "**Session artifacts**": generated files that appeared in the conversation as a link or backtick path and still exist on disk (reports, charts, data produced by scripts/commands; only previewable types like md / images / html / json make the list). Files the tool actually rewrote still show as "tool reads & writes". Artifacts with relative paths need the session working directory for Codex CLI and Antigravity App. Other sources list artifacts with absolute paths only; paths inside triple-backtick code blocks do not count as artifacts (`~~~` fences and indented blocks are not recognized yet);
- **Codex APP message and file links**: recognized file paths in message bodies open the preview; uploaded/referenced images, generated images, and files changed or viewed also appear as structured artifacts with accurate source labels. A file entry can jump to its latest message reference by searching the current tail and at most four earlier pages (up to 50 messages per page); it does not keep loading beyond that range. If a path is overwritten, preview reads the current file on disk and does not retain historical versions.
- **Codex APP queue**. Sending immediately delivers only the selected item and leaves the rest paused. Editing restores the message only after withdrawal succeeds. Replace or append to an existing draft.
- **Combined sending when idle** (Codex APP only): after the current turn finishes naturally or you explicitly resume the queue, consecutive ordinary messages from the same device and conversation are sent together in their original order, separated by a blank line. “Send first” still sends only the selected message. Long content is split into batches; remaining messages stay queued, and drafts from different devices are not mixed. If delivery is unknown, check the entire batch instead of resending an individual member.
- **Codex APP per-operation adaptation** (F01–F08): Tuvis identifies the **running desktop
  contract** read-only and unlocks actions one by one — plain messages, blocking Q&A
  (multi-question / multi-value / free text), command and file approvals (approve / reject /
  cancel the turn), targeted interrupt, and **async answers while idle or running**. Desktop updates normally need
  no version registration; when identification is uncertain the affected actions stay closed with
  a stated reason — no guessing, no blind writes.
  - **Async questions**: once the separate running-answer contract matches and Auto-adapt is
    enabled, you can submit the group while the model runs. The model keeps running, and the
    existing queue pause and other queued messages stay unchanged. After acceptance, the group
    closes only when the desktop's formal answer is confirmed; unknown results are checked
    read-only under the original action and are never resent automatically. If state or history
    is unconfirmed, or a native blocking request is present, the draft is kept: handle the stated
    reason before submitting again.
  - **Approvals**: "Reject" rejects only this request (the turn continues); "Cancel the turn"
    interrupts the turn. When a file summary cannot be read there is no "Approve" entry — only
    reject or cancel.
  - **Adaptation details**: a single "Available actions" row above the composer lists what is
    usable; "N unavailable / Adaptation details" explains each reason and evidence source and lets
    you turn "Auto-adapt" off (newly adapted actions are withdrawn immediately; verified builds
    are unaffected). A one-time hint appears on first visit and stays dismissed after "Got it".
  - **Platform limits**: macOS is covered by probe evidence; Windows and some desktop builds stay
    per-evidence, and anything not closed remains honestly off.

## Session detail page

The session detail page (available controls depend on the tool and session):

- Expand details while running (thinking / tool calls are collapsible), auto-collapse to the final summary once a turn completes
- Markdown rendering (headings / lists / tables / code highlighting); project file paths in the text become clickable links
- **File panel**: aggregates the files a session touched, newest first, with document/image filters and a **200 / 500 / 1000 message** look-back range; **modified** files are highlighted and **read-only** ones are neutral (both previewable), and tapping the secondary line reveals the full path. The four sources — including "**Session artifacts**" — are described under "What your phone can do" above
- **File preview** supports eligible text and image files up to 20 MiB each in split or full screen. Upload limits depend on the attachment source.
- **Transfer progress and honest bandwidth disclosure**: uploads and downloads both show a **progress bar** (bytes transferred / percentage / instantaneous rate / ETA); **when the rate or the total size is unknown it shows bytes transferred only and never invents a percentage**. On a bandwidth-limited tunnel channel the file panel and the attachment area say **in place** that this is a channel limit, not a malfunction, with time estimates based on this channel's measured rate (about 1.5 minutes to download and 3.3 minutes to upload a 20 MB attachment) and a **full-speed upgrade path** (install Tailscale on your phone and join the tailnet to connect directly, 1–2 orders of magnitude faster)
- **Message bookmarks**: mark a spot to revisit with a colored dot (up to 10, one per color), jump back by tapping it, delete individually or clear all; stored in the browser — refresh-proof, cleared when Tuvis restarts or the tab is closed
- **Font size**: 50% / 75% / 100% / 125% for message text, file content, and the question / options / free-input text of Codex async question cards; interface controls and buttons such as submit do not scale
- **Archived history**: finished or unreachable sessions stop cluttering the board — registry-based archiving (history page lazy-loads 1/3/7 days), tap a card for a read-only detail view with one-tap reactivation; board cards can be closed/archived (CLI sessions stop their process, APP sessions get a true "close"). **Exception: an OpenCode card on macOS cannot end its process from the phone** (terminating by PID cannot be bound atomically to a process-generation check); the request is refused explicitly and never kills the shared service — end it on the desktop instead

## Read Antigravity sessions and open the official instance

On your phone, open **Antigravity APP** to read recorded user messages, replies, timestamps and tool summaries. Expand the file panel to preview files. Active **Antigravity CLI** cards also show local messages and file previews when Tuvis can verify their session. When no messages are available, the page shows the project and last activity.

Open **History** and select Antigravity to read completed steps from either client after its process exits. Each page adds 200 messages, up to the most recent 1,000. A byte limit applies to large histories. If a new process resumes a conversation, its older archive is hidden. Return to the list and refresh if the source file is missing, the host changed or the session cannot be verified. History offers no sending, resuming, removal or external links.

1. On the desktop, go to **Settings → Remote Access → Tool-specific settings → Antigravity official instance**. Refresh the list and select the live App by PID and start time.
2. Enable [Google Remote Control](https://antigravity.google/docs/remote-control/) in the App, copy its official instance link and save it in Tuvis. Saving replaces the previous target. Tuvis strips account selection, email, conversation hints and other parameters. Bind the new instance again after the App restarts. Use **Remove link** to clear the saved target.
3. On your phone, choose **Open official instance** and sign in to the browser with the same Google account as the App. Check the conversation on the official page. The link targets the instance only. Reading the Tuvis page leaves the desktop window and browser navigation unchanged.

Tuvis does not receive Google sign-in information. Existing sessions have no controls for sending, queueing, stopping, approving, answering questions, reviewing plans, uploading, resuming or closing. If the archive contains Antigravity sessions, filter by another tool to clear its records. Revoking a device ends its Tuvis access. Sign out of any open Google sessions separately on the official site.

On the same settings page, find **CLI shared server**. On macOS, if the CLI passes the checks, choose **Stay independent** (`off`), **Attach only to an existing server** (`attach`) or **Start automatically if needed** (`auto-start`), then select **Save CLI setting**. Windows shows the setting read-only. Changes apply to new `agy` windows. Existing independent windows stay independent. The server may keep using memory after the windows close. **Restore previous setting** is available only while Tuvis can verify its own saved change. If another program changed the setting, select **Refresh CLI setting** and review it first. Turning sharing off or restoring settings leaves running services and tasks alone.

Select **List CLI windows**, choose the original window and select **Check connection**. The result only reports the local server connection at the last check. It cannot confirm control of a conversation. Tuvis has no direct official link for the CLI. If the original terminal already displays an official remote control URL, open it yourself in a browser. Shared windows may lack this option.

### Start an Antigravity CLI session from your phone

1. Enable Antigravity and install official `agy` 1.5.32 or later in its default location. Check the observer in **Signal Health** and sign in on the computer. Windows opens a dedicated console. macOS uses Terminal and may ask for Automation permission.
2. Tap **+**, select **Antigravity CLI**, choose a local project directory and enter a first message. A blank message sends `hi`. The usual ASCII, local volume and system folder rules apply. The first message is passed as a launch argument and may appear in the local process list. Omit secrets.
3. Review the host, tool, folder and first message before confirming. Handle any workspace trust prompt on the computer. Tuvis checks the new process, conversation and first recorded message. If delivery is uncertain, check the host and board before creating another session. **Finish tracking after checking** clears the local form and tracking without cancelling or resending the request.

If an older tab shows a missing label or wrong icon, reload it once. Updated clients check for new builds when they return to the foreground or reconnect. Save any drafts before confirming a reload.

## Send, queue and approve

1. **Check the target.** Native links, status and errors appear above the composer. Attachments, the session options summary and the primary button sit below. After a host change, lost connection or expired binding, reopen the target from the current board. The old page cannot write to a new instance.
2. **Adjust session options.** Tap the summary to see settings. Long values wrap and read-only fields explain why. Closing the panel preserves the draft. Changes are applied in sequence and verified against the latest settings from that session. Confirm any increase in permissions.
3. **Send or stop.** An empty draft shows Stop during a stoppable turn. With content, you can queue a message. Even at 100%, wait for attachment confirmation. Pending, failed or interrupted uploads block sending and keep the button from switching to Stop. Remove failed items before adding them again. Reselect attachments after changing projects. Late receipts clear only the submitted draft and its attachments.
4. **Manage the queue.** When available, send an item immediately, edit it or withdraw it. Check the impact before confirming an interruption. A local one-at-a-time queue advances only after a natural turn end and confirmation that input is welcome. Resolve pending approvals, errors or uncertain results first. Pausing holds future local dispatches. Messages already accepted by the tool may still run. Prioritizing or withdrawing an item preserves unrelated pauses, even across restarts.
5. **Check delivery.** Distinguish unwritten, accepted, confirmed and unknown results. If a receipt is missing, check the original action without resending through another channel.
6. **Answer or approve.** Use single choice, multiple choice or free text as offered. More than six options are paginated with numbering and selections preserved. For grouped answers, editing, clearing and navigating affect only local drafts. Submit once at the end. An unknown result preserves answers for checking against the original turn and group. Read long commands or plans page by page, choose an offered decision and check the outcome.

WorkBuddy sessions are read-only. OpenClaw is available on the desktop board only.

- **Codex Desktop remote control (experimental, verified per operation)**: Tuvis reads the installed Desktop contract and verifies each operation separately. Bidirectional dismissal after idle async answers is verified on Windows `26.1103.3517.0`. The app shows the reason when an operation lacks supporting evidence. Recognized file references in message bodies open the existing preview; returning from a preview searches the current tail plus at most four earlier pages for the latest reference. Preview always reads the file's current contents and does not retain historical versions. See the capability matrix below.

|             Session detail · messages              |            Send · queue & jump            |
| :------------------------------------------------: | :---------------------------------------: |
| ![Session detail](../img/mobile-detail-v0.5.0.png) |  ![Send](../img/mobile-send-v0.5.0.png)   |
|                **Approvals · plan**                |          **Q&A · multi-select**           |
|   ![Approvals](../img/mobile-approve-v0.5.0.png)   | ![Q&A](../img/mobile-question-v0.5.0.png) |


### DSH native controls and official console

1. On your computer, open **Settings → Remote access → ③ Tool-specific settings → DSH**, select a Desktop or Web instance, and enable remote control. Follow the card through plugin installation, host restart, and authorization until it shows Ready. Turning control off revokes access before waiting for the host to exit and uninstalling the plugin. Use **Retry close** if closing fails.
2. Before sending text, files or images, check for read-only, paused or accepted status above the composer. The official console link is separate from session settings.
3. Fill ordinary questions one at a time and submit the group once. Verified official macOS packages offer Allow once or Deny only for Bash requests under `workspace-write` or `danger-full-access` when the command, pending record, live event and target agree. Handle plans, session-wide control grants and other requests in the official client.
4. While the session is idle, you can view and change its official permission, model, and reasoning settings. Permission changes require confirmation. Changing the model or reasoning effort also saves a new default for the host profile. The page distinguishes the current selection from the last actual use.
5. Select **Open DSH console** to open the same instance in a new tab through the current remote entry. The original page keeps its draft and scroll position. The official page can show that instance’s sessions and settings. Revoking the device, switching instances, or stopping remote access invalidates the relevant entry and active connections.

The file panel and transcript share the preview UI. You can open verified `present` deliverables. Native media without verified host read access shows as unavailable. macOS offers read-only subagent lists and details. Isolated macOS Desktop verification covered sending and settings readback. macOS Web writes, native Windows behavior, and real console round trips over all four channels await validation. Windows Web instance attribution is unavailable. Use the desktop for system directory pickers, in-app billing, and app updates.

### Codex Desktop adaptive control (experimental)

Tuvis reads the running Desktop contract and unlocks actions per operation — plain messages, blocking Q&A (multi-question / multi-value / free text), command and file approvals (accept / decline / cancel), targeted interrupt, and async answers while idle or running. An unknown build attempts sends under target/state/protocol guards; destructive actions stay evidence-gated. Desktop sessions never fall back to headless.

- **Skip and restore async questions**. In a single-question group, select “Skip this question” and choose to skip it in Tuvis only. Eligible Windows sessions can pair with the desktop card and attempt to close it. Tuvis shows the two results separately. “Restore display” brings back the Tuvis card. Handle the desktop card on Desktop. Groups with multiple questions can still be archived and restored.
- **Blocking question cards**. Use “Previous” and “Next” to move between questions, then submit once from the last question. “Skip (Tuvis only)” collapses the whole card in this tab. Select “Still pending · expand” to reopen it. The page keeps your place and draft until you refresh, when you start again at the first question. Pending desktop questions still restrict ordinary sends.
- **Grouped async questions**: one card per source group; fill question by question, previous/next keeps drafts, and submit the whole group once from the last question. When several groups are waiting, the dock shows the current group only and a "{{count}} more group(s)" entry expands the list of the other waiting groups to switch between (answered groups are not counted). Long question stems collapse to three lines with "Show full question" / "Collapse question"; free-text input starts collapsed behind "Other answer"; the question, options and free-input text follow the session font-size setting while submit and other buttons keep their size. Answered groups close automatically and do not return after refresh.
- **Answer mode**: options and free text are mutually exclusive. Choosing an option clears old text; typing text clears the visible option. A restored old option that no longer exists is placed in the visible text field — Tuvis never submits an invisible answer.
- **Desktop IPC** checks command, file and permission approvals and async answers separately. Disconnection disables writes from the old view. Priority delivery and pauses are checked against the original operation. Withdrawal releases only its own pause.


### ZCode unified control (official bridge · opened per build capability)

- **Get the desktop side ready**: in the ZCode card under **Settings → Remote Access → ③ Tool-specific configuration**, save the official remote link (see above), click "Authorize" to complete official **BigModel** authorization, then click "Connect". **Saved ≠ connected**: the link only locates the device, and the card state (not configured / authorization needed / connecting / paired / offline / connection conflict) reflects the official side; the ZAI channel is not live-verified, so its authorize button stays disabled with the reason shown.
- **One mobile UI**: once the connection is paired and the session is ready, a ZCode session reuses the same composer, question cards, approval cards and model / thought controls as the other tools (interrupt is now folded into the primary button — see "ZCode session options and stopping" below); drafts are kept and receipts distinguish "accepted / confirmed / result unknown", with unknown results never auto-resent. **The board, messages and file previews always keep working** — losing control never blocks reading.
- **Capabilities open per build (stated honestly)**: control capabilities are resolved **one by one** against the host build's evidence — a known build with real-machine evidence (`3.16.2.8769`) opens confirmed capabilities from the static table; an **unknown build** (e.g. after the official app upgrades) no longer goes fully grey: capabilities whose interface shape and real target match open as **candidates** first, and the **first time you actually use** one, Tuvis runs a bounded confirmation (a 5-second watch after the send for the host state to advance — never resends, never sends any test message). A confirmed use sticks; an explicit failure degrades that build + capability. Queue writes have a stricter W0 stop gate: until real-host evidence is complete, normal builds do not open remove, edit, reorder or resume based only on a static command table. Capability states recompute automatically when the build / protocol / evidence changes; old verdicts never carry across builds.
- **Unavailable means a visible reason**: only **currently available** actions appear; unavailable controls are disabled with **an in-place plain-language reason** (e.g. "this action still needs confirmation in the terminal — continue there", "this action is not supported yet" — driven by frozen server reason codes and localized). There is no probe page, probe button or compatibility badge anywhere — build-compatibility state is an internal decision, never surfaced and never something you must act on.
- **"Disconnect and take back" on conflict**: opening the official page kicks Tuvis into "connection conflict" (the protocol allows a single controller at a time). The mobile control area then shows a "**Disconnect and take back**" button, and using it is one step: **tap it once** — Tuvis drops the conflicting connection and immediately reconnects with the saved authorization (credentials kept; no re-authorization), and the state returns to "paired". It tries **once**: if the official page is still online and the state is still conflict after the attempt, a hint next to the button asks you to **close the official page first** and retry manually — it never loops. On failure the button shows the localized reason for the frozen error code.
- **The official page is only an auxiliary entry**: "Open the official page" opens only when you choose to check the link yourself; leaving the app changes no card state and does not mean unified control is ready. Tuvis never automates the official page via DOM, never signs you in or toggles your ZCode, and keeps authorization and connection on this machine only — official credentials stay here (the account JWT lives only in the system vault + controlled memory; see "ZCode authorization, automatic restore, and Disconnect / Forget" above), and the phone never holds any credential or short-lived token.

#### ZCode session options and stopping

Open session options for provider, model, reasoning effort and collaboration mode. On macOS `4.2.0.11320`, mode changes require matching protocol and configuration. Check the reported mode after applying. With an empty draft, Stop uses the dedicated queue operation for a uniquely identified foreground execution and pauses the local queue. Enter a new draft after refreshing. The old page cannot submit again.
- **The "?" under the attachment "+"**: it reveals the **existing** attachment-storage note (attachments land in your project directory under `.tuvis-attachments/<session>/`, are excluded from local git, and the folder can be cleared wholesale when the project wraps up). It only toggles the note — it never opens the file picker, uploads, or sends.
- **Pending cards: blue = question, red = approval, plan approval has its own label**: for a **group** of questions only one is shown at a time ("Question n of N") with options stacked vertically; answers are staged on the phone in the original question order, and a single "Submit" on the confirmation page sends **one** submission for the whole group — never a per-question message to the terminal. Approval cards offer only the **existing restricted options** (allow once / deny); the command body is collapsed by default and read-only when expanded (it is never submitted). **Plan approval (`ExitPlanMode`/`plan_approval`) renders as a dedicated "Plan approval" card**: when the host card has exactly one `approve` option and `single_select` is available, it offers "Approve and start implementation"; approval resolves the existing pending interaction, not a normal message. You can also enter feedback and choose "Send feedback": the host keeps plan mode and sends the text back to the agent as plan feedback instead of approving; Tuvis never fabricates an approval frame. If the card shape is not exact, the capability is closed, or the action fails, the card explains why and keeps "Open official page". Other non-answerable types such as MCP forms keep the generic read-only reason. When the command body was truncated, the card says "The content is not fully shown — check it on the official side" and removes "Allow once" (Deny and "Open official page" stay).
- **Tuvis outbox (the new local queue)**: while a turn is running, or when the local outbox already has items, sending from the phone stores the message in **Tuvis's own outbox** first and does not hand it to ZCode yet. The list is expanded by default and shows "Item N | first 20 grapheme clusters | Send this one / Edit / Retract" per row. A successful enqueue means "added to the Tuvis outbox", **not that ZCode accepted it**. A page refresh or Tuvis restart keeps pure pending items. If a send was accepted before the restart but its terminal state cannot be proven, the queue shows "Results to review" and pauses; click **"Confirm and resume queue"** — confirmation only clears the barrier and never resends the old message, then only the still-pending items are delivered. While review is outstanding, "Resume queue / Send this one" explain the reason and stay disabled, so a click never silently succeeds without sending. Full text and attachment references stay in the local business table and never enter logs, audit or evidence.
- **"Send this one" sends exactly one item**: if a turn is running, Tuvis asks for confirmation, then stops that turn and sends only the selected item; the other pending items stay paused. If the stop result is unknown, **the item is not sent** and is marked for review; Tuvis never re-stops or resends under a new ID.
- **Edit and retract**: only queued items qualify. Edit restores the full text and attachment references; when the composer already has text Tuvis first asks replace / merge / cancel (cancel is the default) and never overwrites continued writing. Edit/retract racing with automatic delivery has one winner; the loser refreshes the real state instead of claiming success.
- **The official queue remains a separate observation**: it contains items ZCode itself accepted, with a different source from the Tuvis outbox. Official remove/edit/reorder/resume still sit behind the W0 real-host gate in normal builds; when unverified, their buttons stay disabled with a reason. Never read "N items in the Tuvis outbox" as "N items in the official queue".
- **Provider, model and thought level**: choose a **provider** first, then a model from that provider's catalog, then a level that belongs to that model; selecting only a provider writes nothing, and choosing a model submits the full triple once. Providers the host marks explicitly unavailable stay disabled; a provider with no `available` field is marked "availability unknown" and can be selected, but before submitting a model/level Tuvis asks again that the switch may be rejected, then sends exactly one full triple; a rejection is shown in place without optimistically changing the current selection. Levels never carry across providers. Real switching between two configured providers and context retention remain on-device validation.
- **Collaboration mode (R10)**: four writable choices — Plan / Confirm before changes / Autonomous / Full access (Auto edit is read-only compatibility). Selecting only updates the pending choice; "Apply mode" sends one frame. **Full access** adds an explicit confirmation dialog that defaults to Cancel. An accepted ACK is not an effective config: the confirmed label only follows a fresh, normalized mode (`planEnabled=true` means Plan), never upgrades optimistically, and never restores a wider mode automatically.

### Terminal interaction per tool — current status and limitations (reported honestly)

- **Claude Code** shows the actual numbers and choices for plans, Bash and file approvals. If they cannot be matched, use the terminal. Submit locally drafted answers as a group. Recheck unresolved submissions against the terminal and native records. On macOS, writes and interruptions check terminal ownership, residual input and the current turn. Text and image delivery includes a separate Return step. Do not press Return again.
- **Codex CLI** shows session mode and permissions separately. Questions in prose stay in the transcript. Only a verified question panel produces an actionable card.
- **Kimi Code** reads model and reasoning effort from the bound terminal footer on macOS. Handle unverified Terminal.app mode and permission changes on the computer.
- **OpenCode** shows native mode and a read-only model in session options. Queue while running, stop with an empty draft or hold new messages while paused. Questions and approvals use server-provided choices. A lost binding preserves drafts without falling back to terminal input.

### OpenCode native interaction

1. Desktop **Settings → Remote Access → OpenCode native interaction**: turning the **OpenCode remote control** master switch on installs both the observer and the native write bridge, and turning it off uninstalls both. The status line shows a single conclusion; when something is wrong, expand details for the reason plus **Install / repair** and **Uninstall**.
2. The same section also exposes the **Secure bridge for native writes** install / reload / uninstall entries. Installing modifies the `plugins` list of the global `~/.config/opencode/opencode.json` and writes `~/.tuvis/opencode-bridge/` (existing entries are preserved and a backup is written), then triggers one config reload; the app asks for confirmation first. If it shows **Plugin installed; waiting for the service to load it**, use **Reload OpenCode config** or restart the OpenCode service. Native writes require the status **Connected to service PID …**.
3. The legacy policy switch is retired: old setting values, old IPC / HTTP entries and old clients cannot unlock legacy terminal writes, and a historical value does not restore compatibility automatically. The native route is the only session write channel on both platforms; the Windows scope is described below.
4. Before each write, Tuvis verifies device authorization, tool, session, normalized directory, service and original process identity plus generation, and that operation's contract and semantic evidence. Accepted, actually applied and unknown results are reported separately; **connected / readable** does not mean **owned / writable**.

**Current writable range (reported honestly)**

- **Available**: send messages (attachments prepared locally and then delivered by the bound native send), stop the turn currently executing (session-level: it stops only the turn that was running when the service received the request — it does not delete the session, kill the process or clear the queue), switch the primary mode used by subsequent turns (idle only), approve **once** / **reject**, submit grouped answers, inspect the local queue and retract unsent items, and jump the queue (an item already local-pending or already in the OpenCode queue is turned into a native steer).
- **Explicitly unavailable — ending the OpenCode terminal process remotely.** On macOS, terminating by PID cannot bind the process-generation check to the signal atomically, so this operation is refused for OpenCode with `OC_CLOSE_TARGET_UNVERIFIED`; it never closes the shared service as a shortcut. Close the process on the desktop instead; other tools and the existing Windows entries are unaffected.
- **Not open / not accepted**: permanent authorization ("Always allow") stays closed by plan (permission rule reading and mapping are incomplete); continue, native cancellation of a pending question group, and native recovery have not completed the relevant semantic or product acceptance. A visible button, an endpoint name or a historical terminal capability does not establish availability, and ordinary TUI, standalone and explicit `--server` launch forms cannot share acceptance conclusions.
- **Platform**: both macOS and Windows implement the native write bridge, with different evidence surfaces (see the next section). Other platforms report peer-identity verification as unavailable and never degrade to legacy writes.

### OpenCode native interaction · Windows

Windows connects differently from macOS: instead of a cross-platform bridge it uses a private local named pipe plus kernel TCP ownership proof to bind "the window you are looking at" to "the service it is really connected to". Availability opens operation by operation — a button that is not shown is not open, and there is no hidden "should work in theory" entry.

**Prerequisites (all required)**

1. Desktop **Settings → Remote Access → OpenCode native interaction**: turn on **OpenCode remote control** and let the observer and bridge plugins install. Installation edits OpenCode's `plugins` list after writing a backup; when it reports "waiting for OpenCode to load the plugin", restart the OpenCode TUI and refresh.
2. **Settings → Tools → OpenCode → Program location** reports a resolved entry. Phone creation and history restore both use this absolute entry; if a manually chosen path stops working the app reports an error instead of silently switching to another binary on PATH.
3. OpenCode runs as a plain `opencode` (the managed service), not a manual `--server`, `--standalone`, or the OpenCode Desktop GUI.

**Current scope (per registered operation)**

- **Available**: read real message bodies, tool progress, pending forms and the native queue; send text and attachments; approve; submit grouped answers; stop the current turn; switch Build / Plan primary mode; retract queue items, plus upstream retraction and upstream queue promotion. Whether any single item appears is whatever the UI reports from its registration.
- **Read-only**: explicit `--server` forms only offer candidate preview and per-window read-only viewing; confirmation and every business write are refused. This is the formal boundary of this release, not a defect.
- **Explicitly out of scope**: ending the OpenCode process or closing its window remotely; native writes for `--standalone`, remote addresses or the OpenCode Desktop GUI; rebinding across generations or with attachments (rebinding is limited to same-window, same-generation plain-text unsent items).

**When the result is unknown**

After a lost receipt, disconnect, refresh or restart, accepted / applied / unknown are reported separately. An unknown result can only be verified read-only against the original action — Tuvis **never resends automatically**, and never switches target, injects keystrokes or delivers headlessly on your behalf. To change target, retract an eligible old item locally first, then confirm the new message as a new action.

**Not yet accepted on a real machine (stated honestly)**

Always allow, upstream retraction, upstream queue promotion and the three local queue forms currently hold isolated or synthetic contract evidence: they are registered but await on-device proof. The Windows history-restore read / send / refresh loop has no on-device conclusion yet either. The UI opens what it can actually prove and never treats isolated mechanism tests as field acceptance.

**Disconnects, refreshes and unconfirmed results**: use the native view's reload and action **Verify** entries. Verify only reads results and never resends. Acceptance does not establish that an action took effect; a timeout, disconnect or missing result does not establish that nothing was sent. Existing queued, accepted and unconfirmed records are retained, and reconnecting or refreshing never reroutes them automatically. If a result remains unconfirmed, keep verifying and inspect the original tool before resubmitting the same intent (to avoid submitting it twice).

**Drafts and official state**: unsubmitted text and questionnaire answers are phone-local drafts. Editing, clearing, changing questions and abandoning drafts neither operate the remote tool nor revoke submitted actions. Official native state comes only from interfaces, events and reliable records bound to the same instance; missing or unconfirmed state stays unknown, and local send history is not evidence of completion.

## Legacy terminal cards trust the screen-read

This applies only to paths that actually inject terminal keys / text; it is not a prerequisite for OpenCode native API actions. Remote injection is best-effort and drift is inevitable: **the card's source of truth is the terminal screen-read** — every injection receipt carries a post-action screen-read snapshot for verification, and mismatches fall back to terminal truth automatically; refreshing / reopening the page re-syncs from the snapshot; when the screen-read is unavailable (e.g. the process exited) the snapshot is empty and the card conservatively keeps the current state.

> 🔒 The address + access password is the key — do not share it; too many wrong entries locks access for about 10 minutes.

> 💡 Nine out of ten connection problems are one of these: router "AP isolation", an address missing the `/m` suffix, or a firewall blocking inbound — see the troubleshooting chapter.
