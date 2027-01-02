use rusqlite::{params, Connection, OptionalExtension, Transaction};

use crate::database::migration::ensure_opencode_upload_objects_shape;

/// 对象引用是授权凭据；客户端路径本身不能作为授权。
#[derive(Debug, Clone)]
pub struct UploadObjectRecord {
    pub object_id: String,
    pub device_id: String,
    pub session_id: String,
    pub window_identity: String,
    pub window_pid: i64,
    pub window_creation: i64,
    pub window_boot: String,
    pub service_id: String,
    pub runtime_pid: i64,
    pub runtime_started_at_ms: i64,
    pub service_creation: i64,
    pub address: String,
    pub directory: String,
    pub location: String,
    pub project_id: Option<String>,
    pub copy_path: String,
    pub volume_serial: String,
    pub file_id: String,
    /// 签发时项目根目录的卷序列号（8 位小写十六进制）。消费副本前必须与
    /// 重新打开的项目根逐字相等；升级前签发的旧对象为空串（消费 fail-closed）。
    pub root_volume_serial: String,
    /// 签发时项目根目录的文件 id（16 位小写十六进制）。
    pub root_file_id: String,
    pub size_bytes: i64,
    pub sha256: String,
    pub created_at: i64,
    pub expires_at: i64,
    pub consumed_at: Option<i64>,
    pub consumed_by_action_id: Option<String>,
}

/// 在调用方事务中签发；引用冲突时拒绝，绝不覆盖原授权。
pub fn issue_object(tx: &Transaction<'_>, record: &UploadObjectRecord) -> rusqlite::Result<()> {
    ensure_opencode_upload_objects_shape(tx)?;
    if [
        &record.object_id,
        &record.device_id,
        &record.session_id,
        &record.window_identity,
        &record.window_boot,
        &record.service_id,
        &record.address,
        &record.directory,
        &record.location,
        &record.copy_path,
        &record.volume_serial,
        &record.file_id,
        &record.root_volume_serial,
        &record.root_file_id,
        &record.sha256,
    ]
    .iter()
    .any(|value| value.trim().is_empty())
        || record
            .project_id
            .as_ref()
            .is_some_and(|s| s.trim().is_empty())
        || record.size_bytes < 0
        || record.consumed_at.is_some()
        || record.consumed_by_action_id.is_some()
    {
        return Err(rusqlite::Error::InvalidParameterName(
            "invalid upload object record".into(),
        ));
    }
    tx.execute("INSERT OR ABORT INTO main.opencode_upload_objects
        (object_id,device_id,session_id,window_identity,window_pid,window_creation,window_boot,
         service_id,runtime_pid,runtime_started_at_ms,service_creation,address,directory,location,project_id,
         copy_path,volume_serial,file_id,root_volume_serial,root_file_id,size_bytes,sha256,created_at,expires_at,consumed_at,consumed_by_action_id)
        VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23,?24,NULL,NULL)",
        params![record.object_id,record.device_id,record.session_id,record.window_identity,record.window_pid,
            record.window_creation,record.window_boot,record.service_id,record.runtime_pid,record.runtime_started_at_ms,
            record.service_creation,record.address,record.directory,record.location,record.project_id,record.copy_path,
            record.volume_serial,record.file_id,record.root_volume_serial,record.root_file_id,record.size_bytes,
            record.sha256,record.created_at,record.expires_at])?;
    Ok(())
}

/// 对象行全列投影：签发、预检与既有读取路径共用同一份列清单与行映射，避免
/// 两套口径漂移。
const OBJECT_SELECT: &str = "SELECT object_id,device_id,session_id,window_identity,window_pid,window_creation,window_boot,
        service_id,runtime_pid,runtime_started_at_ms,service_creation,address,directory,location,project_id,
        copy_path,volume_serial,file_id,root_volume_serial,root_file_id,size_bytes,sha256,created_at,expires_at,
        consumed_at,consumed_by_action_id
        FROM main.opencode_upload_objects WHERE object_id=?1 COLLATE BINARY";

fn object_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<UploadObjectRecord> {
    Ok(UploadObjectRecord {
        object_id: row.get(0)?,
        device_id: row.get(1)?,
        session_id: row.get(2)?,
        window_identity: row.get(3)?,
        window_pid: row.get(4)?,
        window_creation: row.get(5)?,
        window_boot: row.get(6)?,
        service_id: row.get(7)?,
        runtime_pid: row.get(8)?,
        runtime_started_at_ms: row.get(9)?,
        service_creation: row.get(10)?,
        address: row.get(11)?,
        directory: row.get(12)?,
        location: row.get(13)?,
        project_id: row.get(14)?,
        copy_path: row.get(15)?,
        volume_serial: row.get(16)?,
        file_id: row.get(17)?,
        root_volume_serial: row.get(18)?,
        root_file_id: row.get(19)?,
        size_bytes: row.get(20)?,
        sha256: row.get(21)?,
        created_at: row.get(22)?,
        expires_at: row.get(23)?,
        consumed_at: row.get(24)?,
        consumed_by_action_id: row.get(25)?,
    })
}

/// 写路径读取：先确保 schema（既有语义，签发/消费事务使用），再按只读投影读取。
pub fn get_object(
    conn: &Connection,
    object_id: &str,
) -> rusqlite::Result<Option<UploadObjectRecord>> {
    ensure_opencode_upload_objects_shape(conn)?;
    get_object_readonly(conn, object_id)
}

