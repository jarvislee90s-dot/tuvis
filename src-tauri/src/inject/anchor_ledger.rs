//! **屏读锚点账本**（2026-09-23 用户裁决）——全工具、全场景的屏读文案单一真源。
//!
//! # 要解决的问题（实机事故驱动）
//!
//! 2026-09-23 用户实机走查：codex 权限切换恒报「权限菜单未出现或读不到档位表」，
//! 而终端里菜单**明明开着**。根因 = codex 0.156.1 把菜单 footer 从
//! `Press enter to confirm or esc to go back` 改成了 `enter select · esc back`，
//! 而代码里该锚是**写死的一句常量** → 菜单窗（标题锚↔footer 锚）不成立 →
//! 数字键定位永不通过。**一次上游改文案 = 一条功能静默失效**。
//!
//! # 设计裁决（用户 2026-09-23 提问后定案，三条）
//!
//! 1. **精确匹配保留，问题不在精确**：锚点必须逐字匹配（模糊匹配会让守卫自信地
//!    匹配到错误的行，把「读不到就拒绝」退化成「读错了也照做」）。修法是**每个
//!    槽位从「一句话」变成「一组已知文案，认任意一句」**。
//! 2. **版本号不是判据，是排序与诊断备注**：用户提出的「版本最近邻取表」作为
//!    排序规则可用，作为判据不可用——它把「我不知道」包装成「我知道」（猜错与猜对
//!    在界面上完全一样）；且版本号本身不可靠（仓内实证：codex npm 0.154.0 vs TUI
//!    自报 0.155.1；探测失败会缓存为无版本）；文案变化也不是单调的（可能改回去）。
//!    故：**屏幕证据是主键**，版本号只用于「命中项离本机多远」的软提示与报错文案。
//! 3. **不按版本筛候选**：取候选时把该 `(tool, scenario, slot)` 下**所有**已知文案
//!    都拿去试，屏上出现哪句就认哪句（多条同时命中取最长/最具体）。
//!
//! # 匹配语义
//!
//! - 调用方传**已小写化**的屏读行（本模块内所有比较均小写）；
//! - 命中 = 某行 `contains(文案)`；多条候选同时命中 → 取 `text` 最长者（更长 =
//!   更具体 = 更可能是该形态的真实文案，而非短子串偶然命中）；
//! - 一条都不命中 → [`AnchorMiss`]（调用方据此**拒绝动手**，并把候选清单与
//!   本机版本写进报错——这是本设计最重要的可观测性：下次一眼看出「在找什么」）。
//!
//! # append-only
//!
//! **新文案一律追加，旧文案永不删除**（老版本工具仍在用）。删除 = 砍掉一个还能
//! 工作的版本的支持，无收益。
//!
//! # 账本 ≠ 整屏 dump
//!
//! 账本存**锚点**（短、可判别，运行时用）；整屏 dump 存成**测试夹具**（TDD 用）。
//! 每行的 `evidence` 字段指向其来源夹具/截图——**禁止手造**（与夹具红线同源）。
//!
//! # evidence 豁免类别（评审 P2-8 登记，2026-10-09）
//!
//! `evidence` 的常规形态 = 活体 dump 文件名。唯一豁免类别：
//! **`构造词形（设计/源码在档），非活体`**——仅当同时满足以下三条件时可用：
//! 1. 锚词来自设计说明书**逐字转写**（非临场编造）；
//! 2. 官方源码在档（上游仓内可查证该词形）；
//! 3. 活体取证已尝试且标注不可达（如确认屏只在「未答完 Enter」路径出现，取证
//!    批未复现）。
//!
//! 先例：codex 确认屏 TITLE（`submit with unanswered questions?`，
//! `scenario::QUESTION_REVIEW` / `slot::TITLE`，2026-10-09）。**活体可得的锚一律
//! 以 dump 文件名为 evidence**，不得套用本豁免。
//!
//! # KV 覆盖通道
//!
//! 与 `inject.approve_map` 同款：`inject.anchor_ledger` 可覆盖/追加条目，上游改词
//! 时用户可不重编译热修。**本期只做内置表**（KV 通道留待有真实热修需求时接入，
//! 避免「通道建了没人用」的死代码——台账登记）。

/// 场景 wire 词（账本 `scenario` 字段）。用字符串常量而非大枚举：迁移时
/// `scenario: S_PERMISSION_MENU` 一行替换即可，diff 小、易复核。
pub mod scenario {
    /// 权限档位菜单（codex `Update Model Permissions` / kimi `Select permission mode`）
    pub const PERMISSION_MENU: &str = "permission_menu";
    /// Full Access 二次确认框（codex `Enable full access?`）
    pub const FULL_ACCESS_CONFIRM: &str = "full_access_confirm";
    /// claude **计划批准框**（`Claude has written up a plan`，dialog.rs 的
    /// `locate_plan_dialog` 用它定位计划体范围）
    pub const PLAN_APPROVE: &str = "plan_approve";
    /// **回合忙/闲**屏读判据（`esc to interrupt` 等底栏标记；confirm.rs 的
    /// 回合停等 + queue.rs 插队等回合停都消费）
    pub const TURN_STATE: &str = "turn_state";
    /// claude **队列在场**提示（`press up to edit queued messages`；confirm.rs 用它
    /// 判输入行内容是否其实是排队消息回显）
    pub const QUEUE_HINT: &str = "queue_hint";
    /// **问答场景**（AskUserQuestion / request_user_input 卡片）：答题完成的
    /// **终态回执锚**（claude `User answered Claude's questions:` / kimi
    /// `● Collected your answers` / codex `• Questions 1/1 answered` / opencode
    /// `# Questions`）——question.rs 各阶段机的终态段消费
    pub const QUESTION: &str = "question";
    /// 问答**提交前确认屏**（claude `Review your answers` 确认屏 / kimi
    /// `Ready to submit your answers?` Review 汇总屏）——question.rs 各阶段机
    /// 判「确认屏在场」的标题锚
    pub const QUESTION_REVIEW: &str = "question_review";
    /// **新建会话·信任框**（claude `Quick safety check…` / codex `Folder access` /
    /// kimi `Trust this folder?`）——「新建会话」场景专用：创建管线弹窗处置段的
    /// 信任框识别槽（spec §4 第 4 步；锚文案逐字取探测定案 §4）
    pub const CREATE_TRUST: &str = "create_trust";
    /// **新建会话·更新提示**（codex `Update available` 阻塞框 / claude
    /// `✔ Update installed · Restart to apply` 非阻塞横幅）——「新建会话」场景专用：
    /// 阻塞框须按红线键序处置（codex = 字符 `'2'`），横幅仅作诊断（spec §4 第 4 步；
    /// 探测定案 §5）
    pub const CREATE_UPDATE: &str = "create_update";
    /// **新建会话·空闲输入框**（claude `? for shortcuts` 等四家 idle 锚）——
    /// 「新建会话」场景专用：**见到本槽锚才进入首句注入**（spec §4 第 4 步；
    /// 探测定案 §7）
    pub const CREATE_IDLE: &str = "create_idle";
    /// **新建会话·首装不可处置态**（claude 403 网络墙 / codex 登录三选屏）——
    /// 「新建会话」场景专用：识别后走「未识别界面」专属失败码，不尝试自动处置
    /// （spec §4 第 4 步；探测定案 §6）
    pub const CREATE_ONBOARD: &str = "create_onboard";
    /// **新建会话·兔维斯 hooks 审查框**（codex 0.160.0 实机：`Hooks need review /
    /// 8 hooks are new or changed`）——「新建会话」场景专用：兔维斯 T5 注册的
    /// hooks 在 codex 侧待审查时**阻塞 composer**（spec §4.8 原假设其出现在新建
    /// 成功后不阻塞——实机定案修正，用户在场裁决 2026-10-02：核验式自动信任）。
    /// 处置见 C5 run_pipeline：codex_hooks_all_ours 核验通过 → '2' 选中 + enter
    /// 确认（Trust all——实机定案数字键只移动高亮）；混杂/核验失败 → esc
    /// （屏面明示 `esc skip`，不信任只解锁）
    pub const CREATE_HOOKS: &str = "create_hooks";
    /// codex **命令审批框**（`Would you like to run the following command?`，
    /// 0.162.1 活体）——「Ask for approval」档下命令触发。**与权限菜单/FA 确认框
    /// 同类的 overlay**：在屏时替换 composer 行，`/permissions` 会被吞、**回车 =
    /// 批准待审批命令**（真实副作用，2026-10-10 诊断批 E1 实证：curl 被执行）。
    /// 消费方 = mode.rs 的 composer 在场性闸快筛（`codex_approval_box_present`）
    /// 与 NotYet 失败回执的屏面摘要。**与 approve.rs prompt_markers 的互引**：
    /// `inject.approve_map` 的 codex `prompt_markers` 含前缀词形
    /// `"would you like to run the following"`——那是**消息层**（hook 会话文件
    /// last_message）的「审批中」检测，本行是**屏读层**锚（终端屏行 contains），
    /// 两个检测面各有真源、互不替代（2026-10-10 诊断批 G3）。
    pub const APPROVE_COMMAND: &str = "approve_command";
}

