// Builds the minimal sanitised evidence bundle for the closeout round.
// Everything here is DERIVED from the existing five-round logs plus this round's two
// experiments; no new traffic is generated, no credential is read or copied, and base64
// attachment content is never included (only lengths / key paths, as recorded upstream).
const fs = require('fs');
const path = require('path');
const crypto = require('crypto');

const dir = process.argv[2];
const bundle = path.join(dir, 'bundle');
const sha = (b) => crypto.createHash('sha256').update(b).digest('hex');
const load = (rel) => { try { return JSON.parse(fs.readFileSync(path.join(dir, rel), 'utf8')); } catch (e) { return { __missing: rel, reason: String(e.code || e.message) }; } };
const results = load('results.json');

fs.mkdirSync(path.join(bundle, 'scripts'), { recursive: true });
const written = [];
function put(name, obj, purpose) {
  const body = typeof obj === 'string' ? obj : JSON.stringify(obj, null, 2);
  fs.writeFileSync(path.join(bundle, name), body);
  written.push({ file: name, bytes: Buffer.byteLength(body), purpose });
}

const META = {
  generatedAt: new Date().toISOString(),
  task: 'OpenCode Windows 原生接口证据收口与最小补证',
  runId: results.runId,
  probeVersionsTested: ['2.2.0 (round 1)', '2.2.2 (rounds 2-6)'],
  versionVerifiedLiveOn: '2026-10-31 /api/info version=2.2.2 (user service pid 2188, read-only)',
  contains: 'no passwords, no raw service.json, no user session content; attachment base64 is represented by lengths/key paths only',
  sampleSizeConvention: 'each claim carries the round, the number of samples and the exact evidence file',
};

// ---------- 1. results + contracts ----------
put('01-results.json', results, '结构化事实总表（五轮 + 第六轮补证前状态）');
put('02-openapi-2.2.0.json', fs.readFileSync(path.join(dir, 'openapi.json'), 'utf8'), '第一轮实际 OpenAPI（2.2.0，带认证取回）');
put('03-openapi-2.2.2.json', fs.readFileSync(path.join(dir, 'openapi_2.2.2.json'), 'utf8'), '固定 2.2.2 实际 OpenAPI（134 paths）');
const subset = load('contract_subset.json');
const contractsText = fs.readFileSync(path.join(dir, 'new_contracts.txt'), 'utf8') + '\n\n' + fs.readFileSync(path.join(dir, 'new_contracts2.txt'), 'utf8');
put('04-schema-subset.json', { description: '首批消费子集（24 操作 / 65 schema）+ 2.2.2 相对 Mac 2.0.22 新增或改动的 schema 原文', subset, rawSchemaText: contractsText }, '相关 schema');

