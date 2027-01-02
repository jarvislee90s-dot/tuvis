use rusqlite::{Connection, OptionalExtension};

/// 初始化基础数据库 schema；部分增量表由独立迁移事务创建。
///
/// M4：撞锁（`DatabaseBusy`）不再内部 panic——让调用方的有界重试内核决定恢复或诚实失败。
/// 全部语句 `IF NOT EXISTS` 幂等，整批重试安全。
pub fn init(conn: &Connection) -> Result<(), rusqlite::Error> {
    conn.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS session_status_cache (
            session_id    TEXT PRIMARY KEY,
            agent_type    TEXT NOT NULL,
            status        TEXT NOT NULL,
            last_seen     TEXT NOT NULL,
            previous_status TEXT
        );
        CREATE TABLE IF NOT EXISTS settings (
            key   TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS extensions (
            id          TEXT PRIMARY KEY,
            kind        TEXT NOT NULL,
            name        TEXT NOT NULL,
            description TEXT,
            source_path TEXT NOT NULL,
            source_url  TEXT,
            version     TEXT,
            tags        TEXT,
            suite       TEXT,
            source_tool TEXT,
            is_native   INTEGER NOT NULL DEFAULT 0,
            installed_at TEXT NOT NULL,
            updated_at  TEXT NOT NULL,
            manifest_path TEXT,
            permissions TEXT,
            min_runtime TEXT
        );
        CREATE TABLE IF NOT EXISTS extension_assignments (
            id            TEXT PRIMARY KEY,
            extension_id  TEXT NOT NULL,
            agent_tool_id TEXT NOT NULL,
            sub_agent_id  TEXT,
            enabled       INTEGER NOT NULL DEFAULT 1,
            link_status   TEXT NOT NULL DEFAULT 'missing',
            assigned_at   TEXT NOT NULL,
            UNIQUE(extension_id, agent_tool_id, sub_agent_id)
        );
        CREATE TABLE IF NOT EXISTS agent_tools (
            id                TEXT PRIMARY KEY,
            name              TEXT NOT NULL,
            process_name      TEXT NOT NULL,
            base_dir          TEXT NOT NULL,
            hook_supported    INTEGER NOT NULL DEFAULT 0,
            hook_event_case   TEXT NOT NULL DEFAULT 'none',
            mcp_format        TEXT NOT NULL DEFAULT 'json',
            detected          INTEGER NOT NULL DEFAULT 0,
            enabled           INTEGER NOT NULL DEFAULT 1
        );
        CREATE TABLE IF NOT EXISTS sub_agents (
            id            TEXT PRIMARY KEY,
            name          TEXT NOT NULL,
            agent_tool_id TEXT NOT NULL,
            config_path   TEXT NOT NULL,
            format        TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS presets (
            id          TEXT PRIMARY KEY,
            name        TEXT NOT NULL,
            description TEXT NOT NULL DEFAULT '',
            scope       TEXT NOT NULL DEFAULT 'universal',
            bound_tool  TEXT,
            created_at  TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS preset_items (
            id           TEXT PRIMARY KEY,
            preset_id    TEXT NOT NULL,
            extension_id TEXT NOT NULL,
            kind         TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS preset_applications (
            id            TEXT PRIMARY KEY,
            preset_id     TEXT NOT NULL,
            agent_tool_id TEXT NOT NULL,
            sub_agent_id  TEXT,
            applied_at    TEXT NOT NULL,
            active        INTEGER NOT NULL DEFAULT 1
        );
        CREATE TABLE IF NOT EXISTS resource_bindings (
            extension_id    TEXT PRIMARY KEY,
            exclusive_tools TEXT NOT NULL,
            reason          TEXT,
            updated_at      TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS tool_residents (
            tool_id       TEXT NOT NULL,
            extension_id  TEXT NOT NULL,
            PRIMARY KEY (tool_id, extension_id)
        );
        CREATE TABLE IF NOT EXISTS tool_base_snapshots (
            tool_id          TEXT PRIMARY KEY,
            active_preset_id TEXT,
            created_at       TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS tool_base_snapshot_items (
            tool_id       TEXT NOT NULL,
            extension_id  TEXT NOT NULL,
            kind          TEXT NOT NULL,
            origin        TEXT NOT NULL,
            PRIMARY KEY (tool_id, extension_id)
        );
        CREATE TABLE IF NOT EXISTS stash_journal (
            id            INTEGER PRIMARY KEY AUTOINCREMENT,
            tool_id       TEXT NOT NULL,
            skill_name    TEXT NOT NULL,
            stashed_path  TEXT NOT NULL,
            original_path TEXT NOT NULL,
            created_at    TEXT NOT NULL,
            restored_at   TEXT
        );
        CREATE TABLE IF NOT EXISTS unread_sessions (
            tool_id          TEXT NOT NULL,
            session_id       TEXT NOT NULL,
            -- 实例限定键（H05/H07）：非 DSH 一律空串；DSH 为已核验实例 ID——
            -- 同 ID 跨实例的未读行互不覆盖（空串参与主键，旧行为逐字保留）
            instance_key     TEXT NOT NULL DEFAULT '',
            project_name     TEXT NOT NULL DEFAULT '',
            title            TEXT,
            last_message     TEXT,
            turned_green_at  INTEGER NOT NULL,
            expires_at       INTEGER NOT NULL,
            PRIMARY KEY (tool_id, session_id, instance_key)
        );
        CREATE TABLE IF NOT EXISTS unread_read_tombstones (
            tool_id       TEXT NOT NULL,
            session_id    TEXT NOT NULL,
            -- 同上：空串 = 非 DSH（旧行为）；DSH 为实例 ID
            instance_key  TEXT NOT NULL DEFAULT '',
            read_at       INTEGER NOT NULL,
            PRIMARY KEY (tool_id, session_id, instance_key)
        );
        CREATE TABLE IF NOT EXISTS heartbeat_observations (
            pid           INTEGER PRIMARY KEY,
            tool_id       TEXT NOT NULL,
            session_id    TEXT NOT NULL,
            last_seen_at  INTEGER NOT NULL
        );
        -- T3（手工验收修复批）：审批等待持久标记——hook 审批进入事件写入、清除事件/会话
        -- 消失删除；状态链接入（adapter/mod.rs）据此强制 Waiting。不用 30s TTL 事件文件
        -- 承载等待态（事件文件只是触发器，等待是一等持久信号，issue #74 根因①）
        CREATE TABLE IF NOT EXISTS approval_wait_marks (
            tool_id       TEXT NOT NULL,
            session_id    TEXT NOT NULL,
            ts            INTEGER NOT NULL,
            summary       TEXT,
            PRIMARY KEY (tool_id, session_id)
        );
        -- T8（手工验收修复批·批次乙）：问题等待持久标记——AskUserQuestion 的 PreToolUse
        -- hook 事件写入、清除事件/会话消失删除；叠加层同样强制 Waiting。**与
        -- approval_wait_marks 严格分表**（硬约束：问题标记不得触发审批红卡、审批标记
        -- 不得触发问答卡——分表使两类标记在 DAO 层天然隔离，隔离用例见 server.rs /
        -- adapter/mod.rs tests）。payload = 事件携带的 tool_input 原文 JSON（questions
        -- 载荷随标记落库，问答端点据此出卡；helper 问答通道 64KB 上限同源约束）
        CREATE TABLE IF NOT EXISTS question_wait_marks (
            tool_id       TEXT NOT NULL,
            session_id    TEXT NOT NULL,
            ts            INTEGER NOT NULL,
            summary       TEXT,
            payload       TEXT,
            instance_id   TEXT,
            -- T9 fix round 2：问卷**代际起点**（创建当前 instance_id 的事件 ts），
            -- 与「最近一次 Mark 时间」ts 分开。迟到 Clear 跨过代际边界但较新行
            -- 因 ts > clear.ts 被保留时，必须在同事务轮换 instance_id，否则旧
            -- anchor 仍可匹配同内容新卷。NULL = 老库未知代际，保守按「早于任意
            -- Clear」处理（见 DAO 有界 Clear 分支）。
            generation_ts INTEGER,
            PRIMARY KEY (tool_id, session_id)
        );
        -- T9（Clear/Mark 单事务事件序）：无行 Clear 的持久水位表。**按 session_id
        -- 分键**——Clear 事件可能与 (tool, session) 行尚未配对（或本来就没有行），
        -- 水位必须独立于标记行存在，跨扫描/跨重启仍生效。缺行（NULL）= 从未 Clear，
        -- **绝不能读成水位 0**（否则 0 会吞掉事件 ts >= 0 的正常 Mark——采集域教训）。
        -- 【P1 跨标签/跨刷新投递所有权】宿主侧**原子 attempt 认领**：
        -- 每 (session_id, anchor) 至多一条未结算记录；认领 = INSERT ... WHERE NOT
        -- EXISTS(未结算行) 的单条 CAS。它替代不可靠的 localStorage 覆盖语义：
        -- B 无法覆盖 A 的记录，只有持有同一 attempt_id 的请求能结算。
        -- state: 'inflight'（已认领未结算）/ 'settled'（终态，允许新 attempt）。
        -- **进程重启后 inflight 行仍在** → GET 报 submissionPending，刷新不得重放；
        -- 需人工在终端核对后由宿主明确终态（或用户重新加载后按明确零写回执）收敛。
        CREATE TABLE IF NOT EXISTS question_submit_attempts (
            session_id  TEXT NOT NULL,
            anchor      TEXT NOT NULL,
            attempt_id  TEXT NOT NULL,
            state       TEXT NOT NULL,
            ts          INTEGER NOT NULL,
            PRIMARY KEY (session_id, anchor)
        );
        CREATE TABLE IF NOT EXISTS question_wait_clear_watermarks (
            session_id    TEXT PRIMARY KEY,
            ts            INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS inject_queue (
            id            INTEGER PRIMARY KEY AUTOINCREMENT,
            session_id    TEXT NOT NULL,
            agent_type    TEXT NOT NULL,
            device_id     TEXT NOT NULL,
            device_name   TEXT NOT NULL,
            content       TEXT NOT NULL,
            enqueued_at   INTEGER NOT NULL,
            sent_at       INTEGER,
            failed_reason TEXT,
            action_id     TEXT,
            identity_source TEXT NOT NULL DEFAULT 'unknown',
            frozen_reason TEXT,
            -- Task 7a 兼容行（OpenCode 无 actionId / 其它 CLI）的投递证据：
            -- 新行显式写 'ready'；已发送 sent/submitted；确定未发 not_sent（终态，不重投）；
            -- NULL = 旧行或结果未知，均不得默认 ready。进行中的认领 token 放在
            -- frozen_reason='compat_dispatching:<token>'，与兼容投递证据配套。
            compat_delivery TEXT,
            -- 独立派发 hold（2026-12-03 裁决）：升级期仅从已验证
            -- opencode_action_arbitration 的正整数 legacy_queue_id 精确关联物化。
            -- 普通 CLI 热路径只读本列，不查任何 OpenCode 旁表；hold 行拒绝普通
            -- 派发/结算/撤回，但不改工具、正文、身份或既有终态。
            dispatch_hold TEXT,
            held_reason   TEXT,
            -- R01（2026-11-26 第二轮 review 修复）：持久化派发状态。
            -- dispatch_reserved_at 非 NULL = 该行已被某次派发**占位**（正文写入前落库，
            -- 不可被自动路径重领）；recovery_reason 非 NULL = 正文可能已写入但落账失败 /
            -- 结果待人工核对（如 sent_persist_failed）。两者都排除在 pending 之外，
            -- 但行仍须可见（/session-queue 返回 reserved/unknown 状态），并阻塞同会话
            -- 后继（不得跳过它派下一条）。NULL = 未占位、无待核对（老行/正常行）。
            --
            -- dispatch_token = **占位所有权标识**（每次认领生成新的随机串，与
            -- dispatch_reserved_at 同一条 UPDATE 写入）。结算（Held/Failed/Deferred/
            -- recovery）必须带同一 token 做条件更新：CAS 输家（没占到）不得清掉
            -- 赢家的占位——否则赢家已写入的正文会在重启后回到 pending 被重发。
            dispatch_reserved_at INTEGER,
            dispatch_token        TEXT,
            recovery_reason       TEXT
        );
        CREATE INDEX IF NOT EXISTS idx_inject_queue_session ON inject_queue(session_id, id);
        -- R02（2026-11-26 第二轮 review 修复）：**跨进程接力屏障**（每会话至多一行）。
        -- 语义 = 「本会话已派发 item_id 这一条，下一个自动接力必须等它开启的回合自然
        -- 结束」。进程重启后从本表恢复内存闸门——没有它，重启会把「B 已派出但还没观察
        -- 到 B 的回合起跑」忘掉，在同一个可输入快照上把 C 提前派出去。
        --
        -- phase：
        --   awaiting_turn_start = 派发已落账，但尚未观察到该条开启的回合起跑
        --                         （任何自动唤醒路径都不得派后继）；
        --   awaiting_terminal   = 已观察到该条回合起跑（派发提交之后启动的扫描派生的
        --                         运行事件），等它的自然终态（当前口径 = 可输入态 +
        --                         无编号选项对话框；Waiting 的收紧属 R03）才放行下一条。
        -- dispatch_scan_epoch = 最近一次派发提交时的 scan_bus 扫描纪元边界（F01 语义：
        --   running/terminal 事件必须严格晚于它，才算「该条派发之后」的证据）。
        -- agent_type = 被保护条目的工具标识（事件归属校验：同 session_id 但不同工具
        --   的会话（id 只在工具内唯一）的事件不得推进本屏障）。
        -- boot_id = 写入该行的**进程代际**（`inject::queue::process_boot_id`）。进程代际
        --   不同 → 新进程的任意一次扫描都算「提交之后」（扫描纪元在后代进程里从低值
        --   重新计数，跨代比较纪元无意义）；同代才严格比较 epoch。
        -- committed = 0 = **占位预写**（claim 时写入，正文尚未提交；重启后必须阻止后继
        --   且不得被事件推进）；1 = 正文已提交（可被事件推进到 awaiting_terminal）。
        -- updated_at = 最后一次写入的墙钟毫秒（只作运维观察，不参与任何判定）。
        CREATE TABLE IF NOT EXISTS inject_relay_barriers (
            session_id          TEXT PRIMARY KEY,
            item_id             INTEGER NOT NULL,
            phase               TEXT NOT NULL CHECK(phase IN ('awaiting_turn_start','awaiting_terminal')),
            dispatch_scan_epoch INTEGER NOT NULL,
            agent_type          TEXT NOT NULL,
            boot_id             TEXT NOT NULL,
            committed           INTEGER NOT NULL DEFAULT 0,
            -- target_pid = 本次派发目标的进程 pid（R03-3 / Major 1）。
            -- 为什么需要：会话行（id）可能被宿主改绑/重连到新进程；屏障若只按
            -- session_id 匹配，旧进程回合的起跑/终态会被当成新进程回合的证据，
            -- 从而提前放行后继。0 = 不可核验（老行 / 事件路径拿不到快照 pid）→
            -- 一律不推进、不放行（保守）。
            target_pid          INTEGER NOT NULL DEFAULT 0,
            -- pending_turn_epoch = 「正文提交之前」就已观测到的回合起跑证据（扫描纪元）。
            -- 为什么需要：显式/自动派发的正文写入可能耗时（Esc + 等停 + 注入），
            -- 期间新扫描已经看到该条回合起跑。若只记录「提交之后」的事件，这条证据就
            -- 丢了，屏障会停在 awaiting_turn_start → 后继永久卡死。提交时用它决定
            -- 初始 phase 并立即清空（见 `commit_barrier_conn`）。
            pending_turn_epoch   INTEGER,
            updated_at          INTEGER NOT NULL,
            -- R02 follow-up：真实 turn / dispatch / channel 才是归属键；PID/epoch 仅辅助。
            previous_turn_id    TEXT,
            target_turn_id      TEXT,
            pending_turn_id     TEXT,
            source_channel      TEXT NOT NULL DEFAULT '',
            dispatch_action_id  TEXT NOT NULL DEFAULT ''
        );
        -- ===== OpenCode 跨通道持久仲裁（native / legacy） =====
        -- 专属表/索引不在主 schema 批里建：既有同名对象形状未验证前不得做 DDL。
        -- 仅当对象不存在时由本函数末尾引导创建；形状校验与索引/触发器由 migrate
        -- 的 OpenCode 专属故障域在验证后处理。
        -- ===== Codex Desktop IPC：持久动作账本 =====
        -- 每个远程控制动作（普通消息/两类审批/阻塞问答）一行，FIFO 按 seq（AUTOINCREMENT，
        -- 不按毫秒时间戳/随机 UUID）；state ∈ queued/reserved/accepted/rejected/unknown/cancelled。
        -- queued_text 仅普通待发消息保存**原文**（派发后清空；来源标记在派发时恰好组装一次）；
        -- 审批答案只存 payload_hash，不存答案原文。receipt_json 是 ActionReceipt 的 camelCase
        -- JSON。compat_* 三列是 PR #117 兼容兜底的持久 fence（compat_outstanding=1 期间该
        -- Thread 队列不接力）；compat_rollout_path/compat_rollout_baseline/compat_wire_hash 是
        -- 只读核对（reconcile）的证据字段，随 fence 持久保存、跨热重启与应用重启有效。
        -- barrier_force_released_at 是人工解除屏障的时间戳（可空）：非 NULL = 已被人工解除，
        -- 全部置屏障写点带同名单调性守卫不回置。
        -- 撤回 = CAS queued→cancelled，**保留行作墓碑**（已撤 actionId 重放据此拒绝，不重发）。
        CREATE TABLE IF NOT EXISTS codex_actions (
            seq                     INTEGER PRIMARY KEY AUTOINCREMENT,
            action_id               TEXT UNIQUE NOT NULL,
            device_id               TEXT NOT NULL,
            device_name             TEXT NOT NULL,
            thread_id               TEXT NOT NULL,
            kind                    TEXT NOT NULL,
            request_key             TEXT,
            context_token           TEXT,
            payload_hash            TEXT NOT NULL,
            client_message_id       TEXT NOT NULL,
            state                   TEXT NOT NULL,
            route                   TEXT NOT NULL DEFAULT 'none',
            -- 异步答案的冻结路径；NULL 仅表示升级前的空闲答题动作。
            async_answer_route      TEXT,
            queued_text             TEXT,
            created_at              INTEGER NOT NULL,
            updated_at              INTEGER NOT NULL,
            receipt_json            TEXT,
            compat_outstanding      INTEGER NOT NULL DEFAULT 0,
            compat_message_id       TEXT,
            compat_turn_id          TEXT,
            compat_rollout_path     TEXT,
            compat_rollout_baseline INTEGER,
            compat_wire_hash        TEXT,
            barrier_force_released_at INTEGER,
            -- H01：原动作捕获的效果归属（probe_key/包 SHA/规则）；只在准确效果确认
            -- 后结算一次，结算即清空（不猜当前目标）。
            effect_probe_key      TEXT,
            effect_package_sha256 TEXT,
            effect_rule_version   INTEGER,
            -- 签名开关的登记时冻结值（1 = 正文已带 `[mobile 花名]` 签名）。
            -- NULL = 本列上线前登记的旧行：按升级前语义（恒带签名）派发。
            signature_applied       INTEGER,
            -- C03（2026-12-03）：reserve 时把 queued_text/签名事实**原值拷贝**到冻结列
            -- （queued_text 仍在派发时清零，保持既有视图语义）。reserve 之后若「零写
            -- 回队」持久事务失败/进程退出，原文与签名事实仍可从本列恢复；仅成功的
            -- 持久事务（回队成 queued）才清空。旧行 NULL = 升级前 reserve、无冻结副本。
            frozen_text             TEXT,
            frozen_signature_applied INTEGER,
            -- C03：零写证据（writer 已证实首字节前退出）。非 NULL = 本次派发确证零写、
            -- 原载荷须回队；重启恢复只认这份**持久证据**才自动恢复待发。仅在回队成功
            -- 或转 unknown 的终态收尾时清除；缺冻结原文时保守转 unknown（屏障保留）。
            zero_write_at           INTEGER,
            zero_write_reason       TEXT,
            -- C02（R05 残留收口）：优先处理「停止尝试」的持久占有状态机。占有在
            -- **首次可能写出 interrupt 之前** CAS 落库（claim），覆盖「writer 已接收/
            -- 写出帧后 handler 被取消/服务退出」的事后记录盲窗——同 actionId 重放读到
            -- 占有/未知记录不得再次发停止帧。
            -- stop_attempt_state：NULL（未占有，含 C02 前旧行）| 'claimed'（已占有、
            -- 结果未知）| 'released'（首写前明确零投递，允许显式新尝试）。
            stop_attempt_state     TEXT,
            -- 停止尝试的未知结果 reason_code（C02 起由 claimed 占有的结果升级写入；
            -- 旧行形态：state 为 NULL 且本列非 NULL = C02 前已记录的未知结果，读侧
            -- 兼容识别为 Unknown——重放同样不再发停止帧）。
            stop_attempt_reason     TEXT
        );
        -- 一个 start-turn 的持久成员映射；正文逐成员冻结，回执归属保持原 action。
        CREATE TABLE IF NOT EXISTS codex_send_batch_members (
            member_id TEXT PRIMARY KEY,
            leader_id TEXT NOT NULL,
            wire_text TEXT NOT NULL,
            signature_applied INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_codex_send_batch_leader
            ON codex_send_batch_members(leader_id);
        -- 原动作所有收敛路径（包括重启恢复、迟到回执）在同一 SQL 事务传播。
        -- 只有 canonical action 持有 Turn 屏障，成员通过映射核对或解除屏障。
        CREATE TRIGGER IF NOT EXISTS codex_send_batch_settle
        AFTER UPDATE OF state, receipt_json ON codex_actions
        WHEN NEW.state IN ('accepted', 'unknown', 'rejected')
          AND EXISTS (SELECT 1 FROM codex_send_batch_members WHERE leader_id=NEW.action_id)
        BEGIN
            UPDATE codex_actions SET state=NEW.state, route=NEW.route,
                receipt_json=CASE WHEN NEW.receipt_json IS NULL THEN NULL
                    ELSE json_set(NEW.receipt_json, '$.actionId', action_id) END,
                updated_at=NEW.updated_at
            WHERE action_id IN (SELECT member_id FROM codex_send_batch_members
                WHERE leader_id=NEW.action_id AND member_id<>NEW.action_id);
        END;

        CREATE INDEX IF NOT EXISTS idx_codex_actions_thread_state_seq
            ON codex_actions(thread_id, state, seq);
        -- partial index 只收「调度/对账关心的行」，随 migrate 幂等重放补建到老库。
        -- ① 兼容屏障/Turn 绑定在册行（周期对账枚举 + thread 内屏障/fence 查询共用）
        CREATE INDEX IF NOT EXISTS idx_codex_actions_compat_outstanding
            ON codex_actions(thread_id, seq) WHERE compat_outstanding = 1;
        -- ② queued 普通消息（对账枚举的第二分支；与 thread_state_seq 索引互补）
        CREATE INDEX IF NOT EXISTS idx_codex_actions_queued_send
            ON codex_actions(thread_id, seq) WHERE state = 'queued' AND kind = 'send';
        -- ③ Turn 顺序绑定行（路由器重启重建输入）
        CREATE INDEX IF NOT EXISTS idx_codex_actions_turn_binding
            ON codex_actions(route, state, seq) WHERE compat_outstanding = 1;
        -- ④ 终态行墓碑化候选（保留清理的批量分批选择：updated_at 范围 SEEK + LIMIT 早停）
        CREATE INDEX IF NOT EXISTS idx_codex_actions_terminal_retention
            ON codex_actions(updated_at)
            WHERE state IN ('accepted', 'rejected', 'cancelled') AND compat_outstanding = 0;
        -- ZCode 官方桥控制动作账本（生产计划 T3）。只存去重与终态所需的最小面：
        -- 正文/答案/JWT/URL 一律不落库（正文只以 sha256 payload_hash 参与幂等判定）。
        -- action_id 是幂等键：同 id 同哈希同设备同会话 → 返回既有回执、零重发；
        -- 任一不同 → action_payload_conflict（跨设备同 id 绝不泄漏旧回执）。
        -- state 写前即 'reserved'（DB 专用的「已预留未落账」，回执一律映射为保守
        -- unknown）：崩溃/重启后重放只返回 unknown，不再派发；只有 reserved 行能被
        -- 第一次 finish 改写（CAS），终态行绝不被第二次 finish 覆盖。
        -- summary 只存审计摘要（类别 + 字数/选项数），同样不含正文。
        CREATE TABLE IF NOT EXISTS zcode_send_queue (
            seq INTEGER PRIMARY KEY AUTOINCREMENT,
            request_id TEXT NOT NULL UNIQUE,
            item_id TEXT NOT NULL UNIQUE,
            payload_hash TEXT NOT NULL,
            request_input_hash TEXT,
            device_id TEXT NOT NULL,
            session_id TEXT NOT NULL,
            device_name TEXT NOT NULL,
            workspace_path TEXT NOT NULL,
            workspace_identity TEXT,
            prepared TEXT NOT NULL,
            receipt_queue_version INTEGER NOT NULL,
            receipt_position INTEGER NOT NULL,
            created_at INTEGER NOT NULL DEFAULT 0,
            priority_request TEXT,
            dispatch_action_id TEXT,
            dispatch_target TEXT,
            receipt TEXT,
            result_type TEXT,
            predecessor_evidence TEXT,
            draft TEXT,
            state TEXT NOT NULL DEFAULT 'queued',
            item_version INTEGER NOT NULL DEFAULT 1
        );
        CREATE TABLE IF NOT EXISTS zcode_queue_state (
            session_id TEXT PRIMARY KEY,
            version INTEGER NOT NULL DEFAULT 0,
            auto_drain INTEGER NOT NULL DEFAULT 1,
            pause_reason TEXT,
            -- ZCode 专用接力的实际宿主前序：仅 input/execution/revision/generation
            -- 关联事实，不含正文。NULL = 未观测到前序；缺事实不得猜成成功。
            previous_turn_active TEXT,
            previous_turn_terminal TEXT,
            previous_turn_reviewed TEXT
        );
        CREATE TABLE IF NOT EXISTS zcode_queue_operations (
            request_id TEXT PRIMARY KEY,
            kind TEXT NOT NULL DEFAULT 'edit',
            payload_hash TEXT,
            stop_action_id TEXT,
            send_action_id TEXT,
            expected_execution_id TEXT,
            confirm_stop INTEGER NOT NULL DEFAULT 0,
            stop_claimed INTEGER NOT NULL DEFAULT 0,
            stop_reviewed INTEGER NOT NULL DEFAULT 0,
            stop_generation INTEGER,
            result_version INTEGER,
            operation_state TEXT NOT NULL DEFAULT 'in_flight',
            operation_receipt TEXT,
            device_name TEXT NOT NULL DEFAULT '',
            device_id TEXT NOT NULL,
            item_id TEXT NOT NULL,
            expected_version INTEGER NOT NULL,
            draft TEXT,
            expires_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_zcode_send_queue_active ON zcode_send_queue(session_id,seq) WHERE state IN ('queued','dispatching','unknown');
        CREATE INDEX IF NOT EXISTS idx_zcode_queue_edits_expiry ON zcode_queue_operations(expires_at) WHERE kind='edit' AND draft IS NOT NULL;
        CREATE INDEX IF NOT EXISTS idx_zcode_queue_priority ON zcode_queue_operations(item_id,operation_state) WHERE kind='priority';
        CREATE TRIGGER IF NOT EXISTS zcode_queue_request_guard BEFORE INSERT ON zcode_send_queue
        WHEN EXISTS (SELECT 1 FROM zcode_queue_operations WHERE request_id=NEW.request_id)
        BEGIN SELECT RAISE(ABORT, 'queue request conflict'); END;
        CREATE TRIGGER IF NOT EXISTS zcode_operation_request_guard BEFORE INSERT ON zcode_queue_operations
        WHEN EXISTS (SELECT 1 FROM zcode_send_queue WHERE request_id=NEW.request_id)
        BEGIN SELECT RAISE(ABORT, 'queue request conflict'); END;
        CREATE TABLE IF NOT EXISTS zcode_actions (
            action_id    TEXT PRIMARY KEY,
            device_id    TEXT NOT NULL,
            device_name  TEXT NOT NULL,
            session_id   TEXT NOT NULL,
            generation   INTEGER NOT NULL,
            kind         TEXT NOT NULL,
            payload_hash TEXT NOT NULL,
            state        TEXT NOT NULL,
            reason_code  TEXT,
            send_admission TEXT,
            summary      TEXT NOT NULL,
            created_at   INTEGER NOT NULL,
            updated_at   INTEGER NOT NULL
        );
        -- 保留清理选路（终态行按更新时间分批挑选；与 codex_actions 的
        -- terminal_retention 同口径，清理入口由后续任务接入）。
        CREATE INDEX IF NOT EXISTS idx_zcode_actions_updated_at
            ON zcode_actions(updated_at);
        -- ===== ZCode 能力证据账本（生产计划 T2，spec R6）=====
        -- 每个 (key, capability) 一行，upsert 覆盖不追加（同一 key 重新解析出的能力
        -- 结论覆盖旧值，不积累历史行）。key = 能力 key 五元组的确定性拼接
        -- （CapabilityKey::to_storage_key：platform|app_build|protocol|
        -- schema_fingerprint|epoch，只含 build 指纹类字段，不含凭据），五元组任一
        -- 变化即换 key，旧记录天然失配（能力解析的失效单元语义）。
        -- state ∈ confirmed/degraded/inconclusive/unsupported/interface_matched（小写冻结词表）。
        -- reason_code/evidence 只存**结构化判据标识**（判据名/状态码，写入侧
        -- validate_evidence_token 硬闸）——正文/题目/选项/答案、JWT、链接一律不落库。
        -- 时间列用 INTEGER 毫秒（与 codex_ipc_probe 等既有表同惯例，不依赖本地时区）。
        CREATE TABLE IF NOT EXISTS zcode_capability_evidence (
            key         TEXT NOT NULL,
            capability  TEXT NOT NULL,
            state       TEXT NOT NULL,
            reason_code TEXT,
            evidence    TEXT,
            updated_at  INTEGER NOT NULL,
            PRIMARY KEY (key, capability)
        );
        -- ===== S2：打断后队列持久暂停（设计 §4.2/§4.3）=====
        -- 复审 R-T2 起**按 token 多行共存**：每次打断（interrupt_pending 前置档）
        -- 落**自己的行**，受理/不确定保留、Rejected/NotSent 只撤自己的行、显式
        -- resume 只清所见令牌及配套优先保护；「暂停中 = EXISTS 任意行」——并发/交错打断不再因「只有
        -- 第一个 token 拥有行」而丢失后受理打断的保护。读取取**最早行**（首次
        -- 暂停时间与原因保留，审计起点不漂移）。
        CREATE TABLE IF NOT EXISTS codex_queue_pause (
            thread_id    TEXT NOT NULL,
            paused_at    INTEGER NOT NULL,
            pause_reason TEXT NOT NULL,
            -- 终审 R3：暂停归属 token（打断尝试标识）。撤回只清**本次 token 拥有**
            -- 的行——重复打断失败/并发交错不得清除他人（上次受理）建立的暂停。
            -- 老库经 migrate 给 NULL 行补独立令牌，不猜测它与其他暂停的关联。
            pause_token  TEXT,
            -- P3（2026-10-30 用户裁决）：停止类暂停等待的目标回合（打断/取消端点
            -- 的 expectedTurnId 安全阀）。settle 路径按该 Turn 的**终态证据**自动
            -- 清除停止类暂停行（「停止在途/结果未知」只是派发闸，不是永久冻结）；
            -- NULL = 未绑定（旧行/取不到阀值）→ 保守保留，仅显式 resume 可清。
            pause_turn_id TEXT,
            -- 优先保护按动作复用，暂停令牌每次重新建立时换代。仅同事务新建的两行关联。
            priority_action_id TEXT,
            linked_pause_token TEXT,
            PRIMARY KEY (thread_id, pause_token)
        );
        -- ===== S2：一次性越队授权（设计 §4.2「不能全局绕过」）=====
        -- 绑定到具体新 action 的持久授权：授权跨 thread / 跨 action / 重复消费 /
        -- pending 在场全部无效。consumed_at 非 NULL = 已消费（写出前 CAS 消费恰好
        -- 一次）；行保留作审计（为什么这条先发了）。
        -- R06：attempt = 尝试代际。**已消费行可被优先处理重铸为下一 attempt**
        --（仅当动作仍 queued = 上一次明确零投递 busy 回队；真实写出的行必已离开
        -- queued 不会走到重铸）——「下一次用户授权」独立可 CAS，旧 attempt 不复活。
        CREATE TABLE IF NOT EXISTS codex_bypass_grant (
            action_id   TEXT PRIMARY KEY,
            thread_id   TEXT NOT NULL,
            granted_at  INTEGER NOT NULL,
            consumed_at INTEGER,
            attempt     INTEGER NOT NULL DEFAULT 1
        );
        -- ===== S4：人工继续的持久派发权撤销（设计 §6.2「撤销旧动作尚未取得的未来
        -- 首次写出权」）=====
        -- 行存在 = 该动作的**尚未发生的首次写出**已被撤销：旧派发任务、重启恢复、
        -- 迟到 HTTP 在写出边界（真正 start-turn 之前）都必须查本表；已越过不可撤回
        -- 写入点的旧动作不受追溯（只继续收尾取证）。单调标记（不删行）——撤销后
        -- 任何路径不得重新取得首次写出权；迟到真实结果仍可补记（不动本表）。
        -- 复审 R-T1（两态行）：同一行承载**两个互斥状态**——
        --   * revoked_at 非 NULL = 写出权已撤销（人工继续胜出）；
        --   * claimed_at 非 NULL（且 revoked_at NULL）= 首次写出权**已取得**（writer
        --     在真正 write_all 前以单条 CAS 原子取得——这是「取得首次写出权」的
        --     线性化点；此后人工继续的撤销 CAS 必输，按 §6.2 只收尾取证不建后继）。
        -- 两态竞争靠同表单语句 UPSERT+WHERE 的 SQLite 写串行化保证原子（无中间窗口）。
        CREATE TABLE IF NOT EXISTS codex_uia_action_ticket (
            action_id TEXT PRIMARY KEY,
            digest TEXT NOT NULL UNIQUE,
            device_id TEXT NOT NULL,
            thread_id TEXT NOT NULL,
            host_id TEXT NOT NULL,
            route TEXT NOT NULL CHECK (route = 'desktop_uia'),
            expires_at INTEGER NOT NULL,
            disposition TEXT CHECK (disposition IN ('registered', 'expired'))
        );
        -- W4 本机验拒发用途冻结（2026-12-04 复审 Important A）：prepare 在真正写
        -- 桌面稿前写入，进程重启/正文不符/绑定前过期后仍以本行为权威用途，同一
        -- action 的 POST 只能走零写结案，绝不回落普通 UIA 发送链。行只由本机显式
        -- prepare 且批准设备/线程匹配时写入；不随票据诈骗请求改写（幂等只读）。
        CREATE TABLE IF NOT EXISTS codex_uia_w4_purpose (
            action_id      TEXT PRIMARY KEY,
            device_id      TEXT NOT NULL,
            thread_id      TEXT NOT NULL,
            host_id        TEXT NOT NULL,
            payload_digest TEXT NOT NULL,
            -- 冻结时原票的摘要（2026-12-04 复审 P1-C）：同一 action/设备/线程下
            -- 重新签发的另一张票不能结案本用途行。旧行（NULL）= 未绑定，旧行
            -- 不得凭旧票结案。
            ticket_digest  TEXT,
            -- T6 P1-1：手机 bind 登记的原草稿元组（可空，旧行 NULL 保持占用、
            -- 不反推、不可再认领/授权 prepare/clear；只允许原权限只读回放既存终态）。
            -- draft_generation 为手机生成的不透明草稿代际；draft_revision 为代内版本；
            -- purpose_revision 为服务端用途 CAS 修订（首次绑定后不可覆写）。
            draft_generation TEXT,
            draft_revision   INTEGER,
            purpose_revision INTEGER,
            expires_at     INTEGER NOT NULL,
            purpose        TEXT NOT NULL CHECK (purpose = 'w4_verify_refusal'),
            created_at     INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS codex_uia_action_phase (
            action_id TEXT PRIMARY KEY REFERENCES codex_actions(action_id) ON DELETE CASCADE,
            phase TEXT NOT NULL CHECK (phase IN (
                'registered', 'navigated', 'about_to_fill', 'filled',
                'about_to_submit', 'submit_attempted'
            ))
        );
        CREATE TABLE IF NOT EXISTS codex_uia_submit_evidence (
            action_id TEXT PRIMARY KEY REFERENCES codex_actions(action_id) ON DELETE CASCADE,
            evidence_json TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS codex_uia_navigation_attempt (
            action_id TEXT PRIMARY KEY REFERENCES codex_actions(action_id) ON DELETE CASCADE
        );
        CREATE TABLE IF NOT EXISTS codex_uia_not_edited (
            action_id TEXT PRIMARY KEY REFERENCES codex_actions(action_id) ON DELETE CASCADE,
            navigation_may_have_occurred INTEGER NOT NULL CHECK (navigation_may_have_occurred IN (0,1))
        );
        CREATE TABLE IF NOT EXISTS codex_uia_terminal_projection (
            action_id TEXT PRIMARY KEY REFERENCES codex_actions(action_id) ON DELETE CASCADE,
            receipt_json TEXT NOT NULL
        );
        CREATE TRIGGER IF NOT EXISTS codex_uia_preserve_terminal_projection
        AFTER UPDATE OF receipt_json ON codex_actions
        WHEN NEW.route = 'desktop_uia' AND NEW.receipt_json IS NOT NULL
            AND (NEW.state IN ('rejected','cancelled') OR
                (NEW.state='accepted' AND json_extract(NEW.receipt_json,'$.reasonCode')='desktop_uia_observed'))
        BEGIN
            INSERT OR IGNORE INTO codex_uia_terminal_projection(action_id,receipt_json)
            VALUES (NEW.action_id,NEW.receipt_json);
        END;
        -- F0 置前副作用事实：与 phase 分开存。单值 phase 会被后续阶段推进覆盖，
        -- 而「可能已置前」是独立事实，必须跨导航/改稿/提交与保留期墓碑保留。
        -- 写入发生在 SetForegroundWindow 之前（记录成功的一方可调用一次）。
        CREATE TABLE IF NOT EXISTS codex_uia_foreground_attempt (
            action_id    TEXT PRIMARY KEY REFERENCES codex_actions(action_id) ON DELETE CASCADE,
            attempted_at INTEGER NOT NULL
        );
        -- ===== Windows 官方 Codex App 原生队列第一阶段（默认关闭的独立隔离候选）=====
        -- 票据方案裁决（契约 §2.2）：独立持久表，不改 codex_uia_action_ticket 的
        -- CHECK (route='desktop_uia')。明文 token 绝不落库，仅存域分离 SHA-256。
        CREATE TABLE IF NOT EXISTS codex_native_queue_ticket (
            action_id        TEXT PRIMARY KEY,
            digest           TEXT NOT NULL UNIQUE,
            device_id        TEXT NOT NULL,
            thread_id        TEXT NOT NULL,
            host_id          TEXT NOT NULL,
            host_generation  TEXT NOT NULL,
            package_version  TEXT NOT NULL,
            cli_version      TEXT NOT NULL,
            route            TEXT NOT NULL CHECK (route = 'desktop_native_queue'),
            expires_at       INTEGER NOT NULL,
            disposition      TEXT CHECK (disposition IN ('registered', 'expired'))
        );
        -- 原生队列动作持久事实（与 codex_actions 一对一；三读取入口共用同一投影源）。
        -- 细分阶段落本表 phase；codex_actions.state 保持既有 6 态不变。
        CREATE TABLE IF NOT EXISTS codex_native_queue_actions (
            action_id                TEXT PRIMARY KEY REFERENCES codex_actions(action_id) ON DELETE CASCADE,
            ticket_digest            TEXT NOT NULL,
            host_generation          TEXT NOT NULL,
            package_version          TEXT NOT NULL,
            cli_version              TEXT NOT NULL,
            cli_path_digest          TEXT NOT NULL,
            rollout_path_digest      TEXT NOT NULL,
            watermark_json           TEXT NOT NULL,
            phase                    TEXT NOT NULL CHECK (phase IN (
                                        'about_to_spawn',
                                        'not_sent',
                                        'queued_waiting',
                                        'observed_in_thread',
                                        'replied_completed',
                                        'unknown'
                                     )),
            might_have_submitted     INTEGER NOT NULL CHECK (might_have_submitted IN (0, 1)),
            cli_queue_id             TEXT,
            cli_exit_code            INTEGER,
            observed_user_record_end INTEGER,
            observed_turn_id         TEXT,
            replied_record_end       INTEGER,
            reason_code              TEXT,
            created_at               INTEGER NOT NULL,
            updated_at               INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_codex_nq_actions_phase
            ON codex_native_queue_actions(phase, updated_at);

        CREATE TABLE IF NOT EXISTS codex_write_revoke (
            action_id  TEXT PRIMARY KEY,
            revoked_at INTEGER,
            reason     TEXT,
            claimed_at INTEGER
        );
        -- ===== S4：人工继续的唯一后继关联（设计 §6.2「服务端记录原 actionId、人工
        -- 解除时间与原因、新 actionId 的关联；多设备并发也最多建立一个后继」）=====
        -- old_action_id 主键 = 每个原动作至多一个后继（持久 CAS：并发第二台设备
        -- INSERT 冲突 → 返回既有后继）。后继行本身在 codex_actions（同一事务内登记）。
        CREATE TABLE IF NOT EXISTS codex_manual_resume (
            old_action_id      TEXT PRIMARY KEY,
            successor_action_id TEXT NOT NULL,
            device_id          TEXT NOT NULL,
            resumed_at         INTEGER NOT NULL,
            reason             TEXT
        );
        -- ===== Task2（2026-11-11 队列占位与强制插队 TDD）：Turn 屏障核销事实账本 =====
        -- 只存「屏障为何已被核销」的最小事实，reason ∈ verified_complete（证据 Turn
        -- 确认的自动核销）/ explicit_takeover（显式强制插队接管）。两类形态互斥，
        -- 用 CHECK 钉死；唯一性用 **partial UNIQUE INDEX**（SQLite 表级 UNIQUE 与
        -- 复合主键都不折叠 NULL，nullable 列上的 UNIQUE 陷阱——verified 行的
        -- target/attempt 全 NULL 会让表级 UNIQUE 永不冲突——与 usage_model_config
        -- 同款规避）：
        --   * verified_complete：evidence_turn_id 必填、target/attempt 必空，
        --     按源动作唯一（一个动作至多一次 verified 核销事实）；
        --   * explicit_takeover：target_action_id + grant_attempt 必填、evidence 为空
        --     （不伪造完成证据），按（源, 目标, attempt）唯一（同一接管事实不重复
        --     授予派发许可）。
        -- 不存正文/题干/答案/原始帧；resolved_at 是真实提交时间。迁移只创建空表，
        -- 绝不从旧 fence=0/idle/年龄回填任何「已完成」事实（推导即伪造）。
        -- Source/Target 外键与 thread 归属的行为校验由后续真实业务实现层负责。
        CREATE TABLE IF NOT EXISTS codex_barrier_resolutions (
            host_id          TEXT NOT NULL,
            thread_id        TEXT NOT NULL,
            source_action_id TEXT NOT NULL,
            reason           TEXT NOT NULL CHECK(reason IN ('verified_complete','explicit_takeover')),
            evidence_turn_id TEXT,
            target_action_id TEXT,
            grant_attempt    INTEGER,
            resolved_at      INTEGER NOT NULL,
            CHECK (
                (reason = 'verified_complete'
                    AND evidence_turn_id IS NOT NULL
                    AND target_action_id IS NULL
                    AND grant_attempt IS NULL)
                OR
                (reason = 'explicit_takeover'
                    AND evidence_turn_id IS NULL
                    AND target_action_id IS NOT NULL
                    AND grant_attempt IS NOT NULL)
            )
        );
        CREATE UNIQUE INDEX IF NOT EXISTS idx_codex_barrier_resolutions_verified
            ON codex_barrier_resolutions(source_action_id)
            WHERE reason = 'verified_complete';
        CREATE UNIQUE INDEX IF NOT EXISTS idx_codex_barrier_resolutions_takeover
            ON codex_barrier_resolutions(source_action_id, target_action_id, grant_attempt)
            WHERE reason = 'explicit_takeover';
        CREATE TABLE IF NOT EXISTS write_audit (
            id          INTEGER PRIMARY KEY AUTOINCREMENT,
            ts          INTEGER NOT NULL,
            device_id   TEXT NOT NULL,
            device_name TEXT NOT NULL,
            agent_type  TEXT NOT NULL,
            session_id  TEXT NOT NULL,
            channel     TEXT NOT NULL,
            action      TEXT NOT NULL,
            summary     TEXT NOT NULL,
            result      TEXT NOT NULL
        );
        -- P3-1e（2026-12-06）：主键含 agent_type——同 session_id、空 instance_key 的
        -- 不同工具（opencode / claude 等同名会话号）必须能共存两行、互不覆盖；
        -- 旧库（主键缺 agent_type）由 migration::migrate 的幂等表重建升级。
        CREATE TABLE IF NOT EXISTS session_archive (
            session_id   TEXT NOT NULL,
            instance_key TEXT NOT NULL DEFAULT '',
            agent_type   TEXT NOT NULL,
            project_path TEXT NOT NULL,
            project_name TEXT NOT NULL,
            title        TEXT,
            last_status  TEXT NOT NULL,
            first_seen   TEXT NOT NULL,
            last_seen    TEXT NOT NULL,
            updated_at   TEXT NOT NULL,
            process_form TEXT,
            PRIMARY KEY (session_id, instance_key, agent_type)
        );
        CREATE TABLE IF NOT EXISTS session_board_hidden (
            session_id   TEXT PRIMARY KEY,
            hidden_at    TEXT NOT NULL
        );
        -- 三终端语言自适应（2026-10-22）：远程端配对设备语言手动记账（C-5）。
        -- 键 = remote_devices.id（配对身份同源，换网络/换 IP 不丢；重新配对新身份天然无记录）；
        -- 行存在即「该设备设置过手动语言」（manual 恒 true，无独立布尔列），
        -- language 只认 "zh"/"en"（值集校验在 Rust 侧 remote::language::UiLanguage::parse）。
        -- 只由移动端手动切换端点写入，自动跟随结果绝不落账；读侧无行 = 未手动选择。
        CREATE TABLE IF NOT EXISTS remote_device_language (
            device_id   TEXT PRIMARY KEY,
            language    TEXT NOT NULL,
            updated_at  INTEGER NOT NULL DEFAULT 0
        );
        -- ===== 用量账本（计划①，契约 §4）=====
        -- 明细：per-(源, 会话, **小时桶**, **记录级项目键**, 模型, 供应商) 的增量账；保留期可配（默认 90 天）。
        -- hour_key = "YYYY-MM-DDTHH"（本地时区，支持 5h 档小时趋势）；day_key 为派生冗余列
        -- （substr(hour_key,1,10)），只服务日聚合折叠与保留期按天裁剪。
        -- project_key **进主键**（D21 规则④「记录级归属」，与契约 §4 的同步句逐字同义）：一个会话文件
        -- 可跨多个项目，同一会话同一小时里的两个 cwd 必须是两行——若只当普通列，UPSERT 会把两条 cwd 的
        -- 量折进一行、归属丢失，且与日聚合（主键含 project_key）口径分叉。
        -- **会话维度表的项目列是会话级近似（首个带 cwd 的记录），只作会话列表展示，不得作为聚合依据**。
        -- user_est **可空**（不是 NOT NULL DEFAULT 0，契约 §4 明文）：claude/codex/kimi 之外拿不到用户
        -- 文本的源写 NULL，小时档与日档都按「有值才累加、全 NULL 才是 NULL」处理，绝不显示成 0（D15/§8.2/§9.5）。
        -- 四桶**一律是归一化后的规范桶**（语义差异已在归一化层消化）；request_total 是
        -- **落库派生列**（逐条按该条语义算出后累加），因此同一条明细行内部语义混存也正确；
        -- cache_semantics 记录该行主导语义（诊断用，不参与聚合）。
        -- 计数类（turns/error_*/interrupted/tool_calls/tool_ms）与时长样本（turn_ms 换行分隔、
        -- tool_stats JSON）用于「工作小结区」随区间取数（明细保留期内可得，超出即空态）。
        CREATE TABLE IF NOT EXISTS usage_detail (
            source_id       TEXT NOT NULL,
            session_id      TEXT NOT NULL,
            project_key     TEXT NOT NULL DEFAULT '',
            hour_key        TEXT NOT NULL,
            day_key         TEXT NOT NULL,
            model           TEXT NOT NULL DEFAULT '',
            provider        TEXT NOT NULL DEFAULT '',
            provider_kind   TEXT NOT NULL DEFAULT 'unknown',
            input_fresh     INTEGER NOT NULL DEFAULT 0,
            cache_read      INTEGER NOT NULL DEFAULT 0,
            cache_write     INTEGER NOT NULL DEFAULT 0,
            output          INTEGER NOT NULL DEFAULT 0,
            request_total   INTEGER NOT NULL DEFAULT 0,
            requests        INTEGER NOT NULL DEFAULT 0,
            user_est        INTEGER,
            cache_semantics TEXT NOT NULL DEFAULT 'exclusive',
            turns           INTEGER NOT NULL DEFAULT 0,
            error_model     INTEGER NOT NULL DEFAULT 0,
            error_turn      INTEGER NOT NULL DEFAULT 0,
            error_tool      INTEGER NOT NULL DEFAULT 0,
            interrupted     INTEGER NOT NULL DEFAULT 0,
            tool_calls      INTEGER NOT NULL DEFAULT 0,
            tool_ms         INTEGER NOT NULL DEFAULT 0,
            turn_ms         TEXT NOT NULL DEFAULT '',
            tool_stats      TEXT NOT NULL DEFAULT '',
            first_seen_at   INTEGER NOT NULL,
            updated_at      INTEGER NOT NULL,
            -- 主键列序与契约 §4 逐字一致：projectKey 在 sessionId 之后、hourKey 之前
            PRIMARY KEY (source_id, session_id, project_key, hour_key, model, provider)
        );
        CREATE INDEX IF NOT EXISTS idx_usage_detail_day ON usage_detail(day_key);
        CREATE INDEX IF NOT EXISTS idx_usage_detail_session ON usage_detail(source_id, session_id);
        CREATE INDEX IF NOT EXISTS idx_usage_detail_project ON usage_detail(project_key, day_key);
        -- 日聚合：永久保留（长期趋势靠它）；写入时与明细同事务维护，清理只删明细不重算。
        -- 源能力相关列的取舍（逐条写明，避免「日档缺列」再次发生）：
        --   * provider_kind —— **保留**（三态标记必须随日聚合可见，D8）；
        --   * user_est —— **本列必须有且可空**：日档（7d/30d/自定义）是主视图，缺列会让
        --     claude/codex/kimi 在日档恒显示「—」（R1 缺口）；
        --   * 计数类（turns/error_*/interrupted/tool_*/turn_ms/tool_stats）与 cache_semantics
        --     —— **刻意不进日聚合**：前者的口径是「只在明细保留期内可得」（超出即空态，见遗留点 10），
        --     后者是逐行诊断值、按天折叠无意义（契约 §4 的日聚合列清单也只列四桶与 requests）。
        CREATE TABLE IF NOT EXISTS usage_daily (
            day_key       TEXT NOT NULL,
            source_id     TEXT NOT NULL,
            project_key   TEXT NOT NULL DEFAULT '',
            provider      TEXT NOT NULL DEFAULT '',
            provider_kind TEXT NOT NULL DEFAULT 'unknown',
            model         TEXT NOT NULL DEFAULT '',
            input_fresh   INTEGER NOT NULL DEFAULT 0,
            cache_read    INTEGER NOT NULL DEFAULT 0,
            cache_write   INTEGER NOT NULL DEFAULT 0,
            output        INTEGER NOT NULL DEFAULT 0,
            request_total INTEGER NOT NULL DEFAULT 0,
            requests      INTEGER NOT NULL DEFAULT 0,
            user_est      INTEGER,
            updated_at    INTEGER NOT NULL,
            PRIMARY KEY (day_key, source_id, project_key, provider, model)
        );
        CREATE INDEX IF NOT EXISTS idx_usage_daily_day ON usage_daily(day_key);
        -- 采集游标：per-(源, 会话) 水位。byte_offset+ordinal = 字节双水位（借鉴 Codex APP
        -- thread_history_projection_state 的 (next_rollout_byte_offset, next_rollout_ordinal)）；
        -- fingerprint = 已消费前缀末尾 ≤64 字节的 sha256（截断/重写检测）；last_cumulative =
        -- 累计型源（opencode 会话级列 / dsh 投影缓存四桶）的上次累计值，取差值算增量；
        -- mtime_ms/file_size = 文件代际，(mtime,size) 未变即整文件跳过（不打开不读取）。
        -- state_json = 采集器自己的**续读状态**（模型继承 / 未配对工具调用 / 相邻去重上一条
        -- 等，serde JSON 小对象）：增量读从文件中段开始，没有它就会丢模型归属与工具配对
        -- （等价于 Codex APP 的 thread_history_projection_state 思路）。
        CREATE TABLE IF NOT EXISTS usage_cursor (
            source_id       TEXT NOT NULL,
            session_id      TEXT NOT NULL,
            fingerprint     TEXT NOT NULL DEFAULT '',
            byte_offset     INTEGER NOT NULL DEFAULT 0,
            ordinal         INTEGER NOT NULL DEFAULT 0,
            last_cumulative INTEGER,
            mtime_ms        INTEGER NOT NULL DEFAULT 0,
            file_size       INTEGER NOT NULL DEFAULT 0,
            state_json      TEXT NOT NULL DEFAULT '',
            updated_at      INTEGER NOT NULL,
            PRIMARY KEY (source_id, session_id)
        );
        -- 会话维度：per-(源, 会话) 的**会话级**项目近似/标题/活跃区间/子代理血缘（D17 分层依据）。
        -- ⚠️ 本表的项目列**不是**归属来源（R2）：归属按记录级键落在 usage_detail.project_key 与
        -- usage_daily.project_key 上（一个会话可跨多个项目）；本表只存该会话**首个带 cwd 的记录**
        -- 的项目（会话级近似，确定性规则），供会话维度留档与血缘展示，**不进任何分组口径**。
        -- 因此小时档/日档都不存在「只能拿会话级」的档位 → availability 无需新增项目条目
        -- （UsageAvailability.metric 是契约冻结的 8 值枚举）；若将来真出现会话级降级档位，
        -- 必须在此登记 availability 条目后才可上线。
        -- D21 口径：project_key = **projectName 原文的小写**（分组键）、project_label =
        -- projectName 原文（显示名，来自既有 project_name_from_path，basename）；project_path_raw
        -- = 记录内 cwd 原文（各源形态不同，仅留档）；project_realpath = realpath 规范化路径
        -- （**不作 UI 用途**，只为日后修归类时无需重扫）。
        -- originator：Codex 的 session_meta.originator 原文（CLI/APP 拆分的唯一依据，§5.2）；
        -- 其余源留 NULL。
        CREATE TABLE IF NOT EXISTS usage_session (
            source_id         TEXT NOT NULL,
            session_id        TEXT NOT NULL,
            project_key       TEXT NOT NULL DEFAULT '',
            project_label     TEXT NOT NULL DEFAULT '',
            project_path_raw  TEXT NOT NULL DEFAULT '',
            project_realpath  TEXT NOT NULL DEFAULT '',
            title             TEXT,
            is_subagent       INTEGER NOT NULL DEFAULT 0,
            parent_session_id TEXT,
            originator        TEXT,
            first_seen_at     INTEGER NOT NULL,
            last_seen_at      INTEGER NOT NULL,
            PRIMARY KEY (source_id, session_id)
        );
        -- 计费配置 v2（用量看板 V2 Task 3）：当前有效配置 + 每次提交的历史快照。
        -- 撤销不删除历史，而是以新 revision 再追加一条快照；state 只保留 singleton=1 的当前版本。
        CREATE TABLE IF NOT EXISTS usage_billing_state (
            singleton   INTEGER PRIMARY KEY CHECK(singleton=1),
            revision    INTEGER NOT NULL,
            config_json TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS usage_billing_revision (
            revision     INTEGER PRIMARY KEY,
            committed_at INTEGER NOT NULL,
            config_json  TEXT NOT NULL
        );
        -- 公开价格快照（Task 8）：active 指针 + 内容/获取时间；关闭仍保留最后有效快照。
        -- 价格只落在 tuvis.db，不创建临时价格文件。
        CREATE TABLE IF NOT EXISTS usage_pricing_state (
            singleton          INTEGER PRIMARY KEY CHECK(singleton=1),
            enabled            INTEGER NOT NULL DEFAULT 0,
            active_snapshot_id TEXT,
            last_error         TEXT
        );
        CREATE TABLE IF NOT EXISTS usage_pricing_snapshot (
            id           TEXT PRIMARY KEY,
            source_url   TEXT NOT NULL,
            fetched_at   INTEGER NOT NULL,
            payload_json TEXT NOT NULL
        );
        -- 原生人民币价格（2026-10-20 用户裁决）：刷新时从 models.dev 源 TOML 的
        -- `# List price: CNY …` / `# CNY per 1M tokens …` / `# input ¥…` 注释解析。
        -- 一条 = 某快照下某目录条目的人民币四价；`*_scaled` 单位 10^-9 CNY / 百万 Token。
        -- 只存**明确写出的**人民币价；没有的人民币价由费用查询按当日汇率换算并标 converted。
        CREATE TABLE IF NOT EXISTS usage_pricing_native (
            snapshot_id         TEXT NOT NULL,
            provider_id         TEXT NOT NULL,
            model_id            TEXT NOT NULL,
            normalized_model_id TEXT NOT NULL,
            currency            TEXT NOT NULL CHECK(currency = 'CNY'),
            input_scaled        INTEGER,
            cache_read_scaled   INTEGER,
            cache_write_scaled  INTEGER,
            output_scaled       INTEGER,
            source_url          TEXT NOT NULL,
            fetched_at          INTEGER NOT NULL,
            PRIMARY KEY (snapshot_id, provider_id, model_id)
        );
        CREATE INDEX IF NOT EXISTS idx_usage_pricing_native_normalized
            ON usage_pricing_native(snapshot_id, normalized_model_id);
        -- 当日汇率（2026-10-20 用户裁决）：与价格快照同生命周期保存 USD→CNY；
        -- `rate_scaled` 单位 10^-9 CNY / USD。缺失时费用层回退 cached/default 并标注。
        CREATE TABLE IF NOT EXISTS usage_pricing_fx (
            snapshot_id TEXT PRIMARY KEY,
            rate_scaled INTEGER NOT NULL,
            fetched_at  INTEGER NOT NULL,
            source_url  TEXT NOT NULL
        );
        -- Provider 别名（用量看板 V2 Task 2）：非空 provider 按原始串精确映射；
        -- 空 provider 按「工具 + 原始模型」逐条指派（model_id 可为空串 = 该工具的未知模型）。
        -- 别名只影响展示/分组，绝不回写账本 observedProvider，也不参与 billing revision。
        CREATE TABLE IF NOT EXISTS usage_provider_alias (
            id           TEXT PRIMARY KEY,
            kind         TEXT NOT NULL CHECK(kind IN ('provider','toolModel')),
            provider_raw TEXT,
            source_id    TEXT,
            model_id     TEXT,
            display_name TEXT NOT NULL,
            created_at   INTEGER NOT NULL,
            updated_at   INTEGER NOT NULL,
            CHECK (
                (kind = 'provider' AND provider_raw IS NOT NULL AND provider_raw <> ''
                 AND source_id IS NULL AND model_id IS NULL)
                OR
                (kind = 'toolModel' AND provider_raw IS NULL
                 AND source_id IS NOT NULL AND model_id IS NOT NULL)
            )
        );
        CREATE UNIQUE INDEX IF NOT EXISTS idx_usage_provider_alias_provider
            ON usage_provider_alias(provider_raw) WHERE provider_raw IS NOT NULL;
        CREATE UNIQUE INDEX IF NOT EXISTS idx_usage_provider_alias_tool_model
            ON usage_provider_alias(source_id, model_id) WHERE provider_raw IS NULL;
        -- 手动覆盖价（V2 Task 3 / 2026-10-20 增加币种）：按归一化模型 ID 全局生效，
        -- 四价逐项可空（至少一项）。`*_scaled` 单位 = 10^-9 `currency` / 百万 Token；
        -- 刷新流程只写快照/状态表，绝不触碰本表。
        CREATE TABLE IF NOT EXISTS usage_price_override (
            normalized_model_id TEXT PRIMARY KEY,
            currency            TEXT NOT NULL DEFAULT 'USD' CHECK(currency IN ('USD','CNY')),
            input_scaled        INTEGER,
            cache_read_scaled   INTEGER,
            cache_write_scaled  INTEGER,
            output_scaled       INTEGER,
            -- 分时价格（2026-10-21）：time_enabled=1 时上面四价 = 高峰价，
            -- offpeak_* = 低谷价；time_windows 为 JSON 数组（start/end HH:00）。
            time_enabled        INTEGER NOT NULL DEFAULT 0 CHECK(time_enabled IN (0,1)),
            time_timezone       TEXT NOT NULL DEFAULT 'asiaShanghai',
            time_windows        TEXT,
            offpeak_input_scaled        INTEGER,
            offpeak_cache_read_scaled   INTEGER,
            offpeak_cache_write_scaled  INTEGER,
            offpeak_output_scaled       INTEGER,
            updated_at          INTEGER NOT NULL,
            CHECK (
                input_scaled IS NOT NULL OR cache_read_scaled IS NOT NULL
                OR cache_write_scaled IS NOT NULL OR output_scaled IS NOT NULL
            ),
            CHECK (
                (input_scaled IS NULL OR input_scaled >= 0)
                AND (cache_read_scaled IS NULL OR cache_read_scaled >= 0)
                AND (cache_write_scaled IS NULL OR cache_write_scaled >= 0)
                AND (output_scaled IS NULL OR output_scaled >= 0)
            ),
            CHECK (
                (offpeak_input_scaled IS NULL OR offpeak_input_scaled >= 0)
                AND (offpeak_cache_read_scaled IS NULL OR offpeak_cache_read_scaled >= 0)
                AND (offpeak_cache_write_scaled IS NULL OR offpeak_cache_write_scaled >= 0)
                AND (offpeak_output_scaled IS NULL OR offpeak_output_scaled >= 0)
            )
        );
        -- 模型条目配置（2026-10-20 计划 §2.1）：自定义模型显示名 + 计价身份覆盖。
        -- 按**观测身份**存储：非空 provider 用 (provider_raw, model_raw)（source_id 为 NULL，跨工具生效）；
        -- 空 provider 条目用 (source_id, model_raw)（provider_raw 为空串）。展示键（显示供应商, 原始模型）
        -- 在读取时经 usage_provider_alias 解析派生——别名改名/删除不需要迁移本表。
        -- display_name 为 NULL = 未自定义（显示原始模型名）；pricing_* 成对为 NULL = 未覆盖
        -- （走高级规则/自动匹配）。id 由服务层按身份确定性派生（主键冲突 = 身份冲突）。
        CREATE TABLE IF NOT EXISTS usage_model_config (
            id               TEXT PRIMARY KEY,
            provider_raw     TEXT NOT NULL,
            source_id        TEXT,
            model_raw        TEXT NOT NULL,
            display_name     TEXT,
            pricing_provider TEXT,
            pricing_model    TEXT,
            updated_at       INTEGER NOT NULL,
            CHECK (
                (provider_raw <> '' AND source_id IS NULL)
                OR (provider_raw = '' AND source_id IS NOT NULL)
            ),
            CHECK ((pricing_provider IS NULL) = (pricing_model IS NULL)),
            CHECK (pricing_provider IS NULL OR (pricing_provider <> '' AND pricing_model <> ''))
        );
        -- SQLite 表级 PRIMARY KEY 不折叠 NULL：必须用表达式唯一索引锁身份键。
        CREATE UNIQUE INDEX IF NOT EXISTS idx_usage_model_config_identity
            ON usage_model_config(provider_raw, COALESCE(source_id, ''), model_raw);
        -- #172：Codex Desktop IPC 能力探测账本（程序自用的证据缓存，不随会话增长）。
        --   probe_key = platform|build|cli_id|probe_epoch（probe/fingerprint.rs）；
        --   一行 = 一个 (版本指纹, 能力)，upsert 覆盖（ON CONFLICT），**不是 append**；
        --   state ∈ probed|failed|inconclusive（`verified` 只来自 shipped 表，账本永不写）；
        --   不存正文 / threadId / 原始帧（只存 stage / 错误码 / 耗时，对齐审计隐私纪律）。
        --   时间列用 INTEGER 毫秒（与 heartbeat_observations 等既有表同惯例；设计稿写
        --   TEXT 是示意，语义只要求单调可比较）。
        --   fingerprint：官方 schema 探针的**内容指纹**（文件名+大小的 sha256）——只对
        --   capability='schema' 的行有意义；让「build × 能力」数据集能追到具体
        --   schema 版本（老库由 migration.rs 补列）。
        --   S1（2026-10-23 设计 §3.2）：**成功证据与最近失败观测分离**——`state` 列降级为
        --   「最近一次观测」，`evidence_at`/`evidence_stage` 记**最后一次成功取证**（NULL =
        --   从未成功）。失败观测写入时两列原样保留（老库里 state∈probed|verified 的行由
        --   读侧/写侧按旧值提升，migration 只补列不改行）。跨重启复用看证据列，不看
        --   `state`——超时/断链不再把「该版本没能力」的错误结论盖掉成功证据。
        CREATE TABLE IF NOT EXISTS codex_ipc_probe (
            probe_key        TEXT NOT NULL,
            capability       TEXT NOT NULL,
            state            TEXT NOT NULL,
            probe_stage      TEXT,
            error_code       TEXT,
            fingerprint      TEXT,
            attempts         INTEGER NOT NULL DEFAULT 1,
            first_seen_at    INTEGER NOT NULL,
            last_seen_at     INTEGER NOT NULL,
            next_retry_at    INTEGER,
            last_duration_ms INTEGER,
            evidence_at      INTEGER,
            evidence_stage   TEXT,
            PRIMARY KEY (probe_key, capability)
        );
        -- ===== TPS 短时抽样三表（2026-10-24 计划 Task 2 / spec §6 固定工程契约）=====
        -- 与旧 usage_* 账本**完全解耦**：不共用表、不共用游标（usage_cursor 是旧用量域的，
        -- 本域游标只落 tps_state）、保留期独立 24 小时（本域 purge 只删这三张表，绝不动
        -- usage_* 的保留设置）。
        -- ① 事实表：主键 = source+host_instance+stable_call_key（spec §6）；UPSERT =
        --    后写整行覆盖（同一调用重复读取取更新鲜的值，spec §7「同调用重复读取不翻倍」
        --    的存储半边；点入样仍由 policy 层按稳定键去重）。失败/取消也落表（spec §3：
        --    不入速度但有可靠起止仍进耗时详情），可空列 = 「不可得」，读回 None 不填 0。
        --    started/ended 的 epoch 非负 CHECK 既是数据哨兵，也是「批内中途失败」原子性
        --    验收的注入缝（tests/tps_store_test.rs 用 ended_at_ms=-1 的行让事务在批中段失败）。
        -- 独立的可见正文参考分词事实；不包含正文，也不与原生 Token 表混用。
        CREATE TABLE IF NOT EXISTS tps_body_estimate (
            host_key TEXT NOT NULL, thread_key TEXT NOT NULL, turn_key TEXT NOT NULL, item_key TEXT NOT NULL,
            reference_profile_id TEXT NOT NULL, model TEXT, channel TEXT, model_source TEXT NOT NULL,
            reference_tokens INTEGER NOT NULL CHECK(reference_tokens >= 0),
            duration_ns INTEGER NOT NULL CHECK(duration_ns > 0),
            ended_at_ms INTEGER NOT NULL CHECK(ended_at_ms >= 0),
            run_id TEXT NOT NULL, source_build TEXT NOT NULL,
            short_window INTEGER NOT NULL CHECK(short_window IN (0,1)),
            small_sample INTEGER NOT NULL CHECK(small_sample IN (0,1)),
            PRIMARY KEY(host_key,thread_key,turn_key,item_key,reference_profile_id)
        );
        CREATE INDEX IF NOT EXISTS idx_tps_body_estimate_ended ON tps_body_estimate(ended_at_ms);
        CREATE INDEX IF NOT EXISTS idx_tps_body_estimate_series ON tps_body_estimate(reference_profile_id,model,channel,ended_at_ms);
        CREATE TABLE IF NOT EXISTS tps_observation (
            source             TEXT NOT NULL,
            host_instance      TEXT NOT NULL,
            stable_call_key    TEXT NOT NULL,
            started_at_ms      INTEGER NOT NULL CHECK(started_at_ms >= 0),
            first_token_at_ms  INTEGER,
            ended_at_ms        INTEGER NOT NULL CHECK(ended_at_ms >= 0),
            native_duration_ms INTEGER,
            generation_ms      INTEGER,
            -- V2（桌面四页导航与输出速度 V2 Task 1）：含等待的响应时长 ms（开始→终态）。
            -- 可空无默认：旧行 NULL = 旧记录无显式响应窗（读取层走旧流式有效性的兼容路径）；
            -- 老库由 migration.rs ALTER 幂等补列
            response_elapsed_ms INTEGER,
            output_tokens      INTEGER,
            output_scope       TEXT NOT NULL,
            tool_ms            INTEGER,
            model              TEXT NOT NULL,
            channel            TEXT,
            session_key        TEXT,
            turn_key           TEXT,
            purpose            TEXT NOT NULL,
            outcome            TEXT NOT NULL,
            method             TEXT NOT NULL,
            failure_reason     TEXT,
            PRIMARY KEY (source, host_instance, stable_call_key)
        );
        -- spec「三表与 source/ended_at、sampled_at/series 索引」：保留清理与按 series 取数都走这两列
        CREATE INDEX IF NOT EXISTS idx_tps_observation_ended
            ON tps_observation(ended_at_ms);
        CREATE INDEX IF NOT EXISTS idx_tps_observation_series
            ON tps_observation(source, model, method);
        -- V2 dashboard（2026-10-26 计划 Task 6）：series 维过滤 + 完成窗范围扫描的复合索引
        -- （source, model, channel, method, ended_at_ms）——桶查询/工具筛选都以此命中
        -- （ channel 可空：SQLite 索引含 NULL，`channel IS ?` 仍可走该索引）
        CREATE INDEX IF NOT EXISTS idx_tps_observation_series_ended
            ON tps_observation(source, model, channel, method, ended_at_ms);
        -- ② 采样点表：主键 = tick_id+series_key（spec §6）。tick_id 由 store 层取
        --    TpsPoint.point_id（policy 层已按 {run_id}:{sampled_at}:{series_id} 确定性生成，
        --    见 services/tps/store.rs），同点重存 = UPSERT 不重复。
        --    列名与 spec §6 点列清单对齐：n = TpsPoint.sample_count（TPS 有效 n，≤20）；
        --    ttft_count = ttft_sample_count（首点可对齐的独立分母）；ttft_sum_ms = ttft_sum_ms；
        --    trigger_kind = trigger（避开 SQL 关键字）。其余列为 TpsMetrics 平铺镜像
        --    （TpsPoint 承载全部指标面，读侧要还原整点）；age_ms 是「当时钟−结束」派生值，
        --    **不落库**，读侧按 sampled_at 重算。status 钉 spec 逐字二值；window_ms 钉
        --    spec 逐字 120000（与 policy::TPS_WINDOW_MS 同源常量）。
        CREATE TABLE IF NOT EXISTS tps_point (
            tick_id              TEXT NOT NULL,
            series_key           TEXT NOT NULL,
            sampled_at           INTEGER NOT NULL,
            window_ms            INTEGER NOT NULL CHECK(window_ms = 120000),
            run_id               TEXT NOT NULL,
            trigger_kind         TEXT NOT NULL,
            status               TEXT NOT NULL CHECK(status IN ('value','gap')),
            -- 发点时生效的计划节奏 ms（可见 60000 / 后台 600000；独立复核 R11）；旧行 NULL
            cadence_ms           INTEGER,
            method               TEXT NOT NULL,
            output_scope         TEXT NOT NULL,
            quality              TEXT NOT NULL,
            n                    INTEGER NOT NULL DEFAULT 0,
            sum_output_tokens    INTEGER NOT NULL DEFAULT 0,
            sum_generation_ms    INTEGER NOT NULL DEFAULT 0,
            ttft_sum_ms          INTEGER,
            ttft_count           INTEGER NOT NULL DEFAULT 0,
            model_ms             INTEGER,
            tool_ms              INTEGER,
            avg_first_token_ms   INTEGER,
            tps                  REAL,
            candidate_count      INTEGER NOT NULL DEFAULT 0,
            timed_model_count    INTEGER NOT NULL DEFAULT 0,
            timed_tool_count     INTEGER NOT NULL DEFAULT 0,
            failed_count         INTEGER NOT NULL DEFAULT 0,
            cancelled_count      INTEGER NOT NULL DEFAULT 0,
            missing_timing_count INTEGER NOT NULL DEFAULT 0,
            latest_ended_at      INTEGER,
            sampled_keys         TEXT NOT NULL DEFAULT '[]',
            PRIMARY KEY (tick_id, series_key)
        );
        CREATE INDEX IF NOT EXISTS idx_tps_point_sampled
            ON tps_point(sampled_at, series_key);
        -- ③ 状态表：key+JSON（spec §6：源游标/安装记录/调度元数据）。键约定由
        --    services/tps/store.rs 固定（cursor:<source> / source_state:<source>）；通用
        --    key/JSON 通道供安装记录与调度元数据复用。游标**只**落本表，不借旧 usage_cursor。
        CREATE TABLE IF NOT EXISTS tps_state (
            key        TEXT PRIMARY KEY,
            value_json TEXT NOT NULL,
            updated_at INTEGER NOT NULL
        );
        -- S1：**schema 决策词持久证据**（设计 §3.2：只存文件指纹不能重建决策词，须持久
        -- 保存经过校验的 decision 枚举；仍在每个 pending 上求交集，缓存不直接批准）。
        -- probe_key 主键与账本同键（platform|build|cli_id|probe_epoch）；新表无存量，
        -- CREATE IF NOT EXISTS 即幂等迁移，无老用户数据要搬。
        -- T03：**异步题持久提示**（只存无正文身份与最后事实；用于重启后"已知但
        -- 未加载"保持保守 Unknown，不复活写资格——contextToken 每代重生成）。
        CREATE TABLE IF NOT EXISTS codex_interaction_hints (
            thread_id        TEXT NOT NULL,
            source_turn_id   TEXT NOT NULL,
            source_item_id   TEXT NOT NULL,
            question_index   INTEGER NOT NULL,
            last_fact        TEXT NOT NULL,
            updated_at       INTEGER NOT NULL,
            PRIMARY KEY (thread_id, source_turn_id, source_item_id, question_index)
        );
        -- H01：**按完整捕获目标的逐操作真实成功证据**（效果确认后才写入；跨 build/
        -- 包内容/规则版本不通用）。旧台账 Accepted 行只保留审计，不推导成功证据。
        CREATE TABLE IF NOT EXISTS codex_operation_success (
            probe_key       TEXT NOT NULL,
            package_sha256  TEXT NOT NULL,
            operation       TEXT NOT NULL,
            rule_version    INTEGER NOT NULL,
            evidence_at     INTEGER NOT NULL,
            PRIMARY KEY (probe_key, package_sha256, operation, rule_version)
        );
        -- R02：**异步题持久排他占用**（同题只允许一个在途/未知正式提交）。
        -- 主键 = 题的持久身份（thread + 官方紧凑 question_key）；action_id 绑定占用者，
        -- state ∈ in_flight / unknown / answered。明确零投递（NotSent/Rejected）删除行，
        -- 受理/未知保留——跨设备、换 actionId、重启后都不会重复正式提交。
        -- 不存答案或信封正文。
        CREATE TABLE IF NOT EXISTS codex_interaction_claims (
            thread_id     TEXT NOT NULL,
            question_key  TEXT NOT NULL,
            action_id     TEXT NOT NULL,
            context_token TEXT,
            state         TEXT NOT NULL,
            -- H05：取得占用的工作代际（owner epoch）。只有**代际已变**（旧拥有者
            -- 确定失去写权）才允许接管；年龄本身不是失效证据。
            claimed_epoch INTEGER NOT NULL DEFAULT 0,
            -- N07：占用者世系（boot:epoch:generation）；与真实启动身份 + owner
            -- 世代绑定，只有世系已变才允许接管。
            claimed_owner TEXT NOT NULL DEFAULT '',
            -- J02：本次调用对占用的拥有令牌（并发同 actionId 不同调用不能接管）。
            claim_owner   TEXT NOT NULL DEFAULT '',
            created_at    INTEGER NOT NULL,
            updated_at    INTEGER NOT NULL,
            PRIMARY KEY (thread_id, question_key)
        );
        -- B05：同组多题共享同一 action_id（一次动作、多行占用），不能再对
        -- action_id 建唯一索引；互斥由 (thread_id, question_key) 主键保证。
        -- T02：**逐操作契约证据**（当前运行包的有限结构匹配结论；spec §3.2「成功证据
        -- 按完整目标指纹、能力与契约规则版本持久复用」）。主键含 rule_version 与
        -- package_sha256：规则收紧或包内容变化后，旧结论不得当新证据复用。
        -- 只存结构性规则（方法/版本/请求响应/语义），不存会话正文、命令、路径或凭据。
        CREATE TABLE IF NOT EXISTS codex_ipc_contract_evidence (
            probe_key       TEXT NOT NULL,
            operation       TEXT NOT NULL,
            rule_version    INTEGER NOT NULL,
            package_sha256  TEXT NOT NULL,
            method          TEXT NOT NULL,
            package_size    INTEGER,
            package_mtime_ms INTEGER,
            base_version    INTEGER NOT NULL,
            request_rule    TEXT NOT NULL,
            response_rule   TEXT NOT NULL,
            semantic_rule   TEXT NOT NULL,
            evidenced_at    INTEGER NOT NULL,
            observed_at     INTEGER NOT NULL,
            PRIMARY KEY (probe_key, operation, rule_version, package_sha256)
        );
        -- ============================================================
        -- DSH Desktop 远控（T09）：专用动作账本 / claim / 契约证据
        -- 与 Codex 表完全独立（计划 T09「不共用 Codex 表」）。绑定秘密与
        -- owner Cookie **不入**这些表——只用 payload 摘要做关联。
        -- ============================================================

        -- 远程动作账本：actionId 全局唯一（手机侧重试靠查重 + 唯一约束兜底）。
        -- 状态机：queued → reserved → accepted/running → succeeded；reserved 挂掉
        -- 只能恢复为 unknown_delivery（crash 不自动重投），成功仅由效果证据提升。
        CREATE TABLE IF NOT EXISTS dsh_actions (
            seq            INTEGER PRIMARY KEY AUTOINCREMENT,
            action_id      TEXT NOT NULL UNIQUE,
            device_id      TEXT NOT NULL,
            device_name    TEXT NOT NULL,
            host_id        TEXT NOT NULL,
            -- epoch 是 u64（identity 的 64 位指纹截断），**不得**用 INTEGER
            -- 存：超过 i64::MAX 的代际会被 SQLite 饱和/变形（复审 B1）。
            -- TEXT 十进制是 u64 的完整可逆表示。
            epoch          TEXT NOT NULL,
            session_id     TEXT NOT NULL,
            operation      TEXT NOT NULL,
            payload_hash   TEXT NOT NULL,
            -- T10：排队消息自动推进需要**载荷本体**（只存 hash 无法重投）。
            -- 保留纪律（M7）：正文只在 queued/reserved 期间持有，受理/终态即清空
            -- （重启对在途收口 unknown 不重投）。
            payload_json   TEXT,
            -- P1-a（第四轮复审）：**载荷身份**（换代无关的操作+载荷摘要）——
            -- 同 ID 重试核对本列（session+payload_identity），异载荷/异会话报
            -- 冲突；与 payload_hash（含 host/epoch 的完整身份摘要）分层。
            payload_identity TEXT,
            send_acceptance TEXT,
            state          TEXT NOT NULL,
            native_id      TEXT,
            reason_code    TEXT,
            evidence_json  TEXT,
            created_at_ms  INTEGER NOT NULL,
            updated_at_ms  INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_dsh_actions_device_seq
            ON dsh_actions (device_id, seq DESC);
        CREATE INDEX IF NOT EXISTS idx_dsh_actions_state_seq
            ON dsh_actions (state, seq);
        -- 占用/队序查询（host/epoch/session × 状态）的复合过滤索引：
        -- 无此索引时该查询走 (state, seq) 全状态扫描再过滤（复审 m3）。
        CREATE INDEX IF NOT EXISTS idx_dsh_actions_session_state
            ON dsh_actions (host_id, epoch, session_id, state);

        -- 原生请求占用：一个动作最多一份 claim（waterfall 事件 + 代际 + 修订号），
        -- 多端抢答由 action_id 唯一 + 上层 CAS 收敛。
        CREATE TABLE IF NOT EXISTS dsh_claims (
            claim_id      TEXT PRIMARY KEY,
            action_id     TEXT NOT NULL UNIQUE,
            epoch         TEXT NOT NULL,
            client_id     TEXT NOT NULL,
            event_id      TEXT NOT NULL,
            revision      TEXT NOT NULL,
            claimed_at_ms INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_dsh_claims_event
            ON dsh_claims (epoch, event_id);

        -- 契约证据：按 (host, 平台, 包内容指纹, 规则版本, 操作) 归因；包或规则
        -- 换代后旧证据不得解锁写能力，由 capability 求值再核一次。
        CREATE TABLE IF NOT EXISTS dsh_contract_evidence (
            host_id         TEXT NOT NULL,
            platform        TEXT NOT NULL,
            package_sha256  TEXT NOT NULL,
            rule_version    INTEGER NOT NULL,
            operation       TEXT NOT NULL,
            method          TEXT NOT NULL,
            structural_rule TEXT NOT NULL,
            semantic_rule   TEXT NOT NULL,
            evidenced_at_ms INTEGER NOT NULL,
            PRIMARY KEY (host_id, platform, package_sha256, rule_version, operation)
        );
        CREATE INDEX IF NOT EXISTS idx_dsh_contract_evidence_package
            ON dsh_contract_evidence (package_sha256, rule_version);
        CREATE TABLE IF NOT EXISTS codex_ipc_schema_evidence (
            probe_key         TEXT PRIMARY KEY,
            fingerprint       TEXT NOT NULL,
            command_decisions TEXT NOT NULL,
            file_decisions    TEXT NOT NULL,
            evidence_at       INTEGER NOT NULL
        );
        -- ===== 单题 skip 展示域（codex_question_skip）：展示态权威 =====
        -- PK group4(thread/turn/item/gen)；decision ∈ active|skipped；revision 持久
        -- 单调（正 SafeInt，写侧守住 JS MAX_SAFE_INTEGER 上界，回执直接给前端）；
        -- 无行 = 默认 active/revision 0（仅读视图，不落行）。
        -- source_snapshot_json **可空**：原题快照（question_key/index/title/options，
        -- 无 token/answer/draft/scope）只写一次，绝不覆盖非 NULL 存量——NULL 旧行
        -- （老库升级）保守兼容，首次重新 prepare 才允许补写一次。快照独立于请求
        -- 正文，不改变动作行的幂等语义。
        CREATE TABLE IF NOT EXISTS codex_question_display (
            thread_id            TEXT NOT NULL,
            source_turn_id       TEXT NOT NULL,
            source_item_id       TEXT NOT NULL,
            content_generation   TEXT NOT NULL,
            decision             TEXT NOT NULL CHECK(decision IN ('active','skipped')),
            revision             INTEGER NOT NULL CHECK(revision >= 0),
            device_id            TEXT NOT NULL,
            updated_at           INTEGER NOT NULL,
            source_snapshot_json TEXT,
            PRIMARY KEY (thread_id, source_turn_id, source_item_id, content_generation)
        );
        -- ===== 单题 skip 展示域：动作账本（幂等/冲突/状态机的持久底座）=====
        -- action_id PK + 稳定 seq（MAX+1 事务内分配；动作行不删除，seq 单调不回收）；
        -- kind 强词表 skip|restore（跨 kind 复用同 id 双向 Conflict）；完整规范请求
        -- 正文**逐字落库**（幂等/冲突按 kind/device/session/ThreadKey/group4/正文/
        -- 摘要逐字段核对，摘要不能替代正文）；state 单向状态机
        -- prepared→claimed→finished（CAS 推进，CHECK 同词表钉死）；
        -- revision_at_start = 动作起点时的展示 revision；command_digest 在 claim 时
        -- 恰好绑定一次（落盘成功后上层才允许 Native Invoke）；native_effect/
        -- native_reason 只在终定（finish/settle/recover）时落账，restore 行保持
        -- NULL（restore 无原生面，读取层映射保守 Unresolved，不伪造核证）。
        CREATE TABLE IF NOT EXISTS codex_question_skip_actions (
            action_id         TEXT PRIMARY KEY,
            seq               INTEGER NOT NULL UNIQUE,
            kind              TEXT NOT NULL CHECK(kind IN ('skip','restore')),
            device_id         TEXT NOT NULL,
            session_id        TEXT NOT NULL,
            thread_host_id    TEXT NOT NULL,
            thread_id         TEXT NOT NULL,
            group_turn_id     TEXT NOT NULL,
            group_item_id     TEXT NOT NULL,
            group_generation  TEXT NOT NULL,
            canonical_payload TEXT NOT NULL,
            payload_digest    TEXT NOT NULL,
            state             TEXT NOT NULL CHECK(state IN ('prepared','claimed','finished')),
            revision_at_start INTEGER NOT NULL,
            command_digest    TEXT,
            claimed_at        INTEGER,
            settled_at        INTEGER,
            native_effect     TEXT,
            native_reason     TEXT,
            created_at        INTEGER NOT NULL
        );
        -- history 线程批量取 + 各组 latest skip（按 seq 最新）走 group 前缀；
        -- recover 枚举遗留作业走 open partial index。
        CREATE INDEX IF NOT EXISTS idx_codex_question_skip_actions_group
            ON codex_question_skip_actions(thread_id, group_turn_id, group_item_id, group_generation, seq);
        CREATE INDEX IF NOT EXISTS idx_codex_question_skip_actions_open
            ON codex_question_skip_actions(state) WHERE state IN ('prepared','claimed');
        "#,
    )?;

    // OpenCode 专属表：主批不做 DDL。仅当所有同名对象都不存在或已是 table 时
    // 引导创建；任一被非表对象占用则整块跳过，交 migrate 的 OpenCode 专属域
    // 分类为 Shape（局部禁旧路），不让专属畸形阻断共享初始化。
    let opencode_table_names = [
        "opencode_outbox_sessions",
        "opencode_outbox_targets",
        "opencode_outbox",
        "opencode_native_reselections",
        "opencode_native_creates",
        "opencode_native_directory_intents",
        "opencode_native_restore_attempts",
        "opencode_native_create_status",
        "opencode_native_rejections",
        "opencode_native_action_timings",
        "opencode_native_actions",
        "opencode_native_claims",
        "opencode_native_routes",
        "opencode_native_revocations",
        "opencode_bridge_retired_incarnations",
        "opencode_bridge_registrations",
        "opencode_rebind_evidence",
    ];
    let opencode_tables_bootstrap_safe = opencode_table_names.iter().all(|name| {
        match conn
            .query_row(
                "SELECT type FROM main.sqlite_schema WHERE name = ?1 COLLATE NOCASE",
                [name],
                |row| row.get::<_, String>(0),
            )
            .optional()
        {
            Ok(None) => true,
            Ok(Some(kind)) => kind.eq_ignore_ascii_case("table"),
            Err(_) => false,
        }
    });
    if opencode_tables_bootstrap_safe {
        conn.execute_batch(
            r#"        -- ===== OpenCode 原生交互：持久动作账本（计划任务 5）=====
        -- 每个远程原生写动作（发给 OpenCode 默认后台 service 的 send/answer/decide/retract）
        -- 一行，action_id 主键 = 最多一次派发（同 id 同指纹 = 同一次派发，绝不第二次写）。
        -- state 状态机见 database/dao/opencode_actions.rs 头注释：
        --   not_sent → dispatching → acknowledged / confirmed / unconfirmed / not_accepted / settled。
        -- 可 claim 的是 `not_sent` 或 `queued` 且 reason_code 为空的行；queued 还须通过暂停/FIFO；`finish(not_sent, …,
        -- reason)` 落下的是墓碑（reason_code 非空），碑文一旦写完就不可再派发、也不再算未决。
        -- claim 在同事务内清除 outbox 可重放载荷，必须在真正网络写之前提交：此后无论
        -- 崩溃、超时还是重启，本行都不会再派发一次。
        -- 只存**指纹与结果元数据**：payload_sha256 由客户端原始意图算出；不存消息正文、表单答案、
        -- 密码或认证头。runtime_*/directory 是目标代际与已归一目录（同端口换 PID 即新代际）。
        -- occupancy_key 非 NULL 表示该动作绑定一个未决请求占用（见 opencode_native_claims）。
        -- 已确认待发意图单独保存；不向动作账本写正文，也不迁移旧 inject_queue。
        CREATE TABLE IF NOT EXISTS opencode_outbox_sessions (
            session_id TEXT PRIMARY KEY,
            revision INTEGER NOT NULL DEFAULT 0,
            paused INTEGER NOT NULL DEFAULT 0
        );
        -- 目标状态按会话与已归一目录隔离；旧表保留用于兼容和迁移。
        CREATE TABLE IF NOT EXISTS opencode_outbox_targets (
            session_id TEXT NOT NULL,
            directory TEXT NOT NULL,
            revision INTEGER NOT NULL DEFAULT 0 CHECK (revision >= 0),
            paused INTEGER NOT NULL DEFAULT 0 CHECK (paused IN (0, 1)),
            PRIMARY KEY (session_id, directory)
        );
        -- Windows 本地控制凭据是 OpenCode 专属对象：主批次不做 DDL，避免同名索引/
        -- 视图阻断全局初始化；不存在时由本函数末尾引导建表，形状/索引/触发器由
        -- migrate 的 OpenCode 专属故障域在验证后处理。
        -- 正文仅在 queued 期间存在；claim 与撤回同事务清除。
        CREATE TABLE IF NOT EXISTS opencode_outbox (
            seq INTEGER PRIMARY KEY AUTOINCREMENT,
            action_id TEXT NOT NULL UNIQUE,
            session_id TEXT NOT NULL,
            command_json TEXT,
            text_summary TEXT NOT NULL,
            attachment_count INTEGER NOT NULL,
            frozen_target_json TEXT,
            frozen_scope TEXT,
            frozen_route_version INTEGER,
            frozen_contract_sha256 TEXT,
            frozen_object_revision TEXT,
            frozen_capability_revision TEXT,
            previous_turn_id TEXT,
            started_turn_id TEXT,
            turn_terminal_evidence TEXT,
            -- 7B 双轨互斥冻结轨道（physical_v2 / h02_legacy；独立伴随列，绝不写入 WindowsSendBinding JSON）。
            attribution_track TEXT,
            upstream_v1 TEXT,
            dispatch_seq_v1 INTEGER,
            dispatch_busy_v1 INTEGER,
            device_gap_v1 INTEGER
        );
        -- OpenCode 专属索引不在这里建：既有表形状未验证前不做 DDL；由 migrate
        -- 的 OpenCode 专属故障域校验后创建。
        CREATE TABLE IF NOT EXISTS opencode_native_reselections (
            device_id TEXT NOT NULL,
            session_id TEXT NOT NULL,
            request_id TEXT NOT NULL,
            state TEXT NOT NULL,
            receipt TEXT,
            PRIMARY KEY (device_id, session_id, request_id)
        );
        -- 原生新建请求在写上游前持久登记，避免回执丢失后重复创建。
        CREATE TABLE IF NOT EXISTS opencode_native_creates (
            device_id TEXT NOT NULL,
            request_id TEXT NOT NULL,
            session_id TEXT,
            record_json TEXT NOT NULL,
            PRIMARY KEY (device_id, request_id)
        );
        -- macOS 历史恢复：持久行只防重，不代替活代际的窗口收据。
        CREATE TABLE IF NOT EXISTS opencode_native_restore_attempts (
            owner_digest BLOB NOT NULL PRIMARY KEY,
            intent_digest BLOB NOT NULL,
            state TEXT NOT NULL CHECK(state IN ('pending','abandoned','not_sent'))
        );
        CREATE TABLE IF NOT EXISTS opencode_native_directory_intents (
            device_id TEXT NOT NULL,
            request_id TEXT NOT NULL,
            intent_sha256 BLOB NOT NULL,
            PRIMARY KEY (device_id, request_id)
        );
        -- Windows 共享新建的**单次持久交付状态**（旧 `window:` 占位本身仍是
        -- unknown，本表缺行一律按 unknown）：unknown → not_started | confirmed
        -- 单向，终态不可放宽。只存身份/意图摘要/已验证会话与逐窗身份，不存首句原文与凭据。
        CREATE TABLE IF NOT EXISTS opencode_native_create_status (
            device_id TEXT NOT NULL,
            request_id TEXT NOT NULL,
            state TEXT NOT NULL DEFAULT 'unknown',
            intent_sha256 BLOB NOT NULL,
            session_id TEXT,
            window_identity TEXT,
            detail TEXT,
            updated_at INTEGER NOT NULL,
            PRIMARY KEY (device_id, request_id)
        );
        -- 前置确定拒绝的 ID 必须跨重启保留，防止同 ID 稍后重新取得写出权。
        -- 只存身份与意图摘要，不存正文、答案或凭据。
        CREATE TABLE IF NOT EXISTS opencode_native_rejections (
            action_id TEXT PRIMARY KEY,
            device_id TEXT NOT NULL,
            session_id TEXT NOT NULL,
            directory TEXT NOT NULL,
            payload_sha256 TEXT NOT NULL,
            reason_code TEXT NOT NULL,
            created_at INTEGER NOT NULL
        );
        -- H5 分段计时账本（每笔动作链尝试一行；同 action 重试 INSERT OR REPLACE 覆盖为
        -- 最后一次尝试）。五段 = 排队（含单飞等待）/归属核对/数据库等待/原生派发/回读；
        -- total_ms = 服务端动作链接收 → 正式回执。不存正文/答案/凭据，只存耗时与
        -- 「派发前预算拒绝」标记（测量账本，绝不参与任何判定）。
        CREATE TABLE IF NOT EXISTS opencode_native_action_timings (
            action_id      TEXT PRIMARY KEY,
            session_id     TEXT NOT NULL,
            operation      TEXT NOT NULL,
            queue_ms       INTEGER NOT NULL,
            ownership_ms   INTEGER NOT NULL,
            database_ms    INTEGER NOT NULL,
            dispatch_ms    INTEGER NOT NULL,
            readback_ms    INTEGER NOT NULL,
            total_ms       INTEGER NOT NULL,
            budget_refused INTEGER NOT NULL DEFAULT 0,
            created_at     INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS opencode_native_actions (
            action_id             TEXT PRIMARY KEY,
            device_id             TEXT NOT NULL,
            session_id            TEXT NOT NULL,
            service_id            TEXT NOT NULL,
            runtime_pid           INTEGER NOT NULL,
            runtime_started_at_ms INTEGER NOT NULL,
            directory             TEXT NOT NULL,
            operation             TEXT NOT NULL,
            request_key           TEXT,
            payload_sha256        TEXT NOT NULL,
            occupancy_key         TEXT,
            state                 TEXT NOT NULL,
            native_id             TEXT,
            reason_code           TEXT,
            -- 派发代次：claim 时写入**本进程**代次。重启恢复只把「代次不是本进程」的
            -- dispatching 改写成 unconfirmed——同进程内另建的 store 实例绝不篡改在飞动作。
            dispatch_epoch        TEXT,
            -- Windows Send 的原动作绑定。旧行没有证据，不从当前选窗补写。
            windows_send_binding  TEXT,
            -- PermissionAlways 派发前在 claim 事务内原子冻结的上游审批详情
            -- （规范化 JSON：{"action":"…","resources":["…"]}）。丢回执时凭该冻结值
            -- 回读 /api/permission/saved，命中同 action+resource 才可 settled。
            -- 非 always 动作与升级前旧行一律 NULL，不推断、不回填。
            permission_rule_json  TEXT,
            -- T4（A04）逐操作修订号证据（可空；旧行不回填、不重放）。
            capability_revision   TEXT,
            object_revision       TEXT,
            -- 7B 双轨互斥冻结轨道（physical_v2 / h02_legacy；独立伴随列，绝不写入 WindowsSendBinding JSON）。
            attribution_track     TEXT,
            created_at            INTEGER NOT NULL,
            updated_at            INTEGER NOT NULL,
            -- 仅在答题认领事务内写一次，旧行无证据保留 NULL，不保存题面或答案。
            answer_context_sha256 TEXT,
            -- 成员修订只用于原生写。版本标记可区分旧行与丢失证据的新行。
            window_scope_revision TEXT,
            window_scope_version INTEGER,
            -- 停止认领时的上游会话和回合，只阻断自动接力，不声称停止已生效。
            stop_target_v1 TEXT,
            -- 只用于防止旧预留升级或降格，不可用作授权。
            previous_dispatch_v1 TEXT,
            -- 仅供孤儿核对确认预留写者，不能充当派发权。旧行保留 NULL。
            reserve_writer_v1 TEXT,
            reserve_gap_v1 INTEGER
        );
        -- 重启恢复/未决判定按会话取其状态；设备维度供属主校验（不给存在性预言机）
        -- 未决请求占用：**每个待答表单/审批恰好一个活占用**，由主键在库内强制（不靠 Rust 判定）。
        -- occupancy_key = "form:<session>:<id>" / "permission:<session>:<id>"；action_id 唯一 =
        -- 一个动作最多占用一个未决请求。只在「从未派发的放弃」或「带整份未生效证据的拒绝」时
        -- 删除行（释放），其余终态保留——同一表单不会出现第二个在途写出。
        CREATE TABLE IF NOT EXISTS opencode_native_claims (
            occupancy_key TEXT PRIMARY KEY,
            action_id     TEXT NOT NULL UNIQUE,
            session_id    TEXT NOT NULL,
            created_at    INTEGER NOT NULL,
            updated_at    INTEGER NOT NULL
        );
        -- 归属路由：一个会话最多一条（session_id 主键），记录本端认领的原生服务代际与目录。
        -- route_state ∈ active / draining：验证开关关闭只降级为 draining（归属与代际保留、
        -- 可原地重新启用）；**任何路径都不删除仍有未决 native 动作的路由行**。
        -- OpenCode Windows 队列 revision 触发器是专属对象：主批次不建，由 migrate
        -- 专属域按全局名称/宿主/类型校验后创建。
        CREATE TABLE IF NOT EXISTS opencode_native_routes (
            session_id            TEXT PRIMARY KEY,
            service_id            TEXT NOT NULL,
            runtime_pid           INTEGER NOT NULL,
            runtime_started_at_ms INTEGER NOT NULL,
            directory             TEXT NOT NULL,
            route_state           TEXT NOT NULL,
            claimed_at            INTEGER NOT NULL,
            updated_at            INTEGER NOT NULL,
            route_version         INTEGER NOT NULL DEFAULT 1
        );
        -- 重绑替换的只读证据伴表（Task 5a，2026-12-03 架构裁决）：撤旧正文与
        -- 写新行在同一事务内完成时，先把「源冻结意图 + 新 Send(Queue) 冻结载荷」
        -- 原子落到本表；正文清除后仍可按新 rebind action_id 关联旧 ID 取证。
        -- 只读证据：不参与队列/claim/恢复派发/预算截断的任何可派发谓词；
        -- 不含凭据（binding_token 在写入前一律清空）。旧行缺证据不回填、不推断。
        CREATE TABLE IF NOT EXISTS opencode_rebind_evidence (
            rebind_action_id      TEXT PRIMARY KEY COLLATE BINARY,
            source_action_id      TEXT NOT NULL,
            format_version        INTEGER NOT NULL,
            source_frozen_json    TEXT NOT NULL,
            source_frozen_sha256  TEXT NOT NULL,
            queued_frozen_json    TEXT NOT NULL,
            queued_frozen_sha256  TEXT NOT NULL,
            created_at            INTEGER NOT NULL
        );
        -- T5（A05–A08）持久反例撤销注册表：仅记录已确认的语义反例（operation）与
        -- 更高优先级的身份反例（identity）。跨刷新/重启生效；不存答案、令牌或凭据。
        -- 单次超时不得写入本表。
        CREATE TABLE IF NOT EXISTS opencode_native_revocations (
            scope_kind      TEXT NOT NULL CHECK (scope_kind IN ('operation', 'identity')),
            platform        TEXT NOT NULL,
            launch_form     TEXT NOT NULL,
            tui_sha256      TEXT NOT NULL,
            service_sha256  TEXT NOT NULL,
            contract_sha256 TEXT NOT NULL DEFAULT '',
            operation       TEXT NOT NULL DEFAULT '',
            reason_code     TEXT NOT NULL,
            created_at_ms   INTEGER NOT NULL,
            PRIMARY KEY (scope_kind, platform, launch_form, tui_sha256, service_sha256, contract_sha256, operation)
        );
        -- OpenCode 服务桥跨重启持久退役代际表（WP-3 / B6）：按 (service_pid, service_creation, incarnation)
        -- 建主键，严禁内存独占与 LRU 淘汰；仅允许基于同源同精度原生进程创建标识的三态清理。
        CREATE TABLE IF NOT EXISTS opencode_bridge_registrations (
            service_pid      INTEGER NOT NULL,
            service_creation INTEGER NOT NULL,
            confirmed        TEXT,
            revision         TEXT NOT NULL,
            PRIMARY KEY (service_pid, service_creation)
        );
        CREATE TABLE IF NOT EXISTS opencode_bridge_retired_incarnations (
            service_pid      INTEGER NOT NULL,
            service_creation INTEGER NOT NULL,
            incarnation      TEXT NOT NULL,
            retired_at_ms    INTEGER NOT NULL,
            PRIMARY KEY (service_pid, service_creation, incarnation)
        );
"#,
        )?;
    } else {
        log::warn!("OpenCode 专属表名被非表对象占用，跳过引导创建，交 migrate 专属域分类");
    }
    // OpenCode 仲裁表是专属对象：只在**不存在**时创建，绝不对既有同名对象
    // （表/视图/畸形表）执行 DDL。既有表形状由 migrate 的 OpenCode 故障域验证；
    // 不匹配时只局部禁旧路，不拖垮共享库。
    let arbitration_object: i64 = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM main.sqlite_schema WHERE name='opencode_action_arbitration' COLLATE NOCASE)",
        [],
        |row| row.get(0),
    )?;
    if arbitration_object == 0 {
        conn.execute_batch(
            "CREATE TABLE opencode_action_arbitration (
                device_id       TEXT NOT NULL,
                session_id      TEXT NOT NULL,
                action_id       TEXT NOT NULL,
                channel         TEXT NOT NULL CHECK(channel IN ('native','legacy')),
                payload_hash    TEXT,
                state           TEXT NOT NULL DEFAULT 'reserved'
                                CHECK(state IN ('reserved','dispatching','sent','submitted','unconfirmed','cancelled')),
                legacy_queue_id INTEGER,
                created_at      INTEGER NOT NULL,
                PRIMARY KEY (device_id, session_id, action_id)
            );",
        )?;
    }
    // Windows OpenCode 队列表：同为专属对象，只在不存在时引导创建；同名非表对象
    // 不在这里报错，交由 migrate 的 OpenCode 故障域分类（局部禁用而非全局失败）。
    for (name, ddl) in [
        (
            "opencode_windows_queue_scopes",
            "CREATE TABLE opencode_windows_queue_scopes (
                scope TEXT PRIMARY KEY,
                identity_json TEXT NOT NULL,
                revision INTEGER NOT NULL DEFAULT 0 CHECK (revision >= 0),
                paused INTEGER NOT NULL DEFAULT 0 CHECK (paused IN (0, 1))
            );",
        ),
        (
            "opencode_windows_queue_credentials",
            "CREATE TABLE opencode_windows_queue_credentials (
                device_id TEXT NOT NULL,
                session_id TEXT NOT NULL,
                token_digest TEXT NOT NULL,
                scope TEXT NOT NULL,
                route_version INTEGER,
                PRIMARY KEY (device_id, session_id, token_digest)
            );",
        ),
        (
            "opencode_windows_queue_actions",
            "CREATE TABLE opencode_windows_queue_actions (
                action_id TEXT PRIMARY KEY,
                scope TEXT NOT NULL,
                route_version INTEGER
            );",
        ),
    ] {
        let exists: i64 = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM main.sqlite_schema WHERE name = ?1 COLLATE NOCASE)",
            [name],
            |row| row.get(0),
        )?;
        if exists == 0 {
            conn.execute_batch(ddl)?;
        }
    }
    // #239: 独占域安装/校验不影响共享库启动。任何失败均由 Stop DAO
    // 在实际访问时重新核验并拒绝；绝不删除/改写同名旧对象。
    if ensure_windows_stop_attempt_schema(conn).is_err() {
        log::warn!("Windows Stop 账本 schema 不可用，专属操作保持禁用");
    }
    Ok(())
}

// #239: 形状必须与本版本安装的 DDL 一致（包含 CHECK、NOT NULL、唯一性与复合
// 持久身份）。不接受「列恰好都在」但缺约束、不同语义的候选或历史同名对象。
const WINDOWS_STOP_ATTEMPT_DDL: &str = "CREATE TABLE codex_windows_stop_attempt (
    host_id TEXT NOT NULL,
    thread_id TEXT NOT NULL,
    turn_id TEXT NOT NULL,
    attempt_id TEXT NOT NULL UNIQUE,
    pause_token TEXT NOT NULL UNIQUE,
    route TEXT NOT NULL CHECK (route IN ('ipc','narrow_ui_stop')),
    phase TEXT NOT NULL CHECK (phase IN ('claimed','accepted','uncertain','interrupted','terminal_verified','resumed')),
    revision INTEGER NOT NULL CHECK (typeof(revision)='integer' AND revision>=1),
    scope_json TEXT NOT NULL,
    pre_watermark_json TEXT NOT NULL,
    dispatcher_json TEXT NOT NULL,
    dispatch_done INTEGER NOT NULL CHECK (dispatch_done IN (0,1)),
    terminal_json TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    reason_code TEXT NOT NULL,
    PRIMARY KEY (host_id, thread_id, turn_id)
)";

fn ensure_windows_stop_attempt_schema(conn: &Connection) -> rusqlite::Result<()> {
    // IF NOT EXISTS 只处理并发首次安装；真实资格由后面的严格 shape 决定。
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM main.sqlite_schema WHERE name='codex_windows_stop_attempt' COLLATE NOCASE)",
        [],
        |r| r.get(0),
    )?;
    if !exists {
        let ddl = WINDOWS_STOP_ATTEMPT_DDL.replacen(
            "CREATE TABLE ",
            "CREATE TABLE IF NOT EXISTS main.",
            1,
        );
        conn.execute_batch(&ddl)?;
    }
    verify_windows_stop_attempt_schema(conn)
}

/// #239: 仅实际 DAO 在自己的同一数据库快照中调用，启动时校验成功不是未来的许可。
/// 保守不接受改写的 DDL（包括等价的人工重建），额外触发器/索引、临时同名对象或
/// 绕过 CHECK 的连接也拒绝。仅拒绝专属域，保护在册 pause 不自动解除。
pub(crate) fn verify_windows_stop_attempt_schema(conn: &Connection) -> rusqlite::Result<()> {
    let ddl: Option<String> = conn.query_row(
        "SELECT sql FROM main.sqlite_schema WHERE type='table' AND name='codex_windows_stop_attempt' AND tbl_name='codex_windows_stop_attempt'",
        [],
        |r| r.get(0),
    ).optional()?;
    if ddl.as_deref() != Some(WINDOWS_STOP_ATTEMPT_DDL) {
        return Err(rusqlite::Error::InvalidQuery);
    }
    let unsafe_schema: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM main.sqlite_schema WHERE tbl_name='codex_windows_stop_attempt' AND type<>'table' AND NOT(type='index' AND sql IS NULL))
             OR EXISTS(SELECT 1 FROM temp.sqlite_schema WHERE name='codex_windows_stop_attempt' COLLATE NOCASE OR tbl_name='codex_windows_stop_attempt' COLLATE NOCASE)",
        [],
        |r| r.get(0),
    )?;
    let check_disabled: bool =
        conn.query_row("PRAGMA ignore_check_constraints", [], |r| r.get(0))?;
    // 确认真实索引，而不只相信 sqlite_schema.sql。
    let unique_shapes = {
        let mut stmt = conn.prepare(
            "SELECT name, origin FROM pragma_index_list('codex_windows_stop_attempt','main') WHERE \"unique\"=1 AND partial=0 ORDER BY name"
        )?;
        let indexes = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut shapes = Vec::new();
        for (name, origin) in indexes {
            let mut stmt = conn.prepare("SELECT name FROM pragma_index_xinfo(?1,'main') WHERE key=1 AND coll='BINARY' AND desc=0 ORDER BY seqno")?;
            let columns = stmt
                .query_map([&name], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            shapes.push((origin, columns));
        }
        shapes.sort();
        shapes
    };
    let expected = vec![
        (
            "pk".into(),
            vec!["host_id".into(), "thread_id".into(), "turn_id".into()],
        ),
        ("u".into(), vec!["attempt_id".into()]),
        ("u".into(), vec!["pause_token".into()]),
    ];
    if unsafe_schema || check_disabled || unique_shapes != expected {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(())
}

#[cfg(test)]
mod stop239_schema_shape_tests {
    use super::*;

    #[test]
    fn stop239_schema_constraints_match_actual_sqlite_writes() {
        let c = Connection::open_in_memory().unwrap();
        init(&c).unwrap();
        verify_windows_stop_attempt_schema(&c).unwrap();
        let insert = |host: &str,
                      thread: &str,
                      turn: &str,
                      attempt: &str,
                      token: &str,
                      route: &str,
                      phase: &str,
                      revision: i64,
                      done: i64| {
            c.execute("INSERT INTO codex_windows_stop_attempt(host_id,thread_id,turn_id,attempt_id,pause_token,route,phase,revision,scope_json,pre_watermark_json,dispatcher_json,dispatch_done,created_at,updated_at,reason_code)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,'{}','{}','{}',?9,1,1,'claimed')",
              rusqlite::params![host,thread,turn,attempt,token,route,phase,revision,done])
        };
        insert("h", "t", "turn", "a", "p", "ipc", "claimed", 1, 0).unwrap();
        assert!(
            insert(
                "h",
                "t",
                "turn",
                "b",
                "q",
                "narrow_ui_stop",
                "claimed",
                1,
                0
            )
            .is_err(),
            "stable composite target"
        );
        assert!(
            insert("h", "t", "new", "a", "q", "ipc", "claimed", 1, 0).is_err(),
            "attempt uniqueness"
        );
        assert!(
            insert("h", "t", "new", "b", "p", "ipc", "claimed", 1, 0).is_err(),
            "token uniqueness"
        );
        assert!(insert("h", "t", "new", "b", "q", "unknown", "claimed", 1, 0).is_err());
        assert!(insert("h", "t", "new", "b", "q", "ipc", "unknown", 1, 0).is_err());
        assert!(insert("h", "t", "new", "b", "q", "ipc", "claimed", 0, 0).is_err());
        assert!(insert("h", "t", "new", "b", "q", "ipc", "claimed", 1, 2).is_err());
        insert(
            "h",
            "other",
            "turn",
            "b",
            "q",
            "narrow_ui_stop",
            "claimed",
            1,
            0,
        )
        .unwrap();
        verify_windows_stop_attempt_schema(&c).unwrap();
        let original: (String,String,i64) = c.query_row("SELECT route,phase,dispatch_done FROM codex_windows_stop_attempt WHERE attempt_id='a'", [], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap();
        assert_eq!(original, ("ipc".into(), "claimed".into(), 0));
    }

    #[test]
    fn stop239_schema_refuses_unknown_object_without_touching_legacy_data() {
        use crate::database::migration::migrate;
        // same-name table, same-shape but missing CHECK, and view all disable only Stop.
        for ddl in [
            "CREATE TABLE codex_windows_stop_attempt (opaque TEXT); INSERT INTO codex_windows_stop_attempt VALUES ('keep');".to_owned(),
            WINDOWS_STOP_ATTEMPT_DDL.replace(" CHECK (route IN ('ipc','narrow_ui_stop'))",""),
            "CREATE VIEW codex_windows_stop_attempt AS SELECT 'keep' AS opaque".to_owned(),
        ] {
            let c=Connection::open_in_memory().unwrap();
            init(&c).unwrap();
            c.execute_batch("DROP TABLE codex_windows_stop_attempt; INSERT INTO codex_queue_pause(thread_id,paused_at,pause_reason,pause_token,pause_turn_id) VALUES('t',1,'windows_stop_review','pause','turn')").unwrap();
            c.execute_batch(&ddl).unwrap();
            let object = || c.query_row("SELECT type,sql FROM main.sqlite_schema WHERE name='codex_windows_stop_attempt'",[],|r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?))).unwrap();
            let before = object();
            migrate(&c).unwrap();
            assert_eq!(object(),before,"不得修改未知同名对象");
            assert!(verify_windows_stop_attempt_schema(&c).is_err());
            assert_eq!(c.query_row("SELECT pause_reason,pause_token FROM codex_queue_pause WHERE thread_id='t'",[],|r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?))).unwrap(),("windows_stop_review".into(),"pause".into()));
        }
    }

    #[test]
    fn stop239_schema_runtime_guard_rejects_changed_shape_or_check_bypass() {
        let c = Connection::open_in_memory().unwrap();
        init(&c).unwrap();
        verify_windows_stop_attempt_schema(&c).unwrap();
        for (create, clear) in [
            ("CREATE TRIGGER steal AFTER UPDATE ON codex_windows_stop_attempt BEGIN SELECT 1; END", "DROP TRIGGER steal"),
            ("CREATE UNIQUE INDEX changed ON codex_windows_stop_attempt(thread_id)", "DROP INDEX changed"),
            ("CREATE TEMP VIEW codex_windows_stop_attempt AS SELECT 1", "DROP VIEW temp.codex_windows_stop_attempt"),
            ("PRAGMA ignore_check_constraints=ON", "PRAGMA ignore_check_constraints=OFF")
        ] {
            c.execute_batch(create).unwrap();
            assert!(verify_windows_stop_attempt_schema(&c).is_err());
            c.execute_batch(clear).unwrap();
            verify_windows_stop_attempt_schema(&c).unwrap();
        }
    }
}