/// 槽位 wire 词（账本 `slot` 字段）：同一场景内的不同位置。
pub mod slot {
    /// 标题锚（菜单/对话框顶部的标题行）
    pub const TITLE: &str = "title";
    /// footer 锚（底部操作提示行；与标题锚成对圈出窗口）
    pub const FOOTER: &str = "footer";
    /// 成功回执行锚（工具自己宣布完成）
    pub const RECEIPT: &str = "receipt";
    /// **忙态标记**（回合运行中屏上的提示语，如 `esc to interrupt`）
    pub const BUSY: &str = "busy";
    /// **在场提示**（某状态在场的证据行，如排队消息提示）
    pub const PRESENT: &str = "present";
    /// **确认项行锚**（Review 确认屏上的提交选项行，如 claude `1. Submit answers`）
    pub const CONFIRM: &str = "confirm";
    /// **反馈选项行锚**（claude 计划批准框的「Tell Claude what to change/differently」
    /// 选项行）——计划批准卡批（2026-10-04）：命中即认定该对话框为计划批准框，
    /// 同时锁定反馈入口的目标编号（dialog.rs `plan_feedback_option_number` 消费）
    pub const FEEDBACK_OPTION: &str = "feedback_option";
    /// codex 问答面板 footer 的 navigate 段（仅多题渲染——单题三段无此段，
    /// 2026-10-09 活体取证实证修正）
    pub const Q_FOOTER_NAVIGATE: &str = "q_footer_navigate";
    /// codex 问答 footer 的 submit answer 段（非末题词形；全卷只剩当前题未答或单题）
    pub const Q_FOOTER_SUBMIT_ANSWER: &str = "q_footer_submit_answer";
    /// codex 问答 footer 的 submit all 段（末题词形；S1 实测：其它题未答时即使当前题已答也是 all）
    pub const Q_FOOTER_SUBMIT_ALL: &str = "q_footer_submit_all";
}

/// 账本单行：一条**屏读文案**及其取证元数据。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AnchorRow {
    /// 工具 id（`codex` / `claude` / `kimi` / `opencode`，与 adapter 的 tool_id 同域）
    pub tool: &'static str,
    /// 场景（见 [`scenario`]）
    pub scenario: &'static str,
    /// 槽位（见 [`slot`]）
    pub slot: &'static str,
    /// 屏上原文（**小写**；比较时调用方也小写化）
    pub text: &'static str,
    /// 该文案实测到的工具版本（**诊断用**，不参与筛选）
    pub observed_version: &'static str,
    /// 取证出处（探针日期 + dump 文件名 / 用户截图；禁止手造）
    pub evidence: &'static str,
}

/// codex 权限切换回执行 **0.160.0 锚词形**（P2-1 终审：跨模块**单点常量**）——
/// 账本 PERMISSION_MENU/RECEIPT 新行的 `text` 与 mode.rs 消费侧判据
/// （[`crate::inject::mode::parse_codex_permission_event_line`] 锚步 /
/// [`crate::inject::mode::permission_receipt_verified`] 新词形分支）引用同一字符串，
/// 改词形只动这里，两边不会漂移（绑定测试
/// `codex_permission_receipt_anchor_row_binds_mode_rs_predicate` 锁对齐）。
pub(crate) const CODEX_PERMISSION_RECEIPT_ANCHOR: &str = "permission selection requested";