// ---------- 2. message pagination: request / response / termination ----------
const a = load('logs/ext6a_cursor.json'), b = load('logs/ext6b_paging.json'), c = load('logs/ext8c_scalar_cursor.json'), d = load('logs/ext8d_big_history.json');
put('05-pagination.json', {
  version: '2.2.2', evidence: ['logs/ext6a_cursor.json', 'logs/ext6b_paging.json', 'logs/ext8c_scalar_cursor.json', 'logs/ext8d_big_history.json', 'logs/ext6_cursor_sse.json'], samples: '20-message session walked in 7 pages; 260-message session walked in 2 pages (limit=200) and 52 pages (limit=5); concurrent writes during paging 261/261',
  workingRequest: {
    first: 'GET /api/session/{sessionID}/message?limit=200&order=asc',
    next: 'GET /api/session/{sessionID}/message?limit=200&cursor=<data.cursor.next>  // 标量参数，且不得再带 order',
    note: 'order 只能出现在首页请求；后续页靠 token 内嵌的 order/direction',
  },
  responseEnvelope: { keys: ['data', 'cursor'], cursorShape: { previous: 'base64url({id,order,direction})', next: 'base64url({id,order,direction})' }, decodedExample: a.firstPage ? a.firstPage.cursor : null, listElementShapes: 'user 消息有两种形态：顶层 text/files/agents，或 payload.text/files（解析必须两者兼容）' },
  termination: { rule: '以 data.length === 0 判停；空页仍会返回 cursor，所以不能靠 cursor 缺失判停', progressGuard: '若相邻两页的 ids/first 完全相同则视为无进展并停止（deepObject 误用时的表现）' },
  observed: {
    limitBounds: b.limitBounds || d.caps, orderVariants: b.orderVariants, typesFilterIneffective: b.typeFilter,
    scalarWalkCoverage: (c.scalarWalks || []).map((w) => ({ form: w.label, unique: w.unique, coverage: `${w.coverage}/${w.of}` })),
    bigHistory: d.caps ? { expected: d.messagesExpected, scalar200: d.scalarWalk.unique, small5: d.smallWalk.unique, duringWrite: d.writeDuringWalk && d.writeDuringWalk.unique } : null,
    invalidCursorSilentlyAccepted: c.combos ? c.combos.find((x) => x.name === 'cursor only') : null,
    deepObjectIgnored: (b.walks || []).map((w) => ({ strategy: w.name, unique: w.unique, coverage: `${w.coverageOfAll}/${(b.groundTruth || {}).total}` })),
    cursorWithOrder: c.combos ? c.combos.filter((x) => /order/.test(x.name)) : null,
  },
  designImpact: '设计 §6「断线后以 cursor 重读补齐」可实现，但必须用标量 cursor、不带 order、空页判停、limit<=200、并防无进展；cursor[...] deepObject 与 types= 是假成功陷阱',
}, '消息分页的请求、响应和终止条件');

// ---------- 3. attachments: URI forms, native reply shape, sizes ----------
const e14 = load('logs/ext14_attach_limits.json'), e16 = load('logs/ext16_attach_types.json'), e19 = load('logs/ext19_multi_attach.json'), e20 = load('logs/ext20_reply_shape.json'), att4 = load('logs/ext4_attach_events.json');
const steps = {}; for (const s of (e14.steps || [])) steps[s.name] = s;
put('06-attachments.json', {
  version: '2.2.2', evidence: ['logs/ext4_attach_events.json', 'logs/ext6_cursor_sse.json', 'logs/ext14_attach_limits.json', 'logs/ext16_attach_types.json', 'logs/ext19_multi_attach.json', 'logs/ext20_reply_shape.json'],
  samples: 'size ladder 8/16/24/48 MiB；multi-file 2x8MiB、10x2MiB、mixed over-limit、same file twice、50 small files；MIME/round-trip 9 fixtures；shape probe 3 read paths',
  limitBytes: 20971520,
  limitIsPerFileNotPerRequest: {
    twoFiles8MiB: steps['two-8MiB'] || (e19.cases || []).find((x) => x.name === 'two-8MiB'),
    tenFiles2MiB: (e19.cases || []).find((x) => x.name === 'ten-2MiB'),
    mixedOverLimit: (e19.cases || []).find((x) => x.name === 'mixed-oversize'),
    conclusion: '每个文件 20,971,520 B 上限；请求内文件总数与总量未见上限；混入一个超限文件时整个请求 400 且不产生消息（无部分生效）',
  },
  uriForms: {
    accepted: ['file:///<drive>:/path', 'file://<drive>:/path', 'file://localhost/<drive>:/path', 'percent-encoded and raw CJK+space names', 'data:<mime>;base64,... (text/plain 与 image/png)'],
    rejected: ['裸 Windows 路径 / 正斜杠裸路径 → 400 Unsupported attachment URI', 'UNC percent 形式 → 400 Invalid file URI', 'https:// → 400 Unsupported attachment URI', '不存在 → 400 Unable to read attachment', '损坏图像 → 400 Image could not be decoded', 'ACL 拒绝 → 400 Unable to read attachment（与不存在同句）'],
    directoryAccepted: 'file:/// 指向目录 → 200，服务端把目录清单当文本读入并内联（必须客户端 isFile 校验）',
  },
  nativeReplyShape: e20.cases || null,
  sizes: {
    inlineFactor: 'base64 ≈ 原始字节 ×1.33（16 MiB → 22,369,624 字符）',
    responseBytesByCase: (e19.cases || []).map((x) => ({ case: x.name, files: x.fileCount, rawTotalMiB: +(x.totalRawBytes / 1048576).toFixed(1), promptResponseBytes: x.responseBytes, status: x.status })),
    pageReadCostAfterOneBigAttachment: e19.readBack ? { messages: e19.readBack.messageCount, pageBytes: e19.readBack.responseBytes } : null,
    note: '附件 base64 常驻消息记录：单条 16 MiB 附件的消息会让一次分页读取达到 ~22.4 MB',
  },
  mimeDetection: { contentSniffedNotByExtension: true, byCase: (e16.summary || {}).mimes, exactByteRoundTrips: (e16.summary || {}).exactRoundTrips, failures: (e16.summary || {}).failures },
  openapiMismatch: 'OpenAPI 的 Prompt.FileAttachment 要求 data/mime/source，运行期只收 {uri} 或 data:；两者不可混用（第四轮已证）',
  designImpact: '设计 §7.1 的“服务端读本地 uri”成立但不完整：data: 通道也可用（手机端无需先落盘）；预算必须按 Σ(base64) 计，且 4 MiB 整响应上限与 20 MiB 单文件上限不可并存',
}, '附件 URI、原生回包形状与体积');

