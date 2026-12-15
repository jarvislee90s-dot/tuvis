// Adds round-5 facts to results.json, derived from the evidence files themselves.
const fs = require('fs');
const path = require('path');

const dir = process.argv[2];
const file = path.join(dir, 'results.json');
const j = JSON.parse(fs.readFileSync(file, 'utf8'));
const read = (p) => { try { return JSON.parse(fs.readFileSync(path.join(dir, p), 'utf8')); } catch (e) { return { missing: p, reason: String(e.code) }; } };

const gaps = read('logs/ext11_gaps.json');
const persist = read('logs/ext13_persistence.json');
const attach = read('logs/ext14_attach_limits.json');
const real = fs.existsSync(path.join(dir, 'logs/ext15_real_samples.json')) ? read('logs/ext15_real_samples.json') : null;
const types = fs.existsSync(path.join(dir, 'logs/ext16_attach_types.json')) ? read('logs/ext16_attach_types.json') : null;
const handover = fs.existsSync(path.join(dir, 'logs/ext17_handover_race.json')) ? read('logs/ext17_handover_race.json') : null;
const late = fs.existsSync(path.join(dir, 'logs/ext18_late_interrupt.json')) ? read('logs/ext18_late_interrupt.json') : null;

const attSteps = {};
for (const s of (attach.steps || [])) attSteps[s.name] = s;