/// 账本内置表（**append-only**；新文案追加在末尾，旧行永不移除）。
///
/// 每行的 `evidence` 必须能指到一份真实取证（探针 dump 文件 / 用户截图 / 调研
/// 文档），这是「结论不超过证据」纪律在账本上的投影。
pub const ANCHOR_LEDGER: &[AnchorRow] = &[
    // ===== codex 权限菜单：标题 =====
    AnchorRow {
        tool: "codex",
        scenario: scenario::PERMISSION_MENU,
        slot: slot::TITLE,
        text: "update model permissions",
        observed_version: "0.154.0",
        evidence: "戊探D 2026-09-22 权限菜单屏读底料 §2.1（夹具 codex-perm-menu-idle.txt）",
    },
    // ===== codex 权限菜单：footer（本次事故的两个变体）=====
    AnchorRow {
        tool: "codex",
        scenario: scenario::PERMISSION_MENU,
        slot: slot::FOOTER,
        text: "press enter to confirm or esc to go back",
        observed_version: "0.154.0",
        evidence: "戊探D 2026-09-22（夹具 codex-perm-menu-idle.txt；旧形态，0.156.1 已不再出现）",
    },
    AnchorRow {
        tool: "codex",
        scenario: scenario::PERMISSION_MENU,
        slot: slot::FOOTER,
        text: "enter select · esc back",
        observed_version: "0.156.1",
        evidence: "2026-09-23 用户实机走查截图 + 自建会话探针 dump（夹具 codex-perm-menu-newfooter-escback.txt / codex-perm-menu-nonadmin-sandbox.txt）",
    },
    // ===== codex Full Access 二次确认框：标题 =====
    AnchorRow {
        tool: "codex",
        scenario: scenario::FULL_ACCESS_CONFIRM,
        slot: slot::TITLE,
        text: "enable full access?",
        observed_version: "0.154.0",
        evidence: "2026-09-23 用户实机（夹具 codex-full-access-confirm.txt）",
    },
    // ===== codex 权限切换成功回执 =====
    AnchorRow {
        tool: "codex",
        scenario: scenario::PERMISSION_MENU,
        slot: slot::RECEIPT,
        text: "permissions updated to",
        observed_version: "0.154.0",
        evidence: "实机取证档案 §3（用户 2026-09-23 走查复现）",
    },
    // ===== codex 权限切换回执行·0.160.0 词形（2026-10-09 风险预测试批，
    // 底料 §1；append-only 追加）=====
    // 0.154 锚 `permissions updated to` 在 0.160.0 不再出现（实打
    // `• Permission selection requested: <标签>`）——本行为**词形登记**（消费侧
    // 判据在 mode.rs 双词谓词 / 回执核验：新词形 + 0.154 旧锚并行，见
    // CODEX_PERMISSION_RECEIPT_ANCHOR 的消费点），旧行保留（旧版本终端兼容 +
    // candidates 诊断供料）。语义 = 选择事件（确认后），核验必须带基线内容集差分
    // （spec §3.2/§4-R1c）——判据在消费侧，账本只登记词形。Full Access 二阶段
    // 确认后的回执行与普通切换同词形（底料 §3-f），不另立行。
    AnchorRow {
        tool: "codex",
        scenario: scenario::PERMISSION_MENU,
        slot: slot::RECEIPT,
        text: CODEX_PERMISSION_RECEIPT_ANCHOR,
        observed_version: "0.160.0",
        evidence: "mp-perm-switch-ok.txt / mp-perm-reslect-current.txt / mp-fa-done.txt（2026-10-09 风险预测试批，底料 §1）",
    },
    // ===== kimi 权限菜单（已入档，本次一并对齐账本口径）=====
    AnchorRow {
        tool: "kimi",
        scenario: scenario::PERMISSION_MENU,
        slot: slot::TITLE,
        text: "select permission mode",
        observed_version: "2.0.0",
        evidence: "戊探D kimi 段（夹具 kimi-perm-menu-permission.txt）",
    },
    AnchorRow {
        tool: "kimi",
        scenario: scenario::PERMISSION_MENU,
        slot: slot::FOOTER,
        text: "enter select · esc cancel",
        observed_version: "2.0.0",
        evidence: "戊探D kimi 段（夹具 kimi-perm-menu-permission.txt；注意与 codex 新 footer 前缀相同、后缀不同）",
    },
    AnchorRow {
        tool: "kimi",
        scenario: scenario::PERMISSION_MENU,
        slot: slot::RECEIPT,
        text: "permission mode:",
        observed_version: "2.0.2",
        evidence: "键序大词典 §3（夹具 kimi-perm-receipt.txt）",
    },
    // ===== claude 计划批准框标题（dialog.rs，原 PLAN_TITLE_ANCHOR）=====
    AnchorRow {
        tool: "claude",
        scenario: scenario::PLAN_APPROVE,
        slot: slot::TITLE,
        text: "claude has written up a plan",
        observed_version: "2.1.251",
        evidence: "戊探E 2026-09-22 claude 对话框选项锚点底料（夹具 claude-approve-dialog-e1.txt）",
    },
    // ===== claude 计划批准框反馈选项行（2026-10-04 计划批准卡批入账）=====
    // 两变体各有实机夹具；命中任一即认定计划批准框 + 锁定反馈目标编号
    AnchorRow {
        tool: "claude",
        scenario: scenario::PLAN_APPROVE,
        slot: slot::FEEDBACK_OPTION,
        text: "tell claude what to change",
        observed_version: "2.1.251",
        evidence: "实机屏幕原文（dialog.rs parses_claude_dialog_with_cursor_markers 夹具，2026-09-21 实机探测；2026-10-04 用户验收截图同文）",
    },
    AnchorRow {
        tool: "claude",
        scenario: scenario::PLAN_APPROVE,
        slot: slot::FEEDBACK_OPTION,
        text: "tell claude what to do differently",
        observed_version: "2.1.251",
        evidence: "计划书 §1 列举的选项文本（dialog.rs parses_three_real_dialog_shapes 夹具）",
    },
    // ===== 回合忙态标记（confirm.rs TURN_BUSY_MARKER，2026-09-23 起入账本）=====
    AnchorRow {
        tool: "claude",
        scenario: scenario::TURN_STATE,
        slot: slot::BUSY,
        text: "esc to interrupt",
        observed_version: "2.1.251",
        evidence: "真机快照 screen-t9-after-enter-busy.txt（queue.rs tests::real_frames 同源）",
    },
    // ===== claude 队列在场提示（confirm.rs CLAUDE_QUEUE_HINT）=====
    AnchorRow {
        tool: "claude",
        scenario: scenario::QUEUE_HINT,
        slot: slot::PRESENT,
        text: "press up to edit queued messages",
        observed_version: "2.1.251",
        evidence: "戊探F 2026-09-22 打断式插队扩展底料（夹具 claude-queue-state.txt）",
    },
    // ===== claude 问答 Review 确认屏 + 终态回执（question.rs，原 REVIEW_*_ANCHOR /
    // ANSWERED_RECEIPT_ANCHOR，2026-09-23 收编——ceb2e1d 搁置项）=====
    AnchorRow {
        tool: "claude",
        scenario: scenario::QUESTION_REVIEW,
        slot: slot::TITLE,
        text: "review your answers",
        observed_version: "2.1.251",
        evidence: "2026-09-21 AskUserQuestion 按键语义探测 C-s8-submitted 截图 + claude 二进制 title:\"Review your answers\"（question.rs 模块文档判据表）",
    },
    AnchorRow {
        tool: "claude",
        scenario: scenario::QUESTION_REVIEW,
        slot: slot::PRESENT,
        text: "ready to submit",
        observed_version: "2.1.251",
        evidence: "同上副题 Ready to submit your answers?——矮窗口下标题行可能滚出可见区，副题是确认屏在场的证据行（question.rs REVIEW_SUBTITLE_ANCHOR 注）",
    },
    AnchorRow {
        tool: "claude",
        scenario: scenario::QUESTION_REVIEW,
        slot: slot::CONFIRM,
        text: "submit answers",
        observed_version: "2.1.251",
        evidence: "C-s8-submitted 截图 `1. Submit answers` + claude 二进制 confirmLabel:\"Submit answers\"",
    },
    AnchorRow {
        tool: "claude",
        scenario: scenario::QUESTION,
        slot: slot::RECEIPT,
        text: "user answered claude",
        observed_version: "2.1.251",
        evidence: "C-s8-final 截图 `User answered Claude's questions:`（question.rs ANSWERED_RECEIPT_ANCHOR）",
    },
    // 2026-12-11 实机（Claude Code 2.1.332，非 Anthropic 官方模型路由）：提交后终端在
    // 空 composer 之上输出 `⏺ Answered Claude's questions:`（**无 `User ` 前缀**）。
    // 与上一条是同一终态语义的两种文案；旧锚匹配不到会导致已送达被报 verify_timeout。
    AnchorRow {
        tool: "claude",
        scenario: scenario::QUESTION,
        slot: slot::RECEIPT,
        text: "answered claude",
        observed_version: "2.1.332",
        evidence: "2026-12-11 专用卷 5bfba30f 实机屏面 `⏺ Answered Claude's questions:`（隔离实例，未改用户数据）",
    },
    // ===== kimi 问答 Review 汇总屏 + 终态回执（戊探B 实机 + 用户 K-5 实录）=====
    AnchorRow {
        tool: "kimi",
        scenario: scenario::QUESTION_REVIEW,
        slot: slot::TITLE,
        text: "ready to submit your answers?",
        observed_version: "2.0.2",
        evidence: "戊探B + 用户 K-5 实录（screen-ki1-b1-after-char3.txt 原件；单题 Review 屏同含此行）",
    },
    AnchorRow {
        tool: "kimi",
        scenario: scenario::QUESTION,
        slot: slot::RECEIPT,
        text: "collected your answers",
        observed_version: "2.0.2",
        evidence: "戊探B M1/M2 提交后屏读原件 `● Collected your answers`（question.rs KIMI_ANSWERED_ANCHOR）",
    },
    // ===== codex 问答终态回执（戊探C 全链）=====
    AnchorRow {
        tool: "codex",
        scenario: scenario::QUESTION,
        slot: slot::RECEIPT,
        text: "answered",
        observed_version: "0.155.1",
        evidence: "戊探C 原件摘要头 `• Questions 1/1 answered`（question.rs CODEX_ANSWERED_ANCHOR）",
    },
    // ===== opencode 问答终态回执（戊探A 全链）=====
    AnchorRow {
        tool: "opencode",
        scenario: scenario::QUESTION,
        slot: slot::RECEIPT,
        text: "# questions",
        observed_version: "1.18.32",
        evidence: "戊探A E-A1 提交后 transcript 摘要段 `# Questions`（question.rs OPENCODE_ANSWERED_ANCHOR）",
    },
    // ===== codex 问答终态回执·特异锚（评审 P2-3）：裸词 "answered"（0.155.1 在档）
    // 的 contains 误命中面（正文复述/任意 answered 单词）由本行收窄——codex 该槽
    // 的判定**优先用双词组合谓词** `codex_receipt_present`（question.rs：`questions`
    // + `answered` 同行齐备，摘要头专属词形 `Questions n/n answered`）；旧行保留作
    // 向后兼容（append-only，candidates 全集试匹配的泛化语义对此槽过宽）。
    AnchorRow {
        tool: "codex",
        scenario: scenario::QUESTION,
        slot: slot::RECEIPT,
        text: "questions",
        observed_version: "0.160.0",
        evidence: "codex-q-20261009-s1-summary-recap.txt（摘要头 `• Questions 2/2 answered`）",
    },
    // ===== 「新建会话」场景（Phase C Task C1；锚文案逐字取 2026-09-27 新建会话
    // 四家探测定案 §4/§5/§6/§7，Windows run 20260927-100552 / Mac run 20260927-100524）=====
    // ----- 信任框（create_trust；键序红线见 spec §4 第 4 步）-----
    AnchorRow {
        tool: "claude",
        scenario: scenario::CREATE_TRUST,
        slot: slot::TITLE,
        text: "quick safety check",
        observed_version: "2.1.278",
        evidence: "2026-09-27 新建会话探测定案 §4（夹具 create-probe/20260927-100552/p1/p1-conhost-claude-screen.txt 与 p2/p2b-claude-conhost-dialog.txt；标题原句更长，锚取首段以容忍换行）",
    },
    AnchorRow {
        tool: "claude",
        scenario: scenario::CREATE_TRUST,
        slot: slot::CONFIRM,
        text: "no, exit",
        observed_version: "2.1.278",
        evidence: "2026-09-27 新建会话探测定案 §4 键序红线（同上夹具 `❯ No, exit` 为危险默认项：处置须 ↓+Enter，直按 Enter=退出 claude）",
    },
    AnchorRow {
        tool: "claude",
        scenario: scenario::CREATE_TRUST,
        slot: slot::CONFIRM,
        text: "yes, i trust this folder",
        observed_version: "2.1.278",
        evidence: "2026-09-27 新建会话探测定案 §4（同上夹具信任选项行 `Yes, I trust this folder`；2.1.278/2.1.283 两版本文案一致）",
    },
    AnchorRow {
        tool: "codex",
        scenario: scenario::CREATE_TRUST,
        slot: slot::TITLE,
        text: "folder access",
        observed_version: "0.156.1",
        evidence: "2026-09-27 新建会话探测定案 §4（夹具 create-probe/20260927-100552/p1/p1-conhost-codex-screen.txt；Windows 0.156.1 形态）",
    },
    AnchorRow {
        tool: "codex",
        scenario: scenario::CREATE_TRUST,
        slot: slot::TITLE,
        text: "do you trust the contents of this directory",
        observed_version: "0.155.1",
        evidence: "2026-09-27 Mac 报告 M3（Mac run 20260927-100524；Mac 0.155.1 长问句形态，与 Windows `Folder access` 同槽并存——版本号不参与筛选）",
    },
    AnchorRow {
        tool: "codex",
        scenario: scenario::CREATE_TRUST,
        slot: slot::CONFIRM,
        text: "1. trust and continue",
        observed_version: "0.156.1",
        evidence: "2026-09-27 新建会话探测定案 §4（夹具 create-probe/20260927-100552/p1/p1-conhost-codex-screen.txt `› 1. Trust and continue`；默认项即信任，Enter 直通）",
    },
    AnchorRow {
        tool: "codex",
        scenario: scenario::CREATE_TRUST,
        slot: slot::CONFIRM,
        text: "yes, continue",
        observed_version: "0.155.1",
        evidence: "2026-09-27 Mac 报告 M3（Mac run 20260927-100524；Mac 0.155.1 确认项 `› 1. Yes, continue`，与 Windows `1. Trust and continue` 同槽并存）",
    },
    AnchorRow {
        tool: "kimi",
        scenario: scenario::CREATE_TRUST,
        slot: slot::TITLE,
        text: "trust this folder?",
        observed_version: "2.0.2",
        evidence: "2026-09-27 新建会话探测定案 §4（夹具 create-probe/20260927-100552/p1/p1-conhost-kimi-screen.txt；per-folder，与 HOME 无关）",
    },
    AnchorRow {
        tool: "kimi",
        scenario: scenario::CREATE_TRUST,
        slot: slot::CONFIRM,
        text: "❯ trust this folder",
        observed_version: "2.0.2",
        evidence: "2026-09-27 新建会话探测定案 §4（同上夹具选项行 `❯ Trust this folder`，默认项即信任、Enter 直通；带 ❯ 标记锚定选项行——标题行 `trust this folder?` 是本串的超集子串，不带标记会使 TITLE 单独满足 CONFIRM 合取）。C5 评审 C1 补行：处置判据 TITLE+CONFIRM 同屏，缺本行 kimi 信任框永不可处置",
    },
    // ----- 更新提示（create_update；阻塞框键序红线见 spec §4 第 4 步）-----
    AnchorRow {
        tool: "codex",
        scenario: scenario::CREATE_UPDATE,
        slot: slot::TITLE,
        text: "update available",
        observed_version: "0.156.1",
        evidence: "2026-09-27 新建会话探测定案 §5 实机构造 0.156.1→0.157.1（夹具 create-probe/20260927-100552/p2/p2b-codex-conhost-firstframe.txt；启动即弹，且在信任框之前）",
    },
    AnchorRow {
        tool: "codex",
        scenario: scenario::CREATE_UPDATE,
        slot: slot::CONFIRM,
        text: "1. update now",
        observed_version: "0.156.1",
        evidence: "2026-09-27 新建会话探测定案 §5 键序红线（同上夹具 `› 1. Update now` 为默认项：Enter 禁用、esc 无效，处置 = 字符 '2' Skip）",
    },
    AnchorRow {
        tool: "claude",
        scenario: scenario::CREATE_UPDATE,
        slot: slot::PRESENT,
        text: "update installed · restart to apply",
        observed_version: "2.1.283",
        evidence: "2026-09-27 新建会话探测定案 §5 Mac 自然构造（Mac run 20260927-100524；后台自动更新完成后 idle 屏追加，非阻塞横幅不占锚行、无需处置）",
    },
    // ----- idle 输入框（create_idle；见到本槽锚才进入首句注入）-----
    AnchorRow {
        tool: "claude",
        scenario: scenario::CREATE_IDLE,
        slot: slot::PRESENT,
        text: "? for shortcuts",
        observed_version: "2.1.278",
        evidence: "2026-09-27 新建会话探测定案 §7（夹具 create-probe/20260927-100552/p2/p2b-claude-conhost-idle.txt 状态行 `⏸ manual mode on · ? for shortcuts · ← for agents`）",
    },
    AnchorRow {
        tool: "claude",
        scenario: scenario::CREATE_IDLE,
        slot: slot::PRESENT,
        text: "auto mode on (shift+tab to cycle)",
        observed_version: "2.1.283",
        evidence: "2026-09-27 新建会话探测定案 §7 版本槽（2.1.283 状态行 `⏵⏵ auto mode on (shift+tab to cycle) · ← for agents`；Mac 报告 run 20260927-100524；2026-09-23 账本裁决：版本号不参与筛选，同槽多文案承接）",
    },
    AnchorRow {
        tool: "codex",
        scenario: scenario::CREATE_IDLE,
        slot: slot::PRESENT,
        text: "ask codex to do anything",
        observed_version: "0.156.1",
        evidence: "2026-09-27 新建会话探测定案 §7（夹具 create-probe/20260927-100552/p3/p3a-codex-r2-idle.txt；残留更新横幅不构成 idle 排除条件）",
    },
    AnchorRow {
        tool: "kimi",
        scenario: scenario::CREATE_IDLE,
        slot: slot::PRESENT,
        text: "no session yet",
        observed_version: "2.0.2",
        evidence: "2026-09-27 新建会话探测定案 §7（夹具 create-probe/20260927-100552/p2/p2b-kimi-conhost-idle.txt；新建会话特有锚，兼验确为新会话）",
    },
    AnchorRow {
        tool: "opencode",
        scenario: scenario::CREATE_IDLE,
        slot: slot::PRESENT,
        text: "ask anything",
        observed_version: "1.18.32",
        evidence: "2026-09-27 新建会话探测定案 §7（夹具 create-probe/20260927-100552/p2/p2b-opencode-conhost-idle.txt；首帧即达）",
    },
    // ----- 首装不可处置态（create_onboard；识别 → 「未识别界面」专属失败码）-----
    AnchorRow {
        tool: "claude",
        scenario: scenario::CREATE_ONBOARD,
        slot: slot::TITLE,
        text: "unable to connect to anthropic services",
        observed_version: "2.1.278",
        evidence: "2026-09-27 新建会话探测定案 §6 首装 403 网络墙（夹具 create-probe/20260927-100552/p3/p3iso-claude-firstframe.txt；需真人不可自动处置 → 「未识别界面」兜底）",
    },
    AnchorRow {
        tool: "codex",
        scenario: scenario::CREATE_ONBOARD,
        slot: slot::TITLE,
        text: "sign in with chatgpt",
        observed_version: "0.156.1",
        evidence: "2026-09-27 新建会话探测定案 §6 登录三选屏（夹具 create-probe/20260927-100552/p3/p3iso-codex-r2-dialog1.txt；需真人不可自动处置 → 「未识别界面」兜底）",
    },
    // ----- 兔维斯 hooks 审查框（create_hooks；C8 实机捕获——探测批未及，spec §4.8
    // 阻塞语义实机修正 + 核验式自动信任，用户在场裁决 2026-10-02）-----
    AnchorRow {
        tool: "codex",
        scenario: scenario::CREATE_HOOKS,
        slot: slot::TITLE,
        text: "hooks need review",
        observed_version: "0.160.0",
        evidence: "C8 实机捕获（~/.tuvis/create-evidence/20261002-125609-codex.log 屏读原文；codex 0.160.0，兔维斯 T5 注册的 8 hooks 待审查时阻塞 composer）",
    },
    AnchorRow {
        tool: "codex",
        scenario: scenario::CREATE_HOOKS,
        slot: slot::CONFIRM,
        text: "trust all and continue",
        observed_version: "0.160.0",
        evidence: "C8 实机捕获（同上；选项行 `› 1. Review hooks / 2. Trust all and continue / 3. Continue without trusting`，屏面明示 `esc skip`——处置键序见 run_pipeline 核验分支）",
    },
    // ===== codex 问答面板 footer 锚（2026-10-09 取证批，底料 §7；append-only）=====
    // navigate 段仅多题渲染（单题 footer 三段——对原计划「单题仍含」的实证修正）；
    // submit all↔answer 随全卷未答切换（S1 实测：Q1 已答 Q2 未答时已是 all）
    AnchorRow {
        tool: "codex",
        scenario: scenario::QUESTION,
        slot: slot::Q_FOOTER_NAVIGATE,
        text: "←/→ to navigate questions",
        observed_version: "0.160.0",
        evidence: "codex-q-20261009-s1-q1.txt（2026-10-09 取证批，底料 §7 多帧还原）",
    },
    AnchorRow {
        tool: "codex",
        scenario: scenario::QUESTION,
        slot: slot::Q_FOOTER_SUBMIT_ANSWER,
        text: "enter to submit answer",
        observed_version: "0.160.0",
        evidence: "codex-q-20261009-s3-single.txt（单题三段 footer）",
    },
    AnchorRow {
        tool: "codex",
        scenario: scenario::QUESTION,
        slot: slot::Q_FOOTER_SUBMIT_ALL,
        text: "enter to submit all",
        observed_version: "0.160.0",
        evidence: "codex-q-20261009-s1-q1-after-digit.txt（末题未答词形）",
    },
    // 确认屏点名（设计 §3.6）：0.160.0 活体未复现（未答完 Enter 直接交卷），
    // 词形取设计 §2.2 + openai/codex 源码在档——防御性检测行，命中 = 屏上是确认屏
    AnchorRow {
        tool: "codex",
        scenario: scenario::QUESTION_REVIEW,
        slot: slot::TITLE,
        text: "submit with unanswered questions?",
        observed_version: "0.160.0",
        evidence: "构造词形（设计 §2.2 + 源码），非活体——2026-10-09 取证未复现",
    },
    // ===== codex 命令审批框标题（2026-10-10 诊断批，Ask for approval 档下命令触发；
    //  供 preflight 的「非权限 overlay」识别使用——此框在场时 /permissions 会被吞、
    //  回车=误批准，spec v1.3 §4.1；与 approve.rs prompt_markers 的消息层词形互引，
    //  见 scenario::APPROVE_COMMAND 注）=====
    AnchorRow {
        tool: "codex",
        scenario: scenario::APPROVE_COMMAND,
        slot: slot::TITLE,
        text: "would you like to run the following command",
        observed_version: "0.162.1",
        evidence: "mpd-mpd-e7c-tr111.txt（2026-10-10 诊断批 codex-mode-perm-diag；夹具 mode-perm-20261009/codex-mp-approval-box.txt）",
    },
];