// ---------- 4. restart: identity, credential, pending ----------
const w3 = load('logs/w3_restart.json'), rs = load('logs/restart_samples.json'), e12 = load('logs/ext12_restart_persistence.json'), e13 = load('logs/ext13_persistence.json');
put('07-restart.json', {
  version: '2.2.2 (fixed) ', evidence: ['logs/w3_restart.json', 'logs/restart_samples.json', 'logs/ext12_restart_persistence.json', 'logs/ext13_persistence.json', 'results.json#restart'],
  samples: '同版本重启 5 次取样（第二轮 3 次 + 第四轮 1 次 + 第五轮 1 次）',
  identity: { portSame: true, serviceIdChanges: true, pidChanges: true, credentialRotates: false, oldCredentialStillWorks: true, basis: 'state service.json 的 id/pid 变化 + /api/info.pid 对齐 + 密码 sha256 前 12 位比较（不记录密码本身）' },
  beforeAfter: {
    round2Samples: rs.samples || rs.records || rs,
    round5ControlledBefore: { stateFileMtimeBefore: e13.stateFileMtimeBefore, globalBaselinePendingAtDirA: e13.globalBaselineCount, savedRuleAfterAlways: e13.savedBeforeRestart, pendingGlobalBeforeRestart: e13.pendingGlobalBeforeRestart, orphanCreated: e13.orphanCreated, ruleFilesBefore: e13.filesHoldingRuleBefore, orphanFilesBefore: e13.filesHoldingOrphanBefore },
    round5ControlledAfter: e13.afterRestart,
    oldPasswordProbeStatusOnNewGeneration: e13.oldPasswordStillWorksAfterRestart,
  },
  survival: {
    messagesAndSessions: '保留（会话与消息记录跨代际可读）',
    savedPermissionRules: '保留（存于 opencode.db；重启后同资源仍 effect=allow）',
    pendingPermissions: '不保留（重启后全局 pending 归零）',
    pendingForms: '不保留（第二轮：pending/answered/cancelled form 重启后全部 404）',
    orphanPending: '删除会话不会清掉 pending；只有重启会清；孤儿项不可回复（404 SessionNotFoundError）',
  },
  evidenceDetail: { round4FirstSampleAfterRestart: e12.after || null, round4IdentityChanged: e12.after ? e12.after.identityChanged : null, round5Verdict: e13.verdict || null, round5Cleanup: { rulesDeleted: e13.cleanup, savedFinal: e13.savedFinal, sessionsDeleted: e13.sessionsDeleted, pendingGlobalFinal: e13.pendingGlobalFinal } },
  designImpact: '设计 §3.1「重启出现新密码」在 Windows 2.2.2 不成立；跨代际判定只能用 service id/PID/启动事实。空 pending/404 在新代际不构成“动作成功或未执行”的证明',
}, '服务重启前后身份、凭据是否变化、pending 是否保留');

