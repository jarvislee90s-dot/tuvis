pub mod connection;
pub mod dao;
pub(crate) mod first_run;
pub mod migration;
pub mod schema;

// 重新导出 DAO 模块，保持 crate::database::xxx 引用兼容
pub use dao::agent_tool;
pub use dao::extension;
pub use dao::preset;
pub use dao::session;
pub use dao::settings;

// 重新导出公共类型（保持 crate::database::Type -> crate::database::Type 兼容）
pub use dao::agent_tool::SubAgentRecord;
pub use dao::base_snapshot::BaseSnapshotItemRecord;
pub use dao::extension::{AssignmentRecord, ExtensionRecord};
pub use dao::preset::{PresetItemRecord, PresetRecord};
pub use dao::stash::StashEntryRecord;

// 重新导出公共函数
pub use dao::agent_tool::{
    enabled_tool_ids, ensure_tool_rows, get_tool_enabled, list_sub_agents, set_tool_enabled,
};
pub use dao::archive::{
    agent_type_from_tool_id, delete_archive, query_archive_all, register_sessions,
    ArchiveDeleteTarget, SessionArchiveRow,
};
pub use dao::base_snapshot::{
    destroy_base_snapshot, get_base_snapshot, save_base_snapshot, set_active_preset,
};
pub use dao::board_hidden::{board_hidden_hide, board_hidden_ids, board_hidden_unhide};
pub use dao::extension::{
    delete_assignments_for, delete_assignments_for_on, delete_extension, delete_extension_on,
    disable_subagent_assignment, ensure_extension, ensure_extension_on, insert_extension,
    insert_extension_on, list_all_assignments, list_all_assignments_on, list_assignments,
    list_extensions, list_extensions_on, list_registered_native_names, migrate_backslash_skill_ids,
    upsert_assignment, upsert_assignment_on, upsert_assignment_with_subagent,
    upsert_assignment_with_subagent_on,
};
pub use dao::preset::{
    create_preset, create_preset_with_meta, delete_preset, get_preset, get_preset_items,
    list_presets, record_preset_application, record_preset_application_subagent, update_preset,
};
pub use dao::resource_binding::{
    delete_resource_binding, get_resource_binding, list_resource_bindings, tool_allowed,
    upsert_resource_binding, ResourceBindingRecord,
};
pub use dao::session::{cleanup_stale_sessions, find_status, update_session_status};
pub use dao::settings::{get_setting, set_setting};
pub use dao::stash::{mark_stash_restored, record_stash, unrestored_stash};
pub use dao::tool_resident::{
    delete_tool_residents_for, delete_tool_residents_for_on, is_tool_resident, is_tool_resident_on,
    list_tool_residents, set_tool_resident, set_tool_resident_on,
};
pub use dao::unread::UnreadSessionRecord;
pub use dao::unread::{
    clear_tool as clear_unread_tool, delete as delete_unread, list as list_unread_sessions,
};
pub use dao::usage::{
    count_rows_conn, load_cursors_conn, load_sessions_conn, purge_detail_before_conn,
    query_counters_conn, query_daily_conn, query_detail_conn, save_cursors_conn, upsert_daily_conn,
    upsert_detail_conn, upsert_session_conn, CounterAggRow, DailyAggRow, DetailAggRow,
    SessionDimRow,
};

/// 初始化数据库（兼容旧 store::init() 调用）。
///
/// M4+F3：**全量初始化**（open→schema→seed→migrate→工具行种子）整体在
/// [`connection::DB`] 的有界初始化内完成（`open_and_init_with_backoff`）——
/// 短暂锁争用预算内自动恢复；持续占锁 → `DB_INIT_RETRY_EXHAUSTED` exit 3；
/// 迁移/schema/约束等持续错误 → `DB_INIT_FATAL`（步骤名+原因）exit 3，
/// 绝不带病继续（此前迁移失败只记日志、种子错误被吞，属「假完成」）。
/// 全部成功后才写 init-complete 标记（F3：PID+started 绑定，候选语境）。
static LEGACY_RECOVERY_FAILED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// hold 物化（升级期）与普通派发共享的进程内屏障：写锁在 hold 扫描事务外持有，
/// 读锁覆盖「选择行 → 首终端副作用 → 结算」。仅解决本进程并发交错；跨进程并发
/// 的持久互斥仍需独立审查/测试（不把 OpenCode 防重协议施加给其它 CLI）。
pub(crate) static DISPATCH_HOLD_BARRIER: std::sync::RwLock<()> = std::sync::RwLock::new(());

pub(crate) fn legacy_recovery_failed() -> bool {
    LEGACY_RECOVERY_FAILED.load(std::sync::atomic::Ordering::Acquire)
}

/// OpenCode 独占形状/启动冻结被形状守卫拒绝时置位（不影响共享库与其它 CLI）。
/// 真实 DB 错误不落到这里，由 [`fatal_db_init`] 直接 fatal。
pub(crate) fn mark_legacy_recovery_failed(reason: &str) {
    LEGACY_RECOVERY_FAILED.store(true, std::sync::atomic::Ordering::Release);
    log::error!("OpenCode 旧路局部禁用（共享库继续可用）: {reason}");
}

/// 启动期数据库初始化 fatal：结构化日志 + 固定退出码 3（与连接初始化一致）。
/// 只用于 CORRUPT/NOTADB/I/O/共享表/约束等不可归因于 OpenCode 独占形状的错误。
fn fatal_db_init(step: &str, reason: &str) -> ! {
    log::error!("DB_INIT_FATAL: {step}: 数据库启动步骤失败（不降级继续）: {reason}");
    std::process::exit(3);
}

pub fn init() {
    connection::init();
    // 兼容认领中断行冻结：只读 inject_queue 自身列，无 OpenCode 旁表依赖；
    // 任何失败都是共享 DB 层错误 → fatal，不吞。
    let compat = match connection::DB.lock() {
        Ok(conn) => dao::inject_queue::freeze_compat_dispatching_after_restart(&conn)
            .map(|_| ())
            .map_err(|e| e.to_string()),
        Err(e) => Err(e.to_string()),
    };
    if let Err(error) = compat {
        fatal_db_init("DB_STARTUP_COMPAT_FREEZE_FAIL", &error);
    }
    // OpenCode 启动冻结：仅在 OpenCode 旧路未被形状故障局部禁用时执行。
    // 形状守卫拒绝 → 局部禁用；其它错误（CORRUPT/NOTADB/I/O/共享表）→ fatal。
    if !legacy_recovery_failed() {
        let recovery = match connection::DB.lock() {
            Ok(conn) => dao::opencode_action_arbitration::freeze_legacy_after_restart(&conn),
            Err(e) => {
                fatal_db_init("DB_STARTUP_OPENCODE_FREEZE_FAIL", &e.to_string());
            }
        };
        match recovery {
            Ok(_) => {}
            Err(rusqlite::Error::InvalidQuery) => mark_legacy_recovery_failed(
                "DB_STARTUP_OPENCODE_FREEZE_FAIL: OpenCode 旧路启动冻结被独占形状守卫拒绝",
            ),
            Err(e) => fatal_db_init("DB_STARTUP_OPENCODE_FREEZE_FAIL", &e.to_string()),
        }
    }
    // F3：全量初始化成功的进程才写标记（脚本就绪判定 = 本次 spawn 的候选 PID
    // 对应的标记）；此处到达即意味着有界初始化已完整走完。
    connection::mark_init_complete_if_candidate();
}