/// 取候选：`(tool, scenario, slot)` 下的**全部**已知文案（**不按版本过滤**）。
///
/// 返回顺序 = 账本顺序（确定性；调用方不应依赖「第一条最可能」）。
pub fn candidates(tool: &str, scenario: &str, slot: &str) -> Vec<&'static AnchorRow> {
    ANCHOR_LEDGER
        .iter()
        .filter(|r| r.tool == tool && r.scenario == scenario && r.slot == slot)
        .collect()
}

/// 账本命中（[`detect`] 的返回）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AnchorHit {
    /// 命中的账本行
    pub row: &'static AnchorRow,
    /// 命中时的屏上行号（首个命中行）
    pub line_index: usize,
}

/// **认屏**：在已小写化的屏读行里找该槽位的任一条已知文案。
///
/// 语义（与模块文档一致）：
/// - 逐行扫，**首个命中**的候选即返回该行索引；同一行若多条候选命中，取 `text`
///   最长者（更具体）；
/// - 全不命中 → `None`（调用方据此拒绝动手 + 点名候选）。
///
/// 调用方传 `lowered`（`lines.iter().map(|l| l.to_lowercase())`）——本模块不做
/// 大小写转换，避免每帧重复分配（屏读在轮询里被高频调用）。
pub fn detect(lowered: &[String], tool: &str, scenario: &str, slot: &str) -> Option<AnchorHit> {
    let cands = candidates(tool, scenario, slot);
    if cands.is_empty() {
        return None;
    }
    for (idx, line) in lowered.iter().enumerate() {
        // 同行多命中 → 取最长（更具体）
        let mut best: Option<&'static AnchorRow> = None;
        for c in &cands {
            if line.contains(c.text) {
                match best {
                    Some(b) if b.text.len() >= c.text.len() => {}
                    _ => best = Some(c),
                }
            }
        }
        if let Some(row) = best {
            return Some(AnchorHit {
                row,
                line_index: idx,
            });
        }
    }
    None
}