/// **只读查询**：不执行惰性 schema 初始化——不建表、不建索引、不写库。
///
/// 派发前预检（附件授权对象校验）必须经由这里：schema 缺失或形状不符时由
/// `query_row` 返回存储错误，调用方按既有受控拒绝收敛，绝不在校验路径上产生
/// 任何 DDL/写；对象行原文由 [`OBJECT_SELECT`]/[`object_from_row`] 与写路径
/// 共用同一口径。
pub fn get_object_readonly(
    conn: &Connection,
    object_id: &str,
) -> rusqlite::Result<Option<UploadObjectRecord>> {
    conn.query_row(OBJECT_SELECT, [object_id], object_from_row)
        .optional()
}

/// 按受控副本路径查找上传授权对象（macOS `physical_v2` 核验设备/会话归属与期望 SHA-256 用）。
///
/// 若 `opencode_upload_objects` 表尚未创建（旧库或未签发过对象），返回 `Ok(None)`。
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub fn find_by_copy_path(
    conn: &Connection,
    copy_path: &str,
) -> rusqlite::Result<Option<UploadObjectRecord>> {
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM main.sqlite_schema WHERE type='table' AND name='opencode_upload_objects')",
        [],
        |row| row.get(0),
    )?;
    if !exists {
        return Ok(None);
    }
    conn.query_row(
        "SELECT object_id,device_id,session_id,window_identity,window_pid,window_creation,window_boot,
                service_id,runtime_pid,runtime_started_at_ms,service_creation,address,directory,location,project_id,
                copy_path,volume_serial,file_id,root_volume_serial,root_file_id,size_bytes,sha256,created_at,expires_at,
                consumed_at,consumed_by_action_id
         FROM main.opencode_upload_objects WHERE copy_path=?1 ORDER BY created_at DESC LIMIT 1",
        params![copy_path],
        object_from_row,
    )
    .optional()
}

/// 原预留一直独占附件，直到同事务写入确定未发送的墓碑。只释放本设备、本动作、
/// 本代目标的对象，已认领、队列、普通操作或仍待核对的行均不能走此出口。
#[cfg(target_os = "macos")]
pub(crate) fn release_unsent_intent(
    conn: &Connection,
    row: &super::opencode_actions::ActionRow,
) -> rusqlite::Result<()> {
    let eligible: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM main.opencode_native_actions a
         WHERE a.action_id=?1 AND a.device_id=?2 AND a.state='not_sent' AND a.reason_code IS NOT NULL
           AND a.operation='send' AND a.previous_dispatch_v1 IS NOT NULL AND a.dispatch_epoch IS NULL
           AND NOT EXISTS(SELECT 1 FROM main.opencode_outbox o WHERE o.action_id=a.action_id))
         AND EXISTS(SELECT 1 FROM main.sqlite_schema WHERE type='table' AND name='opencode_upload_objects')",
        params![row.action_id, row.device_id], |r| r.get(0),
    )?;
    if eligible {
        conn.execute(
            "UPDATE main.opencode_upload_objects SET consumed_at=NULL,consumed_by_action_id=NULL
             WHERE consumed_by_action_id=?1 AND device_id=?2 AND session_id=?3 AND service_id=?4
               AND runtime_pid=?5 AND runtime_started_at_ms=?6 AND directory=?7",
            params![
                row.action_id,
                row.device_id,
                row.session_id,
                row.service_id,
                row.runtime_pid,
                row.runtime_started_at_ms,
                row.directory
            ],
        )?;
        let remains:bool=conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM main.opencode_upload_objects WHERE consumed_by_action_id=?1 AND device_id=?2)",
            params![row.action_id, row.device_id], |r|r.get(0),
        )?;
        if remains {
            return Err(rusqlite::Error::InvalidQuery);
        }
    }
    Ok(())
}

/// 消费以单条条件更新原子认领；调用方须在同一事务完成其余业务校验。
pub fn claim_consume(
    tx: &Transaction<'_>,
    object_id: &str,
    device_id: &str,
    action_id: &str,
    now: i64,
) -> rusqlite::Result<bool> {
    ensure_opencode_upload_objects_shape(tx)?;
    if object_id.trim().is_empty() || device_id.trim().is_empty() || action_id.trim().is_empty() {
        return Err(rusqlite::Error::InvalidParameterName(
            "invalid upload object claim".into(),
        ));
    }
    Ok(tx.execute(
        "UPDATE main.opencode_upload_objects SET consumed_at=?1,consumed_by_action_id=?2
        WHERE object_id=?3 COLLATE BINARY AND device_id=?4 COLLATE BINARY
          AND consumed_at IS NULL AND consumed_by_action_id IS NULL AND expires_at>?1",
        params![now, action_id, object_id, device_id],
    )? == 1)
}

/// 只清理过期未消费授权，保留已消费审计。
pub fn purge_expired(conn: &Connection, now: i64) -> rusqlite::Result<usize> {
    ensure_opencode_upload_objects_shape(conn)?;
    conn.execute("DELETE FROM main.opencode_upload_objects WHERE expires_at<=?1 AND consumed_at IS NULL AND consumed_by_action_id IS NULL", [now])
}