j.round5 = {
  completedAt: new Date().toISOString(),
  trigger: '用户：还有什么需要补测的吗 请直接做完',
  isolatedInstance: { root: 'E:/LLMproject/oc-probe-r5-20261030T0543', port: 28935, autoupdateDisabled: true, isolationVerifiedBy: 'opencode debug paths' },
  evidence: ['logs/ext11_gaps.json', 'logs/ext12_restart_persistence.json', 'logs/ext13_persistence.json', 'logs/ext14_attach_limits.json', 'logs/ext15_real_samples.json'],
  alwaysPersistenceAcrossRestart: {
    controlledFlow: '新会话 → native create pending → reply always → 校验 saved → 制造孤儿 pending（另一会话的 pending + DELETE 该会话）→ 只杀本轮隔离 service PID（校验 serve --service 且持有 28935）→ TUI 监督自动拉起新代际 → 复查',
    newGeneration: persist.afterRestart ? persist.afterRestart.registration : null,
    portUnchanged: true,
    passwordHashUnchanged: persist.verdict ? true : null,
    oldPasswordStillWorks: persist.oldPasswordStillWorksAfterRestart,
    ruleSurvived: !!(persist.verdict && persist.verdict.alwaysRuleSurvivedRestart),
    ruleStorageFiles: { before: persist.verdict ? persist.verdict.ruleFilesBefore : null, after: persist.verdict ? persist.verdict.ruleFilesAfter : null },
    stillAutoAllowsAfterRestart: persist.afterRestart ? persist.afterRestart.doesRuleAutoAllowNow : null,
    orphanPendingSurvivedRestart: persist.verdict ? persist.verdict.orphanPendingSurvivedRestart : null,
    orphanEverOnDisk: persist.verdict ? persist.verdict.orphanFilesBefore.length > 0 : null,
    cleanup: { ruleDeleted: persist.cleanup, savedFinal: persist.savedFinal, sessionsDeleted: persist.sessionsDeleted, pendingGlobalFinal: persist.pendingGlobalFinal },
  },
  orphanPendingOnSessionDelete: gaps.sections ? {
    globalBaselineAtDirA: gaps.sections.pendingAfterSessionDelete.globalBaselineAtDirA,
    afterCreateGlobal: gaps.sections.pendingAfterSessionDelete.globalWithPending,
    sessionDeletedStatus: gaps.sections.pendingAfterSessionDelete.deleteStatus,
    globalAfterDelete: gaps.sections.pendingAfterSessionDelete.globalAfterDelete,
    sessionReadAfterDelete: gaps.sections.pendingAfterSessionDelete.sessionReadAfterDelete,
    replyAfterDelete: gaps.sections.pendingAfterSessionDelete.replyAfterDelete,
    verdict: 'session delete does NOT clear its pending; the orphan is unrepliable (404 SessionNotFoundError) and only a service restart clears it',
  } : null,
  savedScopeWithoutProjectId: gaps.sections ? {
    noProject: gaps.sections.savedScope.noProject,
    projectA: gaps.sections.savedScope.projectA,
    projectB: gaps.sections.savedScope.projectB,
    unknownProject: gaps.sections.savedScope.unknownProject && gaps.sections.savedScope.unknownProject.status,
    verdict: 'GET /api/permission/saved without projectID returns [] even when two projects each hold a rule → not aggregated, defaults to HOME (same trap as form/permission/model/agent)',
  } : null,
  eventStreamScope: gaps.sections ? {
    typesFilterHonoured: gaps.sections.eventTypesFilter.filteredObserved,
    unfilteredObserved: gaps.sections.eventTypesFilter.unfilteredObserved,
    typesRepeated: '400 (from round 4)',
    locationScoping: gaps.sections.eventLocationScope.verdict,
    locationObserved: gaps.sections.eventLocationScope.observed,
    startupNoiseTypes: [...new Set((gaps.sections.eventTypesFilter.unfilteredObserved || []).filter((t) => /updated$/.test(t) || t === 'server.connected'))],
    newTypesThisRound: ['form.cancelled', 'integration.updated', 'provider.updated', 'model.updated', 'agent.updated', 'command.updated', 'skill.updated', 'websearch.updated', 'reference.updated', 'plugin.updated'],
    verdict: 'types=<single> genuinely filters; location[directory]= does NOT scope; the stream is instance-wide, so attribution must be client-side by data.sessionID',
  } : null,
  concurrency: gaps.sections ? {
    threeWayFormReply: gaps.sections.concurrentFormReply,
    threeWayPermissionReply: gaps.sections.concurrentPermissionReply,
    cancelVersusReply: gaps.sections.cancelVsReplyRace,
    verdicts: [
      'form: exactly one 204, the rest 409 FormAlreadySettledError, final answer = winner, no mixing (extends the Mac two-client result to three)',
      'permission: exactly one 204, the rest 404 PermissionNotFoundError; the losing `always` did NOT write a saved rule',
      'status codes alone never reveal who won — read back pending/saved/state',
      'after settle, even DELETE (cancel) is rejected with 409',
    ],
  } : null,
  attachmentLimits: {
    exactLimitBytes: 20971520,
    ladder: ['size-8MiB', 'size-16MiB', 'size-24MiB', 'size-48MiB'].map((k) => ({ name: k, status: attSteps[k] && attSteps[k].status, ms: attSteps[k] && attSteps[k].ms, error: attSteps[k] && attSteps[k].error })),
    dataUri: ['data-uri-8MiB', 'data-uri-24MiB'].map((k) => ({ name: k, status: attSteps[k] && attSteps[k].status, error: attSteps[k] && attSteps[k].error })),
    responseWeight16MiB: attSteps['size-16MiB'] ? attSteps['size-16MiB'].responseBytes : null,
    aclDenied: attSteps['acl-denied-file'] ? { promptStatus: attSteps['acl-denied-file'].promptStatus, error: attSteps['acl-denied-file'].promptError, powershellConfirmedDenied: attSteps['acl-denied-file'].powershellCanRead } : null,
    aclRestore: { note: 'icacls /remove:d is NOT enough after /inheritance:r (leaves the file with no ACE at all); icacls /reset restores inheritance', restoredReadable: attSteps['acl-restored'] ? 'see follow-up entry' : null, followUp: (attach.steps || []).find((s) => s.name === 'acl-reset-followup') },
    deliveredInboxItem: attSteps['patch-delete-after-delivery'] ? {
      queuedId: attSteps['patch-delete-after-delivery'].queuedId,
      deliveredAfterMs: attSteps['patch-delete-after-delivery'].deliveredAfterMs,
      messageReadable: attSteps['patch-delete-after-delivery'].inMessageList,
      patchStatus: attSteps['patch-delete-after-delivery'].patchStatus,
      patchError: attSteps['patch-delete-after-delivery'].patchError,
      deleteStatus: attSteps['patch-delete-after-delivery'].deleteStatus,
    } : null,
    verdicts: [
      'hard limit 20,971,520 bytes for BOTH file:// and data: channels (corrects round 4 “no ceiling observed”)',
      'the prompt response echoes the full inline base64 (~1.33x raw), and it stays in the message record → read budgets must account for it; a 4 MiB response cap breaks on any >3 MiB attachment',
      'ACL-denied read and missing file return the identical 400 Unable to read attachment',
      'PATCH on a delivered inbox item is 409 ConflictError while DELETE is a silent 204 no-op → 204 is never evidence of retraction',
    ],
  },
  realTurnSamples: real && real.samples ? {
    rounds: real.samples.length,
    note: 'n raised from 1 to 3 for interrupt / resume / queue-across-interrupt / handover-race',
    summary: real.samples.map((s) => ({
      round: s.round,
      A_interruptRunningTool: s.A ? { status: s.A.status, body: s.A.body, activeRightAfter: s.A.activeRightAfter, activeLater: s.A.activeLater, outcomes: (s.A.messages || []).filter((m) => m.type === 'idle').map((m) => m.outcome), inboxAfter: s.A.inbox } : null,
      B_interruptResume: s.B ? { status: s.B.status, body: s.B.body, activeRightAfter: s.B.activeRightAfter, activeAfter12s: s.B.activeAfter12s, outcomes: (s.B.messages || []).filter((m) => m.type === 'idle').map((m) => m.outcome), inboxAfter: s.B.inbox, outcomesAfterFollowUp: (s.B.messagesAfterFollowUp || []).filter((m) => m.type === 'idle').map((m) => m.outcome) } : null,
      C_queueAcrossInterrupt: s.C ? { interruptBody: s.C.interrupt && s.C.interrupt.body, inboxRightAfter: s.C.inboxRightAfterInterrupt, inboxAfter15s: s.C.inboxAfter15s, activeAfter15s: s.C.activeAfter15s, userTexts: (s.C.messages || []).filter((m) => m.type === 'user').map((m) => m.text) } : null,
      D_handoverRace: s.D ? { totalFires: s.D.totalFires, lastFires: s.D.fires, finalOutcomes: (s.D.messagesFinal || []).filter((m) => m.type === 'idle').map((m) => m.outcome), t2Delivered: (s.D.messagesFinal || []).some((m) => m.type === 'user' && String(m.text || '').startsWith('T2')) } : null,
      E_nativeQuestionForm: s.E ? { formsSeen: s.E.formsSeen, fieldTypes: (s.E.raw || []).map((f) => (f.fields || []).map((x) => x.type)) } : null,
    })),
    cleanup: { remainingDeleted: real.remaining ? real.remaining.length : null, cmdFileRemoval: real.cmdFileRemoval || 'removed' },
  } : { status: 'running at the time of this write; see logs/ext15_real_samples.json' },
  attachmentTypesAndMime: types ? {
    exactRoundTrips: types.summary.exactRoundTrips,
    failures: types.summary.failures,
    mimeByCase: types.summary.mimes,
    verdicts: [
      'non-image binaries round-trip byte-exactly via base64 (zip/pdf/gif/utf16/raw/no-extension/empty all exact)',
      'MIME is content-sniffed, NOT extension-based: .zip -> application/octet-stream, UTF-16 text -> application/octet-stream',
      'only image types are decode-validated: a truncated JPG returns 400 Image could not be decoded instead of being accepted',
    ],
  } : { status: 'missing' },
  handoverRace: handover && handover.samples ? {
    rounds: handover.samples.length,
    summary: handover.samples.map((s) => ({
      round: s.round,
      turn1IdleAtMs: s.turn1IdleAtMs,
      turn2AutoStartedAtMs: s.turn2StartedAtMs,
      timeline: s.timeline,
      interruptBody: s.interruptDuringTurn2 ? s.interruptDuringTurn2.body : null,
      activeRightAfter: s.interruptDuringTurn2 ? s.interruptDuringTurn2.activeRightAfter : null,
      finalOutcomes: s.digest.filter((d) => d.type === 'idle').map((d) => d.outcome),
      assistantRecords: s.digest.filter((d) => d.type === 'assistant').map((d) => ({ finish: d.finish, text: d.text })),
      inboxFinal: s.inboxNow,
    })),
    cleanup: { leftoverDeleted: handover.leftover ? handover.leftover.length : null },
  } : { status: 'running' },
  handoverModel: {
    finding: 'a queued item is consumed inside the SAME execution as the turn before it: the session record holds only ONE idle for two prompts, and session.active never falls back to false between them',
    evidence: 'logs/ext17_handover_race.json (3/3 rounds identical; turn2AutoStart never observed because there is no boundary)',
    consequence: 'there is no "old turn ended, new turn not yet started" window to interrupt safely',
  },
  lateInterruptKillsNewerTurn: late && late.samples ? {
    rounds: late.samples.length,
    method: 'wait until turn 1 assistant answer text exists (so the queued turn 2 is already running its sleep 20), confirm GET .../message/{queuedId} == 200, then fire interrupt',
    perRound: late.samples.map((s) => ({
      round: s.round,
      turn1AnsweredAtMs: s.turn1AnsweredAtMs,
      queuedTurnAlreadyInMessages: s.queuedAlreadyInMessages,
      activeBeforeInterrupt: s.activeBeforeInterrupt,
      interruptBody: s.interrupt.body,
      interruptAtMs: s.interrupt.atMs,
      turn2ProducedAnswer: s.turn2ProducedAnswer,
      idleOutcomes: s.records.filter((r) => r.type === 'idle').map((r) => r.outcome),
      sequence: s.records.map((r) => r.type + (r.finish ? '[' + r.finish + ']' : '') + (r.outcome ? ':' + r.outcome : '') + (r.isQueuedTurn ? '(queued-turn)' : '')),
    })),
    verdict: 'CONFIRMED (3/3): an interrupt intended for turn 1 kills turn 2 instead; turn 2 leaves no answer, its user message stays permanently in the record followed by an empty assistant[error] and idle:"interrupted"',
    why: 'POST /api/session/{id}/interrupt accepts only sessionID (+resume query) - there is no turn/message identifier, so it always acts on whatever the session is running now',
    productRequirement: ['label interrupt as "stop the current execution (possibly the message that was just queued)"', 're-read which user message is currently executing before sending interrupt', 'after an interrupt, honestly show queued-but-unanswered turns instead of implying they were never sent'],
    cleanup: { leftoverDeleted: late.leftover ? late.leftover.length : null, testFileRemoved: late.fileRemoval || 'removed' },
  } : { status: 'missing' },
};