/// **找不到时的诊断文案**（本设计最重要的一条可观测性）：点名「在找哪些文案、
/// 本机是什么版本」——上次事故若有这句，定位是 5 分钟而不是两轮走查。
///
/// `observed` = 本机版本（[`crate::inject::approve::cached_cli_version`] 的结果，
/// 探测失败时为 `None`，如实写「未知」）。
pub fn miss_report(tool: &str, scenario: &str, slot: &str, observed: Option<&str>) -> String {
    let cands = candidates(tool, scenario, slot);
    if cands.is_empty() {
        return format!("账本无 {tool}/{scenario}/{slot} 条目（内部表缺失，非终端问题）");
    }
    let list = cands
        .iter()
        .map(|c| format!("「{}」（实测于 {}）", c.text, c.observed_version))
        .collect::<Vec<_>>()
        .join(" / ");
    format!(
        "{tool} 屏上未出现 {scenario}/{slot} 的任一已知文案——已找过：{list}；本机 {tool} 版本={}。\
         多半是该工具改了文案：请用探针 dump 屏面后按账本格式追加一行（append-only，勿改旧行）",
        observed.unwrap_or("未知")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lower(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_lowercase()).collect()
    }

    /// **本次事故的回归锁**：新旧两个 codex footer 变体都必须能认出来
    /// （旧夹具 + 两个新夹具三份真机原文）。
    #[test]
    fn codex_menu_footer_both_variants_recognized() {
        let old = lower(&[
            "  1. Read Only",
            "  Press enter to confirm or esc to go back",
        ]);
        let hit = detect(&old, "codex", scenario::PERMISSION_MENU, slot::FOOTER)
            .expect("旧变体必须仍认得出（老版本工具还在用）");
        assert_eq!(hit.row.text, "press enter to confirm or esc to go back");
        assert_eq!(hit.row.observed_version, "0.154.0");

        let new = lower(&["  1. Read Only", "  enter select · esc back"]);
        let hit = detect(&new, "codex", scenario::PERMISSION_MENU, slot::FOOTER)
            .expect("新变体必须认得出（本次事故的直接修复）");
        assert_eq!(hit.row.text, "enter select · esc back");
        assert_eq!(hit.row.observed_version, "0.156.1");
        assert_eq!(hit.line_index, 1);
    }

    /// **kimi 与 codex 新 footer 前缀相同、后缀不同**——分家必须正确
    /// （`enter select` 是两者共有的前缀；靠 `· esc back` / `· esc cancel` 区分）。
    #[test]
    fn codex_and_kimi_footers_do_not_cross_match() {
        let kimi = lower(&["  ↑↓ navigate · Enter select · Esc cancel"]);
        assert!(
            detect(&kimi, "codex", scenario::PERMISSION_MENU, slot::FOOTER).is_none(),
            "kimi 的 footer 不得被 codex 的候选命中"
        );
        assert!(detect(&kimi, "kimi", scenario::PERMISSION_MENU, slot::FOOTER).is_some());

        let codex = lower(&["  enter select · esc back"]);
        assert!(
            detect(&codex, "kimi", scenario::PERMISSION_MENU, slot::FOOTER).is_none(),
            "codex 的 footer 不得被 kimi 的候选命中"
        );
        assert!(detect(&codex, "codex", scenario::PERMISSION_MENU, slot::FOOTER).is_some());
    }

    /// **不按版本过滤**：本机版本再新，旧文案照样认得出（这是「屏幕证据是主键，
    /// 版本只是备注」的代码面）。反例：若哪天有人加「按版本筛候选」的优化，本测
    /// 会红——旧版本工具的屏读将不可用。
    #[test]
    fn candidates_are_not_filtered_by_version() {
        let c = candidates("codex", scenario::PERMISSION_MENU, slot::FOOTER);
        assert_eq!(c.len(), 2, "两个 footer 变体都必须留在候选里：{c:?}");
    }

    /// **appoint-only 纪律的守卫**：账本里每行的 `evidence` 都必须非空（禁止无出处
    /// 的「手造条目」混入——与夹具红线同源）。
    #[test]
    fn every_row_carries_evidence() {
        for r in ANCHOR_LEDGER {
            assert!(
                !r.evidence.trim().is_empty(),
                "条目缺 evidence（禁止手造）：{r:?}"
            );
            assert!(!r.text.trim().is_empty(), "条目文案为空：{r:?}");
            assert_eq!(
                r.text,
                r.text.to_lowercase(),
                "账本文案必须小写（比较语义单一）：{r:?}"
            );
            assert!(
                !r.observed_version.trim().is_empty(),
                "条目缺 observed_version：{r:?}"
            );
        }
    }

    /// **报错点名候选与本机版本**（可观测性缺口修补）：文案必须含全部候选文案
    /// 与本机版本号，否则「下次一眼定位」不成立。
    #[test]
    fn miss_report_names_candidates_and_version() {
        let msg = miss_report(
            "codex",
            scenario::PERMISSION_MENU,
            slot::FOOTER,
            Some("0.156.1"),
        );
        assert!(
            msg.contains("press enter to confirm or esc to go back"),
            "{msg}"
        );
        assert!(msg.contains("enter select · esc back"), "{msg}");
        assert!(msg.contains("0.156.1"), "必须带上本机版本：{msg}");
        assert!(msg.contains("append-only"), "必须指明追加而非改旧行：{msg}");
        // 版本未知（探测失败）时如实写「未知」，不得假装
        let msg2 = miss_report("codex", scenario::PERMISSION_MENU, slot::FOOTER, None);
        assert!(msg2.contains("未知"), "{msg2}");
    }

    /// 未知工具/场景 → 报错如实说「账本无条目」（内部问题），不误导为终端问题。
    #[test]
    fn miss_report_reports_missing_ledger_entry() {
        let msg = miss_report("nonexistent-tool", "x", "y", Some("1.0.0"));
        assert!(msg.contains("账本无"), "{msg}");
        assert!(msg.contains("非终端问题"), "{msg}");
    }

    /// 同行多候选命中 → 取更长者（更具体）。构造：新 footer 文本含旧文案的
    /// **子串形态**时，应选更长的那个（保证具体性优先）。
    #[test]
    fn longest_candidate_wins_on_same_line() {
        // 构造一条同时含两个候选的行（现实里不会出现，此处验语义）
        let l = lower(&["  press enter to confirm or esc to go back  enter select · esc back"]);
        let hit = detect(&l, "codex", scenario::PERMISSION_MENU, slot::FOOTER).unwrap();
        // 旧文案 42 字符 vs 新文案 23 字符 → 取旧（更长）
        assert_eq!(hit.row.text, "press enter to confirm or esc to go back");
    }

    /// 空屏 / 无锚屏 → None（不空指针、不 panic）。
    #[test]
    fn empty_screen_yields_no_hit() {
        assert!(detect(
            &lower(&[]),
            "codex",
            scenario::PERMISSION_MENU,
            slot::FOOTER
        )
        .is_none());
        assert!(detect(
            &lower(&["普通输出", "• done"]),
            "codex",
            scenario::PERMISSION_MENU,
            slot::FOOTER
        )
        .is_none());
    }

    /// **question.rs 锚点收编的回归锁**（2026-09-23 收编 8 条，ceb2e1d 搁置项）：
    /// 每槽账本**首条**文案必须与收编前的编译期兜底常量**逐字一致**——收编不改
    /// 行为（question.rs 各锚函数 `.first()` 取账本、取不到回落同值常量），账本行
    /// 与兜底值一旦分叉本测即红。真机原文（原大小写）小写化后可认出。
    #[test]
    fn question_anchors_ledger_matches_pre_collection_constants() {
        // (tool, scenario, slot, 收编前常量值)
        let cases: &[(&str, &str, &str, &str)] = &[
            (
                "claude",
                scenario::QUESTION_REVIEW,
                slot::TITLE,
                "review your answers",
            ),
            (
                "claude",
                scenario::QUESTION_REVIEW,
                slot::PRESENT,
                "ready to submit",
            ),
            (
                "claude",
                scenario::QUESTION_REVIEW,
                slot::CONFIRM,
                "submit answers",
            ),
            (
                "claude",
                scenario::QUESTION,
                slot::RECEIPT,
                "user answered claude",
            ),
            (
                "kimi",
                scenario::QUESTION_REVIEW,
                slot::TITLE,
                "ready to submit your answers?",
            ),
            (
                "kimi",
                scenario::QUESTION,
                slot::RECEIPT,
                "collected your answers",
            ),
            ("codex", scenario::QUESTION, slot::RECEIPT, "answered"),
            ("opencode", scenario::QUESTION, slot::RECEIPT, "# questions"),
        ];
        for (tool, scenario, slot, pre_collection) in cases {
            // copied()：AnchorRow 是 'static 引用目标（Copy），避免临时 Vec 在语句末
            // 释放而 row 跨语句借用（E0716）
            let row = candidates(tool, scenario, slot)
                .first()
                .copied()
                .unwrap_or_else(|| panic!("{tool}/{scenario}/{slot} 账本缺条目"));
            assert_eq!(
                row.text, *pre_collection,
                "{tool}/{scenario}/{slot} 账本文案与收编前常量不一致（行为漂移）"
            );
        }
        // 真机原文（原大小写）小写化后可认：claude Review 确认屏三锚
        let review = lower(&[
            "  Review your answers",
            "  Ready to submit your answers?",
            "  1. Submit answers",
        ]);
        assert!(detect(&review, "claude", scenario::QUESTION_REVIEW, slot::TITLE).is_some());
        assert!(detect(&review, "claude", scenario::QUESTION_REVIEW, slot::PRESENT).is_some());
        assert!(detect(&review, "claude", scenario::QUESTION_REVIEW, slot::CONFIRM).is_some());
        // kimi Review 汇总屏副题锚
        assert!(detect(
            &lower(&[
                "  ↑↓ navigate · ↵ confirm",
                "  Ready to submit your answers?"
            ]),
            "kimi",
            scenario::QUESTION_REVIEW,
            slot::TITLE
        )
        .is_some());
        // 四家终态回执各自可认
        let receipts = lower(&[
            "  User answered Claude's questions:",
            "  ● Collected your answers",
            "  • Questions 1/1 answered",
            "  # Questions",
        ]);
        assert!(detect(&receipts, "claude", scenario::QUESTION, slot::RECEIPT).is_some());
        assert!(detect(&receipts, "kimi", scenario::QUESTION, slot::RECEIPT).is_some());
        assert!(detect(&receipts, "codex", scenario::QUESTION, slot::RECEIPT).is_some());
        assert!(detect(&receipts, "opencode", scenario::QUESTION, slot::RECEIPT).is_some());
    }

    /// **「新建会话」四场景锚点回归锁**（Phase C Task C1）：信任框 / 更新框 / idle /
    /// 首装不可处置态，四家逐字锚文案全部可认（原文小写化后）。锚文案与键序以
    /// `2026-09-27 新建会话四家探测定案` §4/§5/§6/§7 为准。
    #[test]
    fn create_scenarios_anchors_hit_verbatim() {
        let hit = |tool: &str, sc: &str, sl: &str, line: &str| {
            detect(&[line.to_lowercase()], tool, sc, sl).is_some()
        };
        // 信任框：claude（标题 + 双选项行都在 CONFIRM 槽）
        assert!(hit(
            "claude",
            scenario::CREATE_TRUST,
            slot::TITLE,
            "Quick safety check: Is this a project you created or one you trust?"
        ));
        assert!(hit(
            "claude",
            scenario::CREATE_TRUST,
            slot::CONFIRM,
            "❯ No, exit"
        ));
        assert!(hit(
            "claude",
            scenario::CREATE_TRUST,
            slot::CONFIRM,
            "Yes, I trust this folder"
        ));
        // codex 双形态：Windows 0.156.1（Folder access）与 Mac 0.155.1（长问句）同槽并存
        assert!(hit(
            "codex",
            scenario::CREATE_TRUST,
            slot::TITLE,
            "Folder access"
        ));
        assert!(hit(
            "codex",
            scenario::CREATE_TRUST,
            slot::TITLE,
            "Do you trust the contents of this directory?"
        ));
        assert!(hit(
            "codex",
            scenario::CREATE_TRUST,
            slot::CONFIRM,
            "1. Trust and continue"
        ));
        assert!(hit(
            "codex",
            scenario::CREATE_TRUST,
            slot::CONFIRM,
            "› 1. Yes, continue"
        ));
        // kimi（per-folder：标题 + 选项行双槽，选项行带 ❯ 标记锚定）
        assert!(hit(
            "kimi",
            scenario::CREATE_TRUST,
            slot::TITLE,
            "Trust this folder?"
        ));
        assert!(hit(
            "kimi",
            scenario::CREATE_TRUST,
            slot::CONFIRM,
            "❯ Trust this folder"
        ));
        // 更新框：codex 实机构造 + claude 非阻塞横幅
        assert!(hit(
            "codex",
            scenario::CREATE_UPDATE,
            slot::TITLE,
            "Update available"
        ));
        assert!(hit(
            "codex",
            scenario::CREATE_UPDATE,
            slot::CONFIRM,
            "1. Update now"
        ));
        assert!(hit(
            "claude",
            scenario::CREATE_UPDATE,
            slot::PRESENT,
            "✔ Update installed · Restart to apply"
        ));
        // idle：claude 双版本同槽多文案（2026-09-23 裁决：版本不参与筛选）
        assert!(hit(
            "claude",
            scenario::CREATE_IDLE,
            slot::PRESENT,
            "? for shortcuts"
        ));
        assert!(hit(
            "claude",
            scenario::CREATE_IDLE,
            slot::PRESENT,
            "auto mode on (shift+tab to cycle)"
        ));
        assert!(hit(
            "codex",
            scenario::CREATE_IDLE,
            slot::PRESENT,
            "Ask Codex to do anything"
        ));
        assert!(hit(
            "kimi",
            scenario::CREATE_IDLE,
            slot::PRESENT,
            "No session yet"
        ));
        assert!(hit(
            "opencode",
            scenario::CREATE_IDLE,
            slot::PRESENT,
            "Ask anything"
        ));
        // 首装不可处置态（识别 → 专属失败码）
        assert!(hit(
            "claude",
            scenario::CREATE_ONBOARD,
            slot::TITLE,
            "Unable to connect to Anthropic services"
        ));
        assert!(hit(
            "codex",
            scenario::CREATE_ONBOARD,
            slot::TITLE,
            "Sign in with ChatGPT"
        ));
        // 兔维斯 hooks 审查框（C8 实机捕获——核验式自动信任，用户裁决 2026-10-02）
        assert!(hit(
            "codex",
            scenario::CREATE_HOOKS,
            slot::TITLE,
            "Hooks need review"
        ));
        assert!(hit(
            "codex",
            scenario::CREATE_HOOKS,
            slot::CONFIRM,
            "2. Trust all and continue"
        ));
        // 既有场景零影响（append-only 基线）
        assert!(!candidates("codex", scenario::PERMISSION_MENU, slot::TITLE).is_empty());
    }

    /// codex 问答 footer 三槽位（2026-10-09 取证批定案）：navigate 段仅多题渲染
    /// （单题 footer 三段——对原计划「单题仍含」的实证修正）+ submit answer/all
    /// 双词形按全卷未答切换（S1 实测：Q1 已答 Q2 未答时已是 all）。append-only，
    /// evidence 指向取证批 dump。
    #[test]
    fn codex_question_footer_slots_match_live_dump() {
        // 多题四段 · submit answer 词形（全卷只剩当前题未答）
        let multi_answer = lower(&[
            "  tab to add notes | enter to submit answer | ←/→ to navigate questions | esc to interrupt",
        ]);
        assert!(detect(
            &multi_answer,
            "codex",
            scenario::QUESTION,
            slot::Q_FOOTER_NAVIGATE
        )
        .is_some());
        assert!(detect(
            &multi_answer,
            "codex",
            scenario::QUESTION,
            slot::Q_FOOTER_SUBMIT_ANSWER
        )
        .is_some());
        assert!(
            detect(
                &multi_answer,
                "codex",
                scenario::QUESTION,
                slot::Q_FOOTER_SUBMIT_ALL
            )
            .is_none(),
            "answer 与 all 互斥词形，不得交叉命中"
        );
        // 多题四段 · submit all 词形（S1 实测：Q1 已答 Q2 未答时已是 all）
        let multi_all = lower(&[
            "  tab to add notes | enter to submit all | ←/→ to navigate questions | esc to interrupt",
        ]);
        assert!(detect(
            &multi_all,
            "codex",
            scenario::QUESTION,
            slot::Q_FOOTER_SUBMIT_ALL
        )
        .is_some());
        assert!(
            detect(
                &multi_all,
                "codex",
                scenario::QUESTION,
                slot::Q_FOOTER_SUBMIT_ANSWER
            )
            .is_none(),
            "all 与 answer 互斥词形，不得交叉命中"
        );
        // 单题三段（取证实测：无 navigate 段）
        let single = lower(&["  tab to add notes | enter to submit answer | esc to interrupt"]);
        assert!(
            detect(
                &single,
                "codex",
                scenario::QUESTION,
                slot::Q_FOOTER_NAVIGATE
            )
            .is_none(),
            "单题 footer 无 navigate 段，navigate 锚不得命中"
        );
        assert!(detect(
            &single,
            "codex",
            scenario::QUESTION,
            slot::Q_FOOTER_SUBMIT_ANSWER
        )
        .is_some());
    }

    /// codex 确认屏点名（设计 §3.6）：未答完确认屏 TITLE 锚——0.160.0 活体取证
    /// 未复现该屏（直接交卷），本行按设计 §2.2 词形 + 源码在档入账作防御性检测，
    /// evidence 标注「构造词形，非活体」。
    #[test]
    fn codex_confirm_screen_title_anchor() {
        let confirm = lower(&["  Submit with unanswered questions?"]);
        assert!(detect(&confirm, "codex", scenario::QUESTION_REVIEW, slot::TITLE).is_some());
    }

    /// codex 权限/模式切换回执行锚（2026-10-09 风险预测试批，底料 §1）：
    /// 0.160.0 实际词形 `• Permission selection requested: <标签>`——替换
    /// 0.154 旧锚的判定职责（旧行 append-only 保留兼容）。
    #[test]
    fn codex_permission_receipt_anchor_0160() {
        let hit = |line: &str| {
            detect(
                &[line.to_lowercase()],
                "codex",
                scenario::PERMISSION_MENU,
                slot::RECEIPT,
            )
            .is_some()
        };
        assert!(hit("• Permission selection requested: Read Only"));
        assert!(hit(
            "• Permission selection requested: Ask for approval (non-admin sandbox)"
        ));
        assert!(hit("• Permission selection requested: Approve for me"));
        // Full Access 二阶段确认后的回执行与普通切换**同词形**（底料 §3-f 实证：
        // 确认 1 后打 `… requested: Full Access`）——不另立行，本断言即覆盖。
        assert!(hit("• Permission selection requested: Full Access"));
        // 负例：菜单标题 / 菜单项行 / 题号头类不误命中
        assert!(!hit("Update Model Permissions"));
        assert!(!hit("1. Read Only"));
        assert!(!hit("  Question 1/2 (2 unanswered)"));
    }

    /// P2-1 终审：账本 RECEIPT 新行 text 与 mode.rs 消费侧锚字符串**同源单点**——
    /// 两处引用同一常量 [`CODEX_PERMISSION_RECEIPT_ANCHOR`]，本测试把对齐钉死
    /// （还原动作：任何一侧改回内联字面量 / 常量改词形未同步消费侧 → 本测试先红，
    /// mode.rs 的 `permission_receipt_verified_dual_word_forms` 会同步红）。
    #[test]
    fn codex_permission_receipt_anchor_row_binds_mode_rs_predicate() {
        let row = ANCHOR_LEDGER
            .iter()
            .find(|r| {
                r.tool == "codex"
                    && r.scenario == scenario::PERMISSION_MENU
                    && r.slot == slot::RECEIPT
                    && r.observed_version == "0.160.0"
            })
            .expect("0.160.0 RECEIPT 词形行在账（append-only）");
        assert_eq!(
            row.text, CODEX_PERMISSION_RECEIPT_ANCHOR,
            "账本行 text 引用单点常量（不内联字面量）"
        );
        assert_eq!(
            crate::inject::mode::CODEX_PERMISSION_RECEIPT_ANCHOR,
            CODEX_PERMISSION_RECEIPT_ANCHOR,
            "mode.rs 消费侧（事件行解析锚步 / 回执核验新词形）re-export 同一常量——消费侧不另立第二份词形真源"
        );
    }

    // ==== 2026-10-10 诊断批 G3：codex 命令审批框标题锚 ====

    /// **G3 审批框标题锚 × 活体夹具**：0.162.1 审批框在屏（mpd-mpd-e7c-tr111 活体
    /// dump 提取，夹具同源）必须命中 `approve_command/TITLE`；idle/busy 主屏
    /// （composer 在场，无审批框）不得误命中。
    #[test]
    fn codex_approval_box_title_anchor_recognized_on_live_fixture() {
        // 正例：审批框活体夹具（程序化提取，非手抄）
        let raw = include_str!(concat!(
            "../../tests/fixtures/mode-perm-20261009/",
            "codex-mp-approval-box.txt"
        ));
        let screen: Vec<String> = raw
            .lines()
            .filter(|l| !l.starts_with("# "))
            .map(|l| l.trim_end_matches('\r').to_lowercase())
            .collect();
        let hit = detect(&screen, "codex", scenario::APPROVE_COMMAND, slot::TITLE)
            .expect("审批框标题锚必须命中活体夹具");
        assert_eq!(hit.row.text, "would you like to run the following command");
        assert_eq!(hit.row.observed_version, "0.162.1");

        // 负例：idle / busy 主屏（composer 在场）不误命中
        for name in [
            include_str!(concat!(
                "../../tests/fixtures/mode-perm-20261009/",
                "codex-mp-idle-composer.txt"
            )),
            include_str!(concat!(
                "../../tests/fixtures/mode-perm-20261009/",
                "codex-mp-busy-composer.txt"
            )),
        ] {
            let screen: Vec<String> = name
                .lines()
                .filter(|l| !l.starts_with("# "))
                .map(|l| l.trim_end_matches('\r').to_lowercase())
                .collect();
            assert!(
                detect(&screen, "codex", scenario::APPROVE_COMMAND, slot::TITLE).is_none(),
                "idle/busy 主屏不得误判为审批框"
            );
        }
    }
}
