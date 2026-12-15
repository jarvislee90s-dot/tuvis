// Adds the round-4 (extension items) facts to results.json without rewriting earlier rounds.
const fs = require('fs');
const path = require('path');

const dir = process.argv[2];
const file = path.join(dir, 'results.json');
const j = JSON.parse(fs.readFileSync(file, 'utf8'));

j.round4 = {
  completedAt: '2026-10-30T13:26:00+08:00',
  trigger: '用户要求“剩余扩展项也测一下”',
  channels: {
    noModel: {
      root: 'E:/LLMproject/oc-probe-ext-20261030T0449',
      port: 28933,
      servicePid: 23244,
      version: '2.2.2',
      autoupdateDisabled: true,
      isolationVerifiedBy: 'opencode debug paths（data/config/state/cache/tmp/db 全在测试根内；home 仍是真实用户目录）',
      keyEnabler: 'POST /api/session/{id}/permission 在会话规则命中 ask 时直接创建 pending（2ms），因此审批/权限规则/saved 生命周期不需要模型回合',
    },
    realTurn: {
      service: { tuiPid: 15476, servicePid: 41996, port: 28894, version: '2.2.2' },
      project: 'E:/LLMproject/oc-probe-ext7-20261030',
      model: { id: 'deepseek-v4.1-flash', providerID: 'opencode-go', variant: 'max' },
      sessionsCreated: 6,
      sessionsDeleted: 6,
      sampleSize: 1,
      sampleSizeNote: '真实回合类结论每条只取 1 个样本（成本高，用户已授权付费套餐）；形态已证实，稳定性未证，不作为验收依据',
    },
  },
  forms: {
    evidence: ['logs/ext1_forms.json', 'logs/ext1b_forms.json'],
    cases: 62,
    partialEffect: '所有违规一律 400 FormInvalidAnswerError 且 state 保持 pending（无部分生效）；修正后整组重交 204',
    enforced: {
      string: ['format:email', 'format:uri', 'format:date', 'minLength', 'maxLength', 'pattern', 'options+custom:false'],
      number: ['type 必须是数字', 'minimum', 'maximum'],
      integer: ['必须为整数'],
      boolean: ['必须为布尔', 'required 缺答'],
      multiselect: ['必须是字符串数组', 'minItems', 'maxItems', 'options 成员', 'custom:true 才允许自由文本'],
      all: ['required:true 缺字段', '未知 key', '答案值 null（schema 层）'],
    },
    errorMessages: [
      'Expected email|URI|date for form field: q0',
      'Form field is too short|too long: q0',
      'Form field does not match pattern: q0',
      'Invalid option for form field: q0',
      'Expected number|integer|boolean|string array for form field: q0',
      'Form field is too small|too large: q0',
      'Too many selections for form field: q0',
      'Missing required form field: q0',
      'Form field is not active: q9',
      'External form field must be acknowledged: q0',
    ],
    notEnforced: {
      'format:date-time': '2026-01-01 直接 204（date-time 不校验）',
      externalUrl: 'url 内容不校验（"not a url" 也能创建）',
      default: 'default 只是显示值，省略作答时 state.answer 不回填（{}）；default:false 也不满足 required:true',
      replyEnvelopeExtraFields: 'answer 之外的多余字段被忽略（204）',
    },
    schemaVsRuntime: [
      'Form.Value 允许字符串 "Infinity"/"-Infinity"/"NaN"，但运行期对 number 字段提交 "Infinity" → 400 Expected number',
      'external 字段的作答值形态（布尔 true）没有出现在 OpenAPI 里',
    ],
    when: {
      mustReferenceEarlierField: '引用后续字段或自身 → 创建 400 "Form field condition must reference an earlier field: q1 -> q2" → 适用集可按字段顺序确定性求值',
      multipleConditions: 'AND（一条不成立即不适用）',
      caseSensitive: true,
      typeAware: 'number 7 / boolean true 都能命中',
      neqWithAbsentGate: 'fail-closed：gate 缺省时 neq 判不成立，此时提交依赖字段 → 400 "Form field is not active"',
      hiddenDoesNotExemptRequired: true,
    },
    unanswerableShapes: [
      'options:[] + required:true：任何值 400 Invalid option，[] 又 400 Missing required → 表单永远无法定案（需要只读降级分支）',
      '空串 key 可创建可作答（{"":"v"}）→ 不能假设 key 非空',
    ],
    other: {
      duplicateKeys: '创建 400 "Duplicate form field key: q0"',
      wrongEnvelope: '把 answer 写成 answers → 400 InvalidRequestError "Missing key at [\\"answer\\"]" kind=Payload',
      deleteAfterSettled: '已定案后 DELETE → 409 FormAlreadySettledError（取消只在 pending 期间有效）',
      thirtyRequiredFields: '204，全部入库',
      longAnswer: '20000 字符 204',
      unicodeAndNewlines: '"中文\\n第二行\\r\\n🎉" 原样入库（Windows 未归一 CRLF）',
      externalField: '可作答：{"q0":true} → 204；字符串/数组/对象 → 400；与必答题同组时 {q1:"x",q0:true} → 204',
      globalScope: 'GET /api/form 不带 location → 0 条；带 location[directory] → 28 条；会话级 → 3 条（HOME 缺省在 2.2.2 复现）',
    },
  },
  permissions: {
    evidence: ['logs/ext2_permission.json', 'logs/ext2b_permission.json', 'logs/ext7_real_turn.json'],
    pendingWithoutModel: 'POST /api/session/{id}/permission {action,resources,save} 在会话规则命中 ask 时 → 200 {id,effect:"ask"} 并出现在 GET .../permission；once/always/reject 与 saved 全部可无模型取证',
    alwaysLifecycle: {
      reply: 'always → 204，pending 清空',
      savedList: 'GET /api/permission/saved?projectID=<id> → {id:"psv_*",projectID,action:"shell",resource:<save 模式>,time:{created,updated}}',
      autoAllowAfter: '之后同命令 → effect:"allow" 且**不产生 pending**',
      patch: 'PATCH /api/permission/saved/{id} → 200，resource 改变、time.updated 变化、id 保持',
      delete: 'DELETE /api/permission/saved/{id} → 204；之后回到 effect:"ask" → **always 可完整回滚**',
      persistence: 'once 与 reject 都不写持久规则；saved 规则不在任何 *permission* 文件中，位于 opencode.db',
    },
    criticalSafety: {
      savedRecordIsSavePattern: '保存的是 save[] 的模式串，不是 resources[0]',
      realTurnProof: '真实 shell 请求 resources:["cat go-probe-always.txt"] 但 save:["cat *"] → always 后 saved resource = "cat *"，随后 cat OTHER.txt（不相干命令）→ effect:"allow"',
      globMatching: 'save:["cat GLOB-B *"] 命中 "cat GLOB-B hello.txt"（allow），而不匹配的 "cat EXACT-A.txt" 仍 ask',
      scope: 'project 级（psv_*.projectID），不是会话级',
      uiConsequence: '手机展示“总是允许”时必须显示 save 模式本身并说明覆盖范围；这为“首批只放 once/reject”提供硬证据',
    },
    rulesetEvaluation: {
      sessionOverridesAgent: '会话 shell:*:ask 始终胜过 agent 的 *:allow',
      mostSpecificResourceWins: 'agent 内 cat ok.txt:allow 覆盖 shell:*:ask → allow；其他资源仍 ask',
      uncoveredActionDefaultsAllow: '只有 shell:*:ask 时 edit/read/webfetch/task **以及未知 action 名**都返回 allow → 设一条规则不等于收紧',
      agentIsThePermissionMode: 'GET /api/agent 每个 agent 自带 permissions（build 7 条含 read:*.env=ask 与 browser:deny、plan 9 条使 edit=deny、explore 18 条、subagent general 禁 question/subagent）',
      buildVsPlanRealEffect: '切 build↔plan 后 edit:a/file.ts 在 allow↔deny 之间翻转（会话规则未变）',
    },
    errorShapes: {
      secondReplySameRequest: '404 PermissionNotFoundError（**不是 409**；与“请求不存在/会话已删”同码）',
      invalidDecision: '400 InvalidRequestError "Expected Permission.Reply at [\\"decision\\"]"',
      missingDecision: '400 "Missing key at [\\"decision\\"]"',
      extraFields: '忽略（204）',
      unknownSession: '404 SessionNotFoundError',
      unknownMessage: '404 MessageNotFoundError（GET .../message/{messageID} 可用）',
      globalScope: 'GET /api/permission/request 不带 location → 0；带 location[directory] → 1',
      openApiFieldNames: 'command 端点字段是 name（不是 command）；compact 需要显式 {} body',
    },
    unresolved: '删除带 pending 的会话后该 pending 是否从全局列表消失：本轮全局同窗返回 2 条但那 2 条属于另一仍存在的会话，**两可，需专门对照**',
  },
  syntheticInboxAndControl: {
    evidence: ['logs/ext3_synthetic_inbox.json', 'logs/ext7_real_turn.json'],
    synthetic: {
      idleBehaviour: '200 返回完整消息记录（type:"synthetic"，delivery 缺省 "steer"）**并触发一个真实回合**（随后出现 assistant/idle）→ 不是零成本注释',
      idempotent: '自带 id 逐字回显；同 id 再提交不同文本 → 200 返回原始记录、不覆盖、不报错（消费后仍如此）',
      emptyText: 'text:"" → 200；缺 text → 400；未知会话 → 404',
      resumeTrue: '触发执行：session.active 变 running；该回合消费 inbox 中所有 steer 项、只留 queue 项',
    },
    inbox: {
      patchDelivery: 'PATCH .../inbox/{id} {delivery} → 204 且 delivery 真实翻转（queue↔steer）',
      patchInvalid: '400 "Expected Session.Inbox.Delivery"',
      patchUnknownId: '409 ConflictError "Pending input cannot change to queue: msg_*"',
      deleteUnknownId: '204（与 PATCH 的 409 不一致）',
      variants: 'Session.Inbox.Info 有 user/synthetic/compaction/move 四种',
    },
    control: {
      interruptWhileIdle: '200 {"interrupted":true} ← **空闲也返回 true**，不能当证据',
      interruptResumeWhileIdle: '200 {"interrupted":false}',
      backgroundWhileIdle: '204 空操作',
      moveSession: 'POST .../move {directory} → 204 且 location 真实改变；目录不存在 → 400 "Directory does not exist"',
      viewSession: 'POST .../view {idle:0} → 204 但 time.viewed 变成 0、无客户端身份 → 仍无法判定桌面前台会话',
      terminalRead: 'GET /api/experimental/session/{id}/terminal/read → 200 {"data":null}；.../terminal → {"data":[]} → 只读它自己控制的 pty，读不到用户 TUI 屏幕',
      command: 'POST .../command 需要 name 字段 → 400 "Missing key at [\\"name\\"]"',
      compact: '空 body → 400 "Expected object"',
      experimentalLog: '200 但 86 字节非 JSON 负载，内容不可用',
    },
    realTurnInterrupt: {
      sampleSize: 1,
      runningTool: '打断 sleep 20 的 shell 工具：200 {interrupted:true}/14ms；session.active 立刻空；assistant finish:"error" + idle outcome:"interrupted"；inbox 空',
      queueAcrossInterrupt: 'queue 项被打断后 12s 仍在 inbox，**不会自动开新回合**；消息列表只有第一条 user → 打断不清队列也不续跑队列',
      resumeParam: 'interrupt?resume=true 与不带 resume 终态完全相同（未见续跑）→ resume 语义仍未证',
      endRace: '短回合后每 ~150ms 连续 4 次打断：第 1 次（86ms）true，其后 3 次 false；终态 idle:"interrupted"、无 ALPHA 回答；下一次发送正常 → 本次观察未误杀下一回合',
    },
  },
  attachments: {
    evidence: ['logs/ext4_attach_events.json', 'logs/ext6_cursor_sse.json'],
    correctionsToEarlierRounds: [
      'data:<mime>;base64,… **可直接上送**（text/plain 与 image/png 都 200，source:{type:"inline"}）→ 手机端附件不必先落到桌面文件系统（修正第一轮“只有服务端读 uri”）',
      '合法 PNG 走 file:// 200（第一轮的失败是我的夹具不是合法 PNG，错误为 400 "Image could not be decoded"）',
      '**file:// 指向目录 → 200**，服务端把目录清单当文本读入并内联（解码可见文件名列表）→ 客户端必须 stat 校验 isFile，否则等于把目录结构交给模型',
    ],
    uriForms: {
      accepted: ['file:///E:/…', 'file://E:/…', 'file://localhost/E:/…', 'percent 编码与未编码的中文+空格文件名', 'data:text/plain;base64,…', 'data:image/png;base64,…'],
      rejected: ['裸 Windows 路径与正斜杠裸路径（400 Unsupported attachment URI）', 'https://（400 Unsupported attachment URI）', 'UNC file:///%5C%5C…（400 Invalid file URI）', '不存在的文件（400 Unable to read attachment）'],
    },
    sizeAndShape: {
      fourMiB: '200，213ms，全量 base64 内联',
      twelveMiB: '200，503ms，全量 base64 内联（**未见大小上限**）',
      emptyFilesArray: '200',
      filesWithoutText: '400 "Missing key at [\\"text\\"]" → 纯附件消息发不出去',
      emptyOrWhitespaceText: '200 → 服务端不要求非空正文（兔维斯自身校验仍必要）',
      consequence: '内联 base64 常驻消息记录，单条读取体积随附件增大 → 需计入读预算（Mac 计划的 4MiB 响应上限会被大附件击穿）',
    },
  },
  pagination: {
    evidence: ['logs/ext6a_cursor.json', 'logs/ext6b_paging.json', 'logs/ext8c_scalar_cursor.json', 'logs/ext8d_big_history.json', 'logs/ext8b_paging_log.json'],
    tokenShape: 'cursor 是对象 {previous,next}，每个值是 base64(JSON {id:<锚点消息 id>, order:"asc|desc", direction:"previous|next"})',
    workingProtocol: '标量 `?limit=N&cursor=<token>`，**不带 order**，以 data.length===0 判停（空页仍返回 token，不能靠 token 消失判停）',
    proof: [
      '20 条历史 / limit=3 → 7 页覆盖 20/20',
      '260 条历史 / limit=200 → 两页覆盖 260/260；limit=5 → 52 页 260/260',
      '翻页途中并发写入 → 261/261，不丢不重',
    ],
    traps: [
      'cursor[previous]= / cursor[next]= 的 deepObject 形态被**静默忽略**：每页返回同一默认页且不报错（本轮前两次走查即被此误导）',
      'cursor 与 order 同时给 → 400 InvalidCursorError "Cursor cannot be combined with order"（与 Mac 2.0.22 一致）',
      '锚点不存在（msg_nonexistent_000）→ 200 返回最近一页，不报错 → 非法游标不可依赖服务端校验',
      'limit>200 → 400 "Expected a value less than or equal to 200"；0/-1 → 400；1.5 → 400 "Expected an integer"',
      'order 只有小写 asc/desc；ASC/bogus → 400',
      'types=user 等类型过滤参数被接受但**完全不过滤**（返回全部类型）',
    ],
  },
  events: {
    evidence: ['logs/ext6_cursor_sse.json', 'logs/ext10_events.json'],
    wireFormat: 'type 在 JSON 负载内（无 event: 行）；心跳是注释行 ": heartbeat"（≈10s）；无 retry: 指令',
    observedTypes: ['server.connected', 'form.created', 'form.replied', 'permission.asked', 'permission.replied', 'session.inbox.enqueued', 'session.inbox.delivered', 'session.execution.started', 'session.execution.interrupted', 'session.execution.failed', 'session.step.started', 'session.step.failed', 'session.renamed', 'session.agent.selected', 'session.instructions.updated'],
    permissionEvents: {
      exists: true,
      askedPayload: '{id,sessionID,action,resources,save} —— **没有 source/messageID**，工具关联仍需回读 pending',
      repliedPayload: '{sessionID,requestID,reply}',
    },
    durable: {
      onlyOnSessionEvents: 'durable{aggregateID,seq,version} 只挂在 session.* 事件；form.*/permission.*/server.connected 为 null',
      monotonic: '每会话从 seq=1 单调递增（观察到 1→14），且跨连接连续',
      use: '可对 session.* 做缺口检测；form/permission 必须回读或轮询兜底',
    },
    lastEventId: '带真实历史 id 重连 → 只收到重连之后的事件，历史不重放（与 Mac 一致）',
    locationOnEvents: 'session.execution.* / session.renamed / session.agent.selected **没有 location 字段** → 归属必须按 data.sessionID 键',
    params: 'types=<单值> 可建流（过滤未证）；types 重复传 → 400；location[directory]= 可建流（作用域未证）',
    failureReasons: 'session.execution.failed{error:{type:"provider.free-limit",…}} → 失败原因可直接从事件取',
  },
  startupForms: {
    evidence: ['logs/ext8_server.json', 'logs/ext9_serve_mode.json'],
    dashServer: 'opencode --server http://127.0.0.1:<port>：不 fork serve --service、**不修改 state/config 的 service.json**（stateChanged:false，id/pid 不变），只是客户端',
    manualServe: 'opencode serve --port 28934 --hostname 127.0.0.1：监听正常；用 OPENCODE_SERVER_PASSWORD 环境变量作 Basic 密码 → /api/info 200；无认证 401；错密码 401；**/openapi.json 也需认证（401）**；**完全不写任何登记文件**；只杀自己启动的 PID，端口释放，托管服务不受影响',
    standalone: '（第二轮）私有 serve --stdio --port 0 随机端口，不写 service.json，无认证 401',
    conclusion: '自动发现（service.json + Basic）只对**默认后台 service**成立；serve/--standalone 需要用户手交 URL+密码，属另外的范围决定',
  },
  miscNewFacts: {
    apiInfo: '2.2.2 的 /api/info 增加 hostname（已脱敏 <HOST>）与 capabilities:{persistentPty:true}、paths.tmp；代际核对应使用 pid/version/urls；hostname 不应下发手机',
    openapiPaths: '2.2.2 共 134 条（Mac 2.0.22 报告为 116 条）',
    configEndpoints: 'GET /api/config 只返回配置**目录**列表（不是设置值）；GET /api/config/shell 只列 powershell/cmd（acceptable:true），**不含 bash**，而 shell 工具实际用 /usr/bin/bash → 不能用该端点推断工具用哪个 shell',
    agents: 'build/general/explore/compaction/title/summary/plan；compaction/title/summary 是 primary 但 hidden:true，仍可被 API 切换；general/explore 是 subagent 也可切换',
    unvalidatedWrites: 'POST .../agent 与 POST .../model 对不存在的值返回 **204** 并真的写入；随后 prompt 200 但回合 idle outcome:"failed"、记录里留着 model-switched 的非法值；fork 同样不校验并继承非法模型',
    newTerminalOutcome: 'idle.outcome 观测到 succeeded / interrupted / **failed** 三值',
    patchSession: 'PATCH 可改 title（读回一致）与 permissions（deny 真的阻止工具，create 返回 effect:"deny"）；PATCH time.archived 204 后会话**仍在列表**中',
    projectIdentity: 'GET /api/project 返回 {id, canonical, time:{created,updated,active}, sandboxes}；canonical 才是身份依据',
    locationPathVariants: 'POST /api/session 的相对路径与小写盘符 → **HTTP 500 且空 body（非 JSON）**；尾 \\ 与正斜杠在 create 和 location[directory] 查询都归一；小写盘符下 /api/session 命中 4 条而 /api/form、/api/model → 404（同一非法路径在不同端点结果不同）',
    directoryFilterOnSession: 'GET /api/session?directory=<path> 可用（与 location[directory] 并存）',
    authMatrix: '无认证/Bearer/错密码/错用户名 → 401 UnauthorizedError + WWW-Authenticate: Basic realm="Secure Area"；/openapi.json 与 /api/info 也需认证',
  },
  methodNote: '本轮最大方法学收益：pending 审批可由 session.permission.create 直接构造，使 always/saved/规则评估/错误形态都能在**不消耗模型回合**的条件下复现，样本量可以给足；真实回合只用于必须由工具触发的形态（save 模式覆盖面、打断、queue 跨回合）。',
};