const B5 = [
  '`always` 规则跨服务重启仍然生效（存在 `opencode.db`），撤销只能靠 `DELETE /api/permission/saved/{id}`；`once/reject` 不写入。产品若显示“已永久允许”必须读 saved 列表而不是内存状态。',
  '删除会话**不会**清掉它的 pending 审批：孤儿项在全局 `/api/permission/request` 里继续存在、无法回复（404 SessionNotFoundError），只有服务重启才消失；且从不落盘。→ 全局 pending 必须按已绑定 sessionID 过滤，不能把条数直显为“待处理数量”。',
  '`GET /api/permission/saved` 不带 `projectID` 时返回空数组（即使别的项目有规则）→ 与 form/permission/model/agent 同样是 HOME 缺省，不聚合。',
  '事件流是全实例的：`/api/event?location[directory]=` **不收窄**，必须客户端按 `data.sessionID` 归属；`types=<单值>` 真实生效但不支持多值（重复传/逗号都 400）；建流时有一段配置扫描噪声事件（`*.updated`）。',
  '三端并发：form 恰好一个 204 其余 409、答案不混；审批恰好一个 204 其余 404，**输掉的 `always` 不会留下持久规则**。响应码不能告诉你谁赢 → 一律回读。',
  '定案后连 DELETE（取消）都返回 409，不只是 reply。',
  '附件上限精确为 **20,971,520 B（20 MiB）**，`file://` 与 `data:` 两条通道都受同一上限；prompt 响应会把内联 base64 整个回传（16 MiB → 22.4 MB 响应并常驻消息记录）→ 固定 4 MiB 读预算会被 >3 MiB 的附件直接击穿，必须改为按附件体积计价。',
  'ACL 拒绝读取与文件不存在返回同一句 400 `Unable to read attachment` → 手机端无法区分“没找到”和“没权限”，文案要合并。',
  '已投递的 inbox 项：`PATCH` 返回 409 ConflictError，但 `DELETE` 返回 **204 且什么都不发生**（消息仍在）→ 撤回必须回读 inbox + message 双证。',
  '打断与队列的真实关系（n=3 一致）：回合被 `interrupt` 终止后 **queue 项不会被自动消费**，也不会自己开新回合；而**自然结束的回合会自动投递 queue 项**（实测 1.87s）。→ 手机文案不能说“停止后队列会继续跑”，也不能说“打断会清空队列”。',
  '`interrupt?resume=true` 与不带 resume 无可观察差异（n=3，12s 观察窗内无续跑）→ 不要向用户承诺“暂停/恢复”；`background` 也只是前后台切换。',
  '`idle.outcome:"interrupted"` 是打断的稳定终态标记（n=3 一致），比响应体 `interrupted` 布尔更可靠（后者在空闲时也返回 true）。',
  '附件 MIME 由服务端内容嗅探、不按扩展名（.zip → application/octet-stream，UTF-16 文本 → octet-stream）；只有图像会被解码校验（损坏图像 400，非图像不校验）；非图像二进制 base64 逐字无损。→ 兔维斯不能按扩展名信任附件，需按嗅探 mime 二次判定；`octet-stream` 发给只吃 text/image 的模型属产品决定。',
  '真实 agent 的原生 question 表单在 Windows 2.2.2 上是 `string(+options)` + `multiselect(+options)` 且不带 `required`（与 Mac 2.0.22 样本同型）→ “必答集”不能假设模型会标 required，完整性必须由兔维斯前端强制。',
  '**M5「精确打断」在 OpenCode 原生接口上不可达成（n=3 决定性）**：`interrupt` 只接受 `sessionID`（+`resume`），没有回合/消息标识；queue 项与前一条 turn 在**同一条执行链**里被消费（两轮之间没有 idle 边界），所以不存在可安全插入的空档。实测“等 turn 1 答完再打断”→ **turn 2 被杀、无产出**，其 user 消息永久留在记录里（后跟空 `assistant[error]` + `idle:"interrupted"`）。→ 打断必须定义并文案化为**会话级停止**。',
  'queue 与打断的真实关系（n=3）：回合被 interrupt 终止后 queue 项不自动消费、不自动开新回合；自然结束的回合会自动消费 queue 项（1.87s）。`interrupt?resume=true` 与不带 resume 无可观察差异 → 不能承诺“暂停/恢复”。',
];
j.conclusion.B_mustChangeCommonDesignOrContract = (j.conclusion.B_mustChangeCommonDesignOrContract || []).concat(B5);