// ---------- 5. form / permission: sessionID, location, terminal states ----------
const f1 = load('logs/ext1_forms.json'), f1b = load('logs/ext1b_forms.json'), p2 = load('logs/ext2_permission.json'), p2b = load('logs/ext2b_permission.json'), g11 = load('logs/ext11_gaps.json'), p0 = load('logs/p0_full.json'), pend = load('logs/pending_probe.json');
put('08-form-permission.json', {
  version: '2.2.2', evidence: ['logs/ext1_forms.json', 'logs/ext1b_forms.json', 'logs/ext2_permission.json', 'logs/ext2b_permission.json', 'logs/ext11_gaps.json', 'logs/p0_full.json', 'logs/pending_probe.json', 'logs/go_real_permission.json'],
  samples: '表单 62 例（第四轮）；审批生命周期 35 步（第四轮）+ 无模型对照（第五轮）+ 三端并发（第五轮）+ 真实工具 once/reject/always（第三、四轮，n=1/n=3）',
  sessionScoping: {
    sessionScopedEndpointsAlwaysReturnOnlyThatSession: true,
    locationScopedRequiresDeepObject: "GET /api/form?location[directory]=<canonical path>；裸 location= → 400 Expected object",
    globalDefaultsToHome: '不带 location 的 /api/form、/api/permission/request、/api/agent、/api/model、/api/provider、/api/location 默认 HOME；实测同窗 0 条 vs 显式 location 28 条',
    savedRulesNeedProjectId: 'GET /api/permission/saved 不带 projectID 返回空数组，即使两个 project 各有规则',
    orphanPendingStillCounts: '会话删除后其 pending 仍出现在全局列表（第五轮 0→1→删除→仍 1）',
  },
  formTerminalStates: { states: ['pending', 'answered{answer}', 'cancelled{message}'], rules: ['重复 reply → 409 FormAlreadySettledError', '定案后 DELETE → 409（取消只在 pending 期间有效）', '违规答案 → 400 且 state 仍 pending（无部分生效）', '三端并发 → 恰好一个 204，其余 409，答案不混', 'cancel 与 reply 竞速 → 先到者定案，后者 409'] },
  permissionTerminalStates: { reply: ['once', 'always', 'reject'], rules: ['reply → 204', '二次 reply 同请求 → 404 PermissionNotFoundError（与 form 的 409 不同）', '未知 requestID / 已删会话 → 404', '非法 decision → 400 Expected Permission.Reply', '三端并发（once/always/reject 混发）→ [204,404,404]，输掉的 always 不写持久规则'] },
  alwaysScope: { savesPatternFrom: 'save[]，不是 resources[0]', projectScoped: true, globMatching: true, realTurnProof: 'resources:["cat go-probe-always.txt"] + save:["cat *"] → always 后 cat OTHER.txt 直接 allow', rollback: 'PATCH/DELETE /api/permission/saved/{id}', persistence: '跨重启保留（见 07-restart.json）' },
  fieldContract: { types: ['string', 'number', 'integer', 'boolean', 'multiselect', 'external'], enforced: (f1.cases || []).length + (f1b.cases || []).length + ' 个用例', rulesSummary: 'required 缺答/类型/范围/长度/pattern/选项成员/minItems/maxItems 全部服务端强制；date-time 不校验；default 不回填；options:[] + required 是不可定案表单；external 用布尔 true 作答；when 只能引用更早字段且多条件为 AND、neq 在缺省时 fail-closed', errorMessages: Array.from(new Set((f1.cases || []).map((x) => x.replyBody && x.replyBody.message).filter(Boolean))) },
  pendingCreationWithoutModel: 'POST /api/session/{id}/permission 在会话规则命中 ask 时直接创建 pending（2ms），使审批取证无需模型回合',
  samplesDetail: { formCases: (f1.cases || []).length, formFollowups: (f1b.cases || []).length, permissionSteps: (p2.steps || []).length + (p2b.steps || []).length, concurrency: (g11.sections || {}).concurrentFormReply && (g11.sections || {}).concurrentPermissionReply },
}, 'form/permission 的 sessionID、location 及终态');