const B_ADD = [
  'always 保存的是 save[] 模式串且作用域为整个 project：真实请求 cat <file> 配 save:["cat *"] 被 always 后，任意 cat * 直接 allow。UI 若放 always 必须展示模式串与影响范围；once/reject 不写持久规则；saved 可 PATCH/DELETE 完整回滚。',
  '“已定案”的错误码两端不同：form 是 409 FormAlreadySettledError，审批二次 reply 是 404 PermissionNotFoundError（与“请求不存在/会话已删”同码）→ 必须按端点分支并回读归因。',
  'interrupted 布尔不是证据（空闲时也返回 true）；interrupt?resume=true 未观察到与不带 resume 的差异 → 运行控制以 idle.outcome + 消息记录为准。',
  'idle.outcome 至少三值：succeeded / interrupted / **failed**（配 session.execution.failed.error.type）→ 投影需补失败分支。',
  '游标分页只认标量 cursor=<token> 且不能同时传 order；cursor[previous|next] deepObject 被静默忽略并返回默认页；非法锚点也返回 200；只能以空页判停；limit 上限 200；types 过滤不生效。',
  '附件有 file:// 与 data: 两条通道（data:image/png 可用），且 file:// 不校验是否为文件——目录会被当文本内联；内联 base64 会击穿固定读预算。',
  'agent 规则集就是权限档实体；会话规则覆盖 agent 规则、更具体 resource 覆盖 *；**未被覆盖的 action（含未知/拼错名）默认 allow** → 权限档不能建模成单值标量。',
  'when 只能引用更早字段（前向/自引用创建即 400）→ 适用集可顺序确定性求值；多条件 AND、大小写敏感、neq 在 gate 缺省时 fail-closed；default 不回填；external 用布尔 true 作答；options:[]+required 是不可定案表单（需要只读降级）。',
  'agent/model 写入不校验值（非法值 204 且真的写入，回合以 failed 收场）→ “可写”与“值有效”必须分成两个能力位，候选值需按 GET /api/agent、GET /api/model 白名单过滤。',
  '事件缺口检测只对 session.* 有效（durable.seq 只挂在这些事件上且跨连接连续）；form/permission 事件无 seq；部分事件没有 location → 归属按 data.sessionID。',
  '自动发现只适用于默认后台 service：手动 serve 与 --standalone 都不写登记文件，--server 只是客户端不改登记；2.2.2 上 /openapi.json 也需认证 → “支持边界”文案需按形态申报。',
  'Windows 会返回 HTTP 500 且 body 为空（非 JSON）；传输层必须处理“无 JSON 错误体”，不能假设错误永远是 {_tag,message}。',
];
j.conclusion.B_mustChangeCommonDesignOrContract = (j.conclusion.B_mustChangeCommonDesignOrContract || []).concat(B_ADD);