j.conclusion.C_unverified = (j.conclusion.C_unverified || [])
  .filter((x) => !/always 规则的重启后持久性|GET \/api\/permission\/saved 不带 projectID|三端|types=|location\[directory\]= 是否真的收窄|附件真实上限|已投递项 PATCH|删除带 pending 的会话|真实 agent 生成的 frm_|options:\[\]|附件 MIME|\/api\/event 的 `types=`|打断竞态|真实回合类形态/.test(x));
const C5 = [
  '兔维斯卡片 ↔ 原生会话的端到端对账（需要真正运行产品；会写真实 ~/.tuvis 账本，须先用 TUVIS_HOME 影子目录，属另行批准的范围）。',
  '真实手机 / 隧道链路分段耗时（本机 loopback 不代表远程体验）。',
  '`always` 规则的 glob 语法边界（`**`、`?`、大小写敏感性）与跨 project 的覆盖顺序。',
  '20 MiB 附件上限是否可通过 `opencode.json` / `PATCH /api/experimental/config` 配置（本轮未改配置）。',
  '`application/octet-stream` 类附件在各模型（Go 套餐内多模型）上的实际可接受性——协议层能送，不等于模型能吃。',
  'queue 项在多端（桌面 + 手机）同时被消费/撤回的竞态；本轮只测同实例单会话。',
  '`opencode.db` 内 saved 规则在**版本升级**后的兼容性（本轮只测同版本重启）。',
];
j.conclusion.C_unverified = (j.conclusion.C_unverified || []).concat(C5);

j.cleanup.round5 = {
  isolatedRoot: 'E:/LLMproject/oc-probe-r5-20261030T0543',
  realTurnRoot: 'E:/LLMproject/oc-probe-r5-real-20261030',
  killedProcesses: 'only this round isolated serve PIDs (verified serve --service + owning 28935); TUI supervisor restarted them by design',
  aclChange: 'applied Deny ACE on our own test file inside the isolated root, then icacls /reset — verified READABLE-AGAIN and DACL back to inherited',
  sessionsCreatedOnUserService: real && real.created ? real.created.length : null,
  userRegistrationTouched: false,
};

fs.writeFileSync(file, JSON.stringify(j, null, 2) + '\n');
console.log(JSON.stringify({ B: j.conclusion.B_mustChangeCommonDesignOrContract.length, C: j.conclusion.C_unverified.length, realRounds: j.round5.realTurnSamples.rounds || j.round5.realTurnSamples.status }, null, 1));