// ---------- 6. remaining topics kept from results.json ----------
put('09-other-facts.json', {
  source: 'results.json#round4, #round5, #events, #inboxQueue, #shell, #locationAndPathSemantics, #service, #isolation',
  isolation: results.isolation, service: results.service, events: results.events, inboxQueue: results.inboxQueue,
  shellAndToolActions: results.shell, pathSemantics: results.locationAndPathSemantics,
  round4: results.round4 && { forms: results.round4.forms && '见 08', permissions: results.round4.permissions, syntheticInboxAndControl: results.round4.syntheticInboxAndControl, pagination: results.round4.pagination, events: results.round4.events, startupForms: results.round4.startupForms, miscNewFacts: results.round4.miscNewFacts },
  round5: results.round5 && { alwaysPersistenceAcrossRestart: results.round5.alwaysPersistenceAcrossRestart, orphanPendingOnSessionDelete: results.round5.orphanPendingOnSessionDelete, savedScopeWithoutProjectId: results.round5.savedScopeWithoutProjectId, eventStreamScope: results.round5.eventStreamScope, concurrency: results.round5.concurrency, attachmentLimits: results.round5.attachmentLimits, realTurnSamples: results.round5.realTurnSamples, handoverModel: results.round5.handoverModel, lateInterruptKillsNewerTurn: results.round5.lateInterruptKillsNewerTurn },
  round6: { multiFileAttachments: '见 06-attachments.json', replyShape: '见 06-attachments.json#nativeReplyShape' },
}, '其余事实（隔离、认证、事件流、队列、shell action、路径语义、控制与运行观测）');