j.conclusion.C_unverified = (j.conclusion.C_unverified || []).filter((x) =>
  !/always|saved|--server|其他 form 字段类型|附件二进制|Last-Event-ID|超大历史|interrupt 的旧回合|权限模式映射/i.test(x));
const C_ADD = [
  '真实回合类形态每条只取 n=1（打断竞态、resume、queue 跨打断、真实 always）：形态已证、稳定性未证，需 ≥3 次取样才能进验收。',
  '三端/多客户端同时竞答；“删除带 pending 的会话后该 pending 的归宿”（本轮证据两可）。',
  'always 规则的重启后持久性；GET /api/permission/saved 不带 projectID 是否聚合全部项目。',
  '真实 agent 生成的 frm_ 是否出现 external / options:[] 形态（本轮全部用原生 POST .../form 构造）。',
  '附件真实上限（>12 MiB）与 Windows ACL 拒绝读取的错误形态；data: 通道与兔维斯 session_attachment 落盘的端到端衔接。',
  '/api/event 的 types= 与 location[directory]= 是否真的收窄推送。',
  '兔维斯卡片 ↔ 原生 session id 端到端对账与桌面切走真实端到端（只有代码层与协议层证据）。',
  '真实手机/隧道链路分段耗时（本轮全部 127.0.0.1 直连）。',
  'macOS 2.0.22 与 Windows 2.2.x 的逐字段契约等价性：本轮多处差异（134 vs 116 路径、idle failed 终态、when 前向引用拒绝、synthetic 语义、move 端点）疑为版本差异而非平台差异，需 Mac 机器 results.json/schema 片段才能定案。',
];
j.conclusion.C_unverified = (j.conclusion.C_unverified || []).concat(C_ADD);