// ---------- 7. scripts ----------
const scriptNames = [
  'api.cjs', 'check_reg.cjs', 'launch_ext.ps1', 'start_server.ps1', 'ext9_serve_mode.ps1', 'summarize.cjs',
  'ext1_forms.cjs', 'ext1b_forms.cjs', 'ext2_permission.cjs', 'ext2b_permission.cjs', 'ext3_synthetic_inbox.cjs',
  'ext4_attach_events.cjs', 'ext5_misc.cjs', 'ext6_cursor_sse.cjs', 'ext6a_cursor.cjs', 'ext6b_paging.cjs',
  'ext7_real_turn.cjs', 'ext8b_paging_log.cjs', 'ext8c_scalar_cursor.cjs', 'ext8d_big_history.cjs',
  'ext10_events.cjs', 'ext11_gaps.cjs', 'ext12_restart_persistence.cjs', 'ext13_persistence.cjs',
  'ext14_attach_limits.cjs', 'ext15_real_samples.cjs', 'ext16_attach_types.cjs', 'ext17_handover_race.cjs',
  'ext18_late_interrupt.cjs', 'ext19_multi_attach.cjs', 'ext20_reply_shape.cjs',
  'sanitize_round4.cjs', 'scan_bundle_sensitive.cjs', 'normalize_encoding.cjs', 'repair_round4.cjs', 'verify_round4.cjs',
  'annotate_stale.cjs', 'add_round4_results.cjs', 'add_round5_results.cjs', 'add_round6.cjs',
  'build_bundle.cjs', 'finalize_bundle.cjs', 'cleanup4_fs.cjs', 'cleanup4.ps1', 'cleanup4b.ps1', 'cleanup5.ps1',
];
const copied = []; const missingScripts = []; const seenScript = new Set();
for (const n of scriptNames) {
  if (seenScript.has(n)) continue;
  seenScript.add(n);
  try { fs.writeFileSync(path.join(bundle, 'scripts', n), fs.readFileSync(path.join(dir, 'probes', n))); copied.push(n); }
  catch (e) { missingScripts.push({ file: n, reason: String(e.code) }); }
}
put('10-scripts-README.md', `# 复现脚本说明

已复制 ${copied.length} 个脚本到 \`scripts/\`。它们是**独立脚本**，不依赖任何产品仓库。

复现前提与纪律（必须照做，否则会碰到共享二进制与用户服务）：

1. 用 \`launch_ext.ps1\` 起隔离实例：显式传 \`-Root/-Proj/-LogDir/-Port\`，脚本会设置 \`XDG_CONFIG_HOME/XDG_DATA_HOME/XDG_STATE_HOME/XDG_CACHE_HOME/TEMP/TMP\` 与 \`OPENCODE_DISABLE_AUTOUPDATE=1\`，并先跑 \`opencode debug paths\` 证明目录隔离、再 \`opencode service set port\` 改到空闲端口（只写隔离 config 目录）。
2. 认证串只在进程内从隔离 \`<root>/xdg-state/opencode/service.json\` 现读，**不打印、不进命令行、不复制原文**；\`api.cjs\`/\`check_reg.cjs\` 只输出长度或 sha256 前缀。
3. 只操作脚本自己新建的会话；收尾用 \`cleanup5.ps1\`（双重校验：命令行含 \`serve --service\` 且持有测试端口）再 \`cleanup4_fs.cjs\` 删测试根。
4. 不重跑已有充分实验（迟到打断、always 授权范围、游标协议、字段矩阵）。
5. 需要真实模型的实验（打断、queue 跨回合、mode 映射）不在本包脚本范围内重跑，证据见 \`09-other-facts.json\`。

主要脚本 → 主题对应：\`ext6a/ext6b/ext8c/ext8d\` 分页；\`ext4/ext14/ext16/ext19/ext20\` 附件；\`ext12/ext13\` 重启；\`ext1/ext1b/ext2/ext2b/ext11\` 表单与审批。
`, '复现脚本说明与纪律');

// ---------- manifest ----------
const manifest = {
  meta: META,
  files: written.map((w) => ({ ...w, sha256: sha(fs.readFileSync(path.join(bundle, w.file))) })),
  scripts: copied.length,
  scriptNames: [...new Set(copied)],
  excluded: ['任何 service.json 原文', '密码/Authorization 头', '用户真实会话标题/目录（ext7_preflight 已脱敏且未入包）', '附件 base64 内容（只留长度与键路径）'],
  sanitizationProof: load('logs/sanitize_round5.json'),
  note: '本包由已有五轮材料 + 第六轮两项补证（多附件预算、回包形状）派生；未重复消耗真实模型回合',
  macHandoff: '未完成且应由 Mac 侧执行的项集中在收口报告 §9：windows-closeout-20261031.md#9-交回-mac-侧的执行清单本轮未完成部分的归属建议（契约离线回放 A1-A5、疑版本差异复跑 B1-B4、真实产品验收、需用户裁决项、协议级未做项）',
};
put('00-MANIFEST.json', manifest, '包清单：每项作用 + sha256 + 脱敏证明');

console.log(JSON.stringify({ bundle, entries: manifest.files.length, scripts: copied.length, totalBytes: manifest.files.reduce((a2, f) => a2 + f.bytes, 0) }, null, 1));