j.untested = (j.untested || []).concat(['round4 后剩余项见 conclusion.C 与报告 §8.3']);

j.cleanup.round4 = {
  isolatedRoot: { path: 'E:/LLMproject/oc-probe-ext-20261030T0449', removed: true },
  goRoot: { path: 'E:/LLMproject/oc-probe-go-20261030', removed: true },
  realTurnRoot: { path: 'E:/LLMproject/oc-probe-ext7-20261030', removed: false, remaining: [], reason: 'EBUSY：运行中的用户服务仍持有该 location 句柄；目录已清空，关闭/重启 TUI 后可删' },
  processes: {
    killedTrees: [43956, 28568],
    orphanServiceKilledSeparately: 23244,
    manualServeKilled: 21832,
    userProcessesTouched: [],
  },
  userStateFile: { url: 'http://127.0.0.1:28894', pid: 41996, version: '2.2.2', passwordLength: 43, mtime: '2026-10-30T03:32:50.706Z', unchangedByRound4: true },
  userListener: '28894 → 41996 仍监听；Get-Process opencode = 15476/41996',
  sessionsCreatedOnUserService: 6,
  sessionsDeleted: 6,
  savedRulesCreated: 1,
  savedRulesDeleted: 1,
  savedListAfterCleanup: [],
  testFilesRemoved: ['E:/LLMproject/oc-probe-ext7-20261030/go-probe-always.txt'],
  records: ['cleanup/cleanup4.json', 'cleanup/cleanup4_process.json', 'cleanup/cleanup4b_process.json'],
};
j.cleanup.round4Sanitization = {
  summary: 'logs/sanitize_round4.json',
  filesScanned: 161,
  passwordOccurrences: 0,
  userOccurrencesReplaced: 47,
  hostOccurrencesReplaced: 2,
  postFixRescan: { filesScanned: 161, password: 0, user: 0, host: 0 },
  encodingFix: 'PowerShell Tee-Object 的 11 个 UTF-16LE 工件统一为 UTF-8；normalizer 首版误吞首字符，已由 repair_round4.cjs 在“能解析成功”前提下补回起始括号',
  finalVerification: { tool: 'probes/verify_round4.cjs', jsonFilesParsed: 56, jsonParseFailures: 0, residualUser: 0, residualHost: 0, residualPasswordFields: 0 },
};

j.revisedAt = '2026-10-30T13:26:00+08:00';
j.revisionReason = '第四轮扩展项（用户：“剩余扩展项也测一下”）：表单字段类型全矩阵、always/saved 生命周期与覆盖面、synthetic/inbox PATCH/move/view、附件边界（含 data: 通道与目录内联）、游标分页协议、SSE 类型与 durable seq、M5 真实打断与 M9 agent 权限映射、--server 与手动 serve';
j.scope = 'OpenCode Windows 原生消息交互前置探测（含第二/三/四轮补测与扩展项）。只探测与取证，不实施 Windows 产品代码，不修改 Mac 设计/计划；不构成 Windows 全链验收，不构成 G1 或双平台产品验收通过。';

fs.writeFileSync(file, JSON.stringify(j, null, 2) + '\n');
console.log(JSON.stringify({ B: j.conclusion.B_mustChangeCommonDesignOrContract.length, C: j.conclusion.C_unverified.length, topKeys: Object.keys(j).length }, null, 1));
