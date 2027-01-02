use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::{
    inject::create_path::CreateDirectory,
    services::opencode_native::types::{RuntimeKey, ServiceDescriptor},
};
use sha2::{Digest, Sha256};

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct CreateRecord {
    pub request_id: String,
    pub project: CreateDirectory,
    pub runtime: RuntimeKey,
    #[serde(default)]
    original_runtime: Option<RuntimeKey>,
    pub endpoint: String,
    pub version: String,
    credential_hash: [u8; 32],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub correlation_key: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub creation_verified: bool,
    /// 仅最终写入门明确未通过时写入。旧 blocked、断链和未知回执不推断未发。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub create_not_sent: bool,
    /// 在原请求上冻结起窗形态、程序身份与受控环境，不存储环境原文。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_pin: Option<[u8; 32]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program_pin: Option<[u8; 32]>,
    pub session_id: Option<String>,
    pub window: CreateWindow,
    #[serde(default)]
    pub window_attempted: bool,
    #[serde(default)]
    pub confirmed_window: Option<crate::services::opencode_native::binding_gate::LockedWindow>,
    /// 与发布卡同源的 pid、启动时刻、微秒创建代际和 boot 摘要。旧记录不按 PID 补签。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmed_window_identity: Option<String>,
    pub reason_code: Option<String>,
    pub reason: Option<String>,
    pub first_sentence: Option<String>,
    #[serde(default)]
    sentence_hash: Option<[u8; 32]>,
    pub first_action_id: String,
    pub first_sentence_status: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CreateWindow {
    Pending,
    Created,
    Opening,
    Opened,
    Failed,
    Blocked,
}

impl CreateRecord {
    pub fn new(
        device_id: &str,
        request_id: String,
        project: CreateDirectory,
        service: &ServiceDescriptor,
        first_sentence: Option<String>,
    ) -> Self {
        let digest = Sha256::digest(format!("{device_id}\0{request_id}").as_bytes());
        let action_key: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
        Self {
            request_id,
            project,
            runtime: service.runtime.clone(),
            original_runtime: Some(service.runtime.clone()),
            endpoint: service.endpoint.to_string(),
            version: service.version.clone(),
            credential_hash: Sha256::digest(service.password.as_bytes()).into(),
            correlation_key: Some(crate::remote::random_hex_16()),
            creation_verified: false,
            create_not_sent: false,
            launch_pin: None,
            program_pin: None,
            session_id: None,
            window: CreateWindow::Pending,
            window_attempted: false,
            confirmed_window: None,
            confirmed_window_identity: None,
            reason_code: None,
            reason: None,
            first_sentence_status: first_sentence.as_ref().map(|_| "pending".to_owned()),
            sentence_hash: first_sentence
                .as_deref()
                .map(|text| Sha256::digest(text.as_bytes()).into()),
            first_sentence,
            first_action_id: format!("act_create_{action_key}"),
        }
    }

    pub(crate) fn has_verified_creation(&self) -> bool {
        self.session_id.is_some() && (self.creation_verified || self.window == CreateWindow::Opened)
    }

    pub(crate) fn expected_session_id(&self) -> Option<String> {
        self.correlation_key
            .as_ref()
            .map(|key| format!("ses_tuvis_{key}"))
    }

    pub fn matches_intent(&self, raw_directory: &str, first_sentence: Option<&str>) -> bool {
        let text = first_sentence
            .map(str::trim)
            .filter(|text| !text.is_empty());
        let digest: Option<[u8; 32]> = text.map(|text| Sha256::digest(text.as_bytes()).into());
        let directory_matches = raw_directory.trim() == self.project.path
            || crate::inject::create_path::validate_existing(raw_directory)
                .is_ok_and(|candidate| candidate == self.project);
        directory_matches && digest == self.sentence_hash
    }

    pub fn adopt_service(&mut self, service: &ServiceDescriptor) {
        self.original_runtime
            .get_or_insert_with(|| self.runtime.clone());
        self.runtime = service.runtime.clone();
        self.endpoint = service.endpoint.to_string();
        self.version = service.version.clone();
        self.credential_hash = Sha256::digest(service.password.as_bytes()).into();
        self.window = if self.window_attempted && self.window != CreateWindow::Failed {
            CreateWindow::Pending
        } else {
            CreateWindow::Created
        };
        self.confirmed_window = None;
        self.confirmed_window_identity = None;
        self.reason_code = None;
        self.reason = None;
    }

    pub(crate) fn matches_bound_window(
        &self,
        target: &crate::services::opencode_native::types::NativeTarget,
        window: &crate::services::opencode_native::binding_gate::LockedWindow,
    ) -> bool {
        self.window == CreateWindow::Opened
            && self.session_id.as_deref() == Some(target.session_id.as_str())
            && self.runtime == target.runtime
            && self.project.path == target.directory.to_string_lossy()
            && self.confirmed_window.as_ref() == Some(window)
    }

    pub(crate) fn first_command(
        &self,
        binding_token: String,
    ) -> Option<crate::services::opencode_native::types::NativeCommand> {
        use crate::services::opencode_native::types::{
            DeliveryKind, NativeCommand, NativeOperation, SendPayload,
        };
        let text = self.first_sentence.clone()?;
        if text.is_empty() || self.sentence_hash != Some(Sha256::digest(text.as_bytes()).into()) {
            return None;
        }
        Some(NativeCommand {
            action_id: self.first_action_id.clone(),
            session_id: self.session_id.clone()?,
            binding_token,
            operation: NativeOperation::Send(SendPayload {
                text,
                attachment_paths: Vec::new(),
                delivery: DeliveryKind::Queue,
                client_message_id: format!("msg_{}", self.first_action_id),
            }),
        })
    }

    pub fn matches_service(&self, service: &ServiceDescriptor) -> bool {
        let credential_hash: [u8; 32] = Sha256::digest(service.password.as_bytes()).into();
        self.runtime == service.runtime
            && self.endpoint == service.endpoint.as_str()
            && self.version == service.version
            && self.credential_hash == credential_hash
    }
}

#[cfg(target_os = "macos")]
fn restore_keys(device: &str, attempt: &str, sid: &str) -> ([u8; 32], [u8; 32]) {
    let digest = |parts: &[&str]| -> [u8; 32] {
        Sha256::digest(serde_json::to_vec(parts).expect("string array")).into()
    };
    (
        digest(&["oc-history-v1", device, attempt]),
        digest(&["oc-history-intent-v1", device, attempt, sid]),
    )
}

/// 持久行只防重，不存设备、SID、请求 ID 或窗口凭据原文。
#[cfg(target_os = "macos")]
pub(crate) fn reserve_restore(
    conn: &Connection,
    device: &str,
    attempt: &str,
    sid: &str,
) -> rusqlite::Result<bool> {
    let (owner, intent) = restore_keys(device, attempt, sid);
    conn.execute(
        "INSERT INTO main.opencode_native_restore_attempts(owner_digest,intent_digest,state)
        VALUES (?1,?2,'pending') ON CONFLICT(owner_digest) DO NOTHING",
        params![&owner[..], &intent[..]],
    )
    .map(|n| n == 1)
}

#[cfg(target_os = "macos")]
pub(crate) fn restore_state(
    conn: &Connection,
    device: &str,
    attempt: &str,
    sid: &str,
) -> rusqlite::Result<Option<String>> {
    let (owner, intent) = restore_keys(device, attempt, sid);
    conn.query_row(
        "SELECT intent_digest,state FROM main.opencode_native_restore_attempts WHERE owner_digest=?1",
        params![&owner[..]],
        |row| {
            let original: Vec<u8> = row.get(0)?;
            let state: String = row.get(1)?;
            if original != intent || !matches!(state.as_str(), "pending" | "abandoned" | "not_sent")
            {
                return Err(rusqlite::Error::InvalidQuery);
            }
            Ok(state)
        },
    )
    .optional()
}

#[cfg(target_os = "macos")]
pub(crate) fn finish_restore(
    conn: &Connection,
    device: &str,
    attempt: &str,
    sid: &str,
    state: &str,
) -> rusqlite::Result<bool> {
    let (owner, intent) = restore_keys(device, attempt, sid);
    conn.execute(
        "UPDATE main.opencode_native_restore_attempts SET state=?3
        WHERE owner_digest=?1 AND intent_digest=?2 AND state='pending'",
        params![&owner[..], &intent[..], state],
    )
    .map(|n| n == 1)
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn r3_create_restore_attempt_is_bound_across_restart_and_never_reopened() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("isolated.db");
    let conn = Connection::open(&path).unwrap();
    crate::database::schema::init(&conn).unwrap();
    assert!(reserve_restore(&conn, "owner", "id", "sid").unwrap());
    drop(conn);
    let conn = Connection::open(&path).unwrap();
    crate::database::schema::init(&conn).unwrap();
    assert!(!reserve_restore(&conn, "owner", "id", "sid").unwrap());
    assert!(!reserve_restore(&conn, "owner", "id", "other").unwrap());
    assert!(restore_state(&conn, "owner", "id", "other").is_err());
    assert_eq!(restore_state(&conn, "other", "id", "sid").unwrap(), None);
    assert!(finish_restore(&conn, "owner", "id", "sid", "abandoned").unwrap());
    assert!(!finish_restore(&conn, "owner", "id", "sid", "not_sent").unwrap());
    assert!(!reserve_restore(&conn, "owner", "id", "sid").unwrap());
    assert_eq!(
        restore_state(&conn, "owner", "id", "sid")
            .unwrap()
            .as_deref(),
        Some("abandoned")
    );
    conn.execute(
        "UPDATE main.opencode_native_restore_attempts SET intent_digest=x'00'",
        [],
    )
    .unwrap();
    assert!(restore_state(&conn, "owner", "id", "sid").is_err());
    assert!(!reserve_restore(&conn, "owner", "id", "sid").unwrap());
}

fn encode(record: &CreateRecord) -> rusqlite::Result<String> {
    serde_json::to_string(record)
        .map_err(|err| rusqlite::Error::ToSqlConversionFailure(Box::new(err)))
}

pub(crate) fn get(
    conn: &Connection,
    device_id: &str,
    request_id: &str,
) -> rusqlite::Result<Option<CreateRecord>> {
    let json: Option<String> = conn
        .query_row(
            "SELECT record_json FROM opencode_native_creates WHERE device_id = ? AND request_id = ?",
            params![device_id, request_id],
            |row| row.get(0),
        )
        .optional()?;
    json.map(|json| {
        serde_json::from_str(&json).map_err(|err| {
            rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(err))
        })
    })
    .transpose()
}

/// 在 mkdir 前固定请求意图，进程退出或创建回执尚未生成时也不能换目录重用 ID。
pub(crate) fn reserve_directory_intent(
    conn: &Connection,
    device_id: &str,
    request_id: &str,
    directory: &str,
    first_sentence: Option<&str>,
) -> rusqlite::Result<bool> {
    let digest = Sha256::digest(
        serde_json::to_vec(&(directory, first_sentence))
            .map_err(|err| rusqlite::Error::ToSqlConversionFailure(Box::new(err)))?,
    );
    conn.execute(
        "INSERT INTO opencode_native_directory_intents (device_id, request_id, intent_sha256)
         VALUES (?1, ?2, ?3) ON CONFLICT(device_id, request_id) DO NOTHING",
        params![device_id, request_id, &digest[..]],
    )?;
    conn.query_row(
        "SELECT intent_sha256 = ?3 FROM opencode_native_directory_intents
         WHERE device_id = ?1 AND request_id = ?2",
        params![device_id, request_id, &digest[..]],
        |row| row.get(0),
    )
}

pub(crate) fn window_intent_exists(
    conn: &Connection,
    device_id: &str,
    request_id: &str,
) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM opencode_native_directory_intents WHERE device_id=?1 AND request_id=?2)",
        params![device_id, format!("window:{request_id}")],
        |row| row.get(0),
    )
}

/// Windows 共享新建的单次持久交付状态。`unknown` 是默认/兜底，终态只可由
/// `unknown` 单向迁移；`not_started` 与 `confirmed` 之间互不可转，任何终态
/// 都不能放宽回 `unknown`/`not_started` 以换取重投。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CreateRequestState {
    Unknown,
    NotStarted,
    Confirmed,
}

impl CreateRequestState {
    fn parse(raw: &str) -> Self {
        match raw {
            "not_started" => Self::NotStarted,
            "confirmed" => Self::Confirmed,
            // 未知字符串一律按 unknown（fail-closed，绝不猜终态）。
            _ => Self::Unknown,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CreateRequestStatus {
    pub state: CreateRequestState,
    pub session_id: Option<String>,
    /// 已验证的普通逐窗身份（不含 PID/boot 明文，和看板 `windowIdentity` 同源）。
    pub window_identity: Option<String>,
    pub detail: Option<String>,
}

/// 读口自检：运行时对象必须是 main 里的**普通表**（`sqlite_schema.type` 把虚拟表也
/// 记成 table，故用 `pragma_table_list()` 精确判 view/virtual/shadow）。迁移 shape
/// 问题只启用 legacy flag，不能阻止本读口——因此读前必须自己查。不可核对 → None/未知，
/// 绝不据此给可重发许可。
fn create_status_plain_table(conn: &Connection) -> rusqlite::Result<bool> {
    let kind: Option<String> = conn
        .query_row(
            "SELECT type FROM pragma_table_list() \
             WHERE schema COLLATE NOCASE = 'main' \
               AND name = 'opencode_native_create_status' COLLATE NOCASE",
            [],
            |row| row.get(0),
        )
        .optional()?;
    Ok(kind.is_some_and(|value| value.eq_ignore_ascii_case("table")))
}

/// 读请求状态。缺行/同名对象非普通表（含旧 `window:` 占位没有状态行）→ `None`，
/// 调用方按 unknown。所有 SQL 显式限定 main。
pub(crate) fn get_request_status(
    conn: &Connection,
    device_id: &str,
    request_id: &str,
) -> rusqlite::Result<Option<CreateRequestStatus>> {
    if !create_status_plain_table(conn)? {
        return Ok(None);
    }
    conn.query_row(
        "SELECT state, session_id, window_identity, detail FROM main.opencode_native_create_status
         WHERE device_id = ?1 AND request_id = ?2",
        params![device_id, request_id],
        |row| {
            let raw: String = row.get(0)?;
            Ok(CreateRequestStatus {
                state: CreateRequestState::parse(&raw),
                session_id: row.get(1)?,
                window_identity: row.get(2)?,
                detail: row.get(3)?,
            })
        },
    )
    .optional()
}

/// 占位与 POST 同意图请求同时登记 unknown 状态行。只在尚无行时写入；
/// 旧占位没有状态行 → 不会被这里补写（POST 已在 `window_intent_exists` 处拒绝）。
pub(crate) fn reserve_request_status(
    conn: &Connection,
    device_id: &str,
    request_id: &str,
    intent_digest: &[u8; 32],
) -> rusqlite::Result<bool> {
    conn.execute(
        "INSERT INTO main.opencode_native_create_status
           (device_id, request_id, state, intent_sha256, session_id, window_identity, detail, updated_at)
         VALUES (?1, ?2, 'unknown', ?3, NULL, NULL, NULL, ?4)
         ON CONFLICT(device_id, request_id) DO NOTHING",
        params![
            device_id,
            request_id,
            &intent_digest[..],
            chrono::Utc::now().timestamp_millis()
        ],
    )
    .map(|rows| rows == 1)
}

/// 窗口意图占位与单次状态 unknown 行必须在**同一 SQLite 事务**落地，避免
/// 半占位（有意图无状态 → 可读但永远无法落定；有状态无意图 → 同 ID 另起窗）。
pub(crate) struct WindowReservation {
    pub window: bool,
    pub status: bool,
}

pub(crate) fn reserve_window_and_status(
    conn: &Connection,
    device_id: &str,
    request_id: &str,
    intent_digest: &[u8; 32],
) -> rusqlite::Result<WindowReservation> {
    // DeviceStore::with 只给 &Connection；rusqlite 的 unchecked_transaction 支持此形态。
    let tx = conn.unchecked_transaction()?;
    let window = reserve_window_intent(&tx, device_id, request_id, intent_digest)?;
    let status = if window {
        reserve_request_status(&tx, device_id, request_id, intent_digest)?
    } else {
        false
    };
    if !(window && status) {
        // 第二笔冲突/失败必须回滚第一笔——绝不留「有意图占位、无状态行」的半占位。
        tx.rollback()?;
        return Ok(WindowReservation {
            window: false,
            status: false,
        });
    }
    tx.commit()?;
    Ok(WindowReservation {
        window: true,
        status: true,
    })
}

/// 仅当主机有明确证据「从未启动进程」时落 `not_started`。CAS：意图摘要全等 +
/// 当前仍为 unknown；终态不再改写。
pub(crate) fn mark_request_not_started(
    conn: &Connection,
    device_id: &str,
    request_id: &str,
    intent_digest: &[u8; 32],
    detail: Option<&str>,
) -> rusqlite::Result<bool> {
    conn.execute(
        "UPDATE main.opencode_native_create_status
            SET state = 'not_started', detail = ?4, updated_at = ?5
          WHERE device_id = ?1 AND request_id = ?2 AND intent_sha256 = ?3
            AND state = 'unknown'",
        params![
            device_id,
            request_id,
            &intent_digest[..],
            detail,
            chrono::Utc::now().timestamp_millis()
        ],
    )
    .map(|rows| rows == 1)
}

/// 已验证的真实新窗落 `confirmed`（SID + 普通逐窗身份）。CAS 同 `mark_request_not_started`。
pub(crate) fn mark_request_confirmed(
    conn: &Connection,
    device_id: &str,
    request_id: &str,
    intent_digest: &[u8; 32],
    session_id: &str,
    window_identity: &str,
) -> rusqlite::Result<bool> {
    conn.execute(
        "UPDATE main.opencode_native_create_status
            SET state = 'confirmed', session_id = ?4, window_identity = ?5, updated_at = ?6
          WHERE device_id = ?1 AND request_id = ?2 AND intent_sha256 = ?3
            AND state = 'unknown'",
        params![
            device_id,
            request_id,
            &intent_digest[..],
            session_id,
            window_identity,
            chrono::Utc::now().timestamp_millis()
        ],
    )
    .map(|rows| rows == 1)
}

/// 旧进程可能已调用启动器，重启后同一请求不得再起第二扇窗。
///
/// `intent_digest` = 目录 + **实际首句原文**的摘要（空白按空串；与
/// `CreateTaskShared::window_request` 的意图同源）：同 ID 换正文同样落「已占位」，
/// 调用方按 `opencode_window_delivery_unknown` 拒绝——绝不悄悄另发第二条。
pub(crate) fn reserve_window_intent(
    conn: &Connection,
    device_id: &str,
    request_id: &str,
    intent_digest: &[u8; 32],
) -> rusqlite::Result<bool> {
    let key = format!("window:{request_id}");
    conn.execute(
        "INSERT INTO opencode_native_directory_intents (device_id, request_id, intent_sha256)
         VALUES (?1, ?2, ?3) ON CONFLICT(device_id, request_id) DO NOTHING",
        params![device_id, key, &intent_digest[..]],
    )
    .map(|rows| rows == 1)
}

pub(crate) fn reserve(
    conn: &Connection,
    device_id: &str,
    record: &CreateRecord,
) -> rusqlite::Result<bool> {
    let json = encode(record)?;
    conn.execute(
        // 索引列从预留开始阻止历史起窗。创建是否成功只读取 JSON 中已核实的 session_id。
        "INSERT INTO opencode_native_creates (device_id, request_id, session_id, record_json)
         VALUES (?, ?, ?, ?) ON CONFLICT(device_id, request_id) DO NOTHING",
        params![
            device_id,
            record.request_id,
            record
                .session_id
                .clone()
                .or_else(|| record.expected_session_id()),
            json
        ],
    )
    .map(|rows| rows == 1)
}

/// 仅确知未交付且原证据完备的创建请求可由设备显式确认另一代服务。
pub(crate) fn may_rebind(conn: &Connection, record: &CreateRecord) -> rusqlite::Result<bool> {
    Ok(record.has_verified_creation()
        && record.launch_pin.is_some()
        && record.program_pin.is_some()
        && record.correlation_key.is_some()
        && record.expected_session_id() == record.session_id
        && may_dispatch_window(conn, record)?)
}

/// 起窗重试与显式改绑共用“确未交付”判据；缺动作表或不可读时不允许出手。
pub(crate) fn may_dispatch_window(
    conn: &Connection,
    record: &CreateRecord,
) -> rusqlite::Result<bool> {
    Ok(!record.window_attempted
        && record.confirmed_window.is_none()
        && matches!(
            record.window,
            CreateWindow::Created | CreateWindow::Failed | CreateWindow::Pending
        )
        && matches!(
            record.first_sentence_status.as_deref(),
            None | Some("pending")
        )
        && super::opencode_actions::get_action_conn(conn, &record.first_action_id)?.is_none())
}

pub(crate) fn rebind(
    conn: &Connection,
    device: &str,
    before: &CreateRecord,
    after: &CreateRecord,
) -> rusqlite::Result<bool> {
    let tx = conn.unchecked_transaction()?;
    if !may_rebind(&tx, before)?
        || before.program_pin != after.program_pin
        || before.session_id != after.session_id
        || !crate::remote::pairing::device_valid_checked(
            &tx,
            device,
            chrono::Utc::now().timestamp_millis(),
        )?
        || !update(&tx, device, before, after)?
    {
        return Ok(false);
    }
    tx.commit()?;
    Ok(true)
}

/// 整行比较防止迟到的恢复或首句观测覆盖更新状态。
pub(crate) fn update(
    conn: &Connection,
    device_id: &str,
    before: &CreateRecord,
    after: &CreateRecord,
) -> rusqlite::Result<bool> {
    let before_json = encode(before)?;
    let after_json = encode(after)?;
    conn.execute(
        "UPDATE opencode_native_creates SET session_id = ?, record_json = ?
         WHERE device_id = ? AND request_id = ? AND record_json = ?",
        params![
            after
                .session_id
                .clone()
                .or_else(|| after.expected_session_id()),
            after_json,
            device_id,
            before.request_id,
            before_json
        ],
    )
    .map(|rows| rows == 1)
}

/// 首句包括持久待发项都只允许取得同一窗口的派发权。
pub(crate) fn first_sentence_target(
    conn: &Connection,
    device_id: &str,
    action_id: &str,
) -> rusqlite::Result<Option<CreateRecord>> {
    let id: Option<String> = conn.query_row(
        "SELECT request_id FROM opencode_native_creates WHERE device_id = ? AND json_extract(record_json, '$.first_action_id') = ?",
        params![device_id, action_id],
        |row| row.get(0),
    ).optional()?;
    id.map(|request_id| get(conn, device_id, &request_id))
        .transpose()
        .map(Option::flatten)
}

/// 只认原首句匹配的确定拒绝。其它动作行、库错误或空结果不能证明未发。
pub(crate) fn first_sentence_rejection(
    conn: &Connection,
    device: &str,
    record: &CreateRecord,
) -> rusqlite::Result<Option<String>> {
    let Some(command) = record.first_command(String::new()) else {
        return Ok(None);
    };
    if !record.creation_verified
        || record.expected_session_id() != record.session_id
        || super::opencode_actions::get_action_conn(conn, &command.action_id)?.is_some()
    {
        return Ok(None);
    }
    Ok(
        super::opencode_actions::rejection_conn(conn, &command.action_id)?
            .filter(|r| {
                r.device_id == device
                    && r.session_id == command.session_id
                    && r.directory == record.project.path
                    && !r.reason_code.trim().is_empty()
                    && r.payload_sha256
                        == crate::services::opencode_native::actions::payload_sha256(&command)
            })
            .map(|r| r.reason_code),
    )
}

/// 用完整属主与会话边界核对首句正式回执，避免读取或解析另一个设备的动作。
pub(crate) fn first_sentence_action(
    conn: &Connection,
    device: &str,
    record: &CreateRecord,
) -> rusqlite::Result<Option<super::opencode_actions::ActionRow>> {
    let Some(command) = record.first_command(String::new()) else {
        return Ok(None);
    };
    let Some(row) = super::opencode_actions::get_action_conn(conn, &record.first_action_id)? else {
        return Ok(None);
    };
    Ok((row.device_id == device
        && row.session_id == command.session_id
        && row.service_id == record.runtime.service_id
        && row.runtime_pid == i64::from(record.runtime.pid)
        && row.runtime_started_at_ms == record.runtime.started_at_ms
        && row.directory == record.project.path
        && row.operation == "send"
        && row.payload_sha256
            == crate::services::opencode_native::actions::payload_sha256(&command)
        && match row.native_id.as_deref() {
            Some(native) => native == format!("msg_{}", record.first_action_id),
            None => !matches!(
                row.state,
                crate::services::opencode_native::types::ActionState::Confirmed
                    | crate::services::opencode_native::types::ActionState::Acknowledged
            ),
        })
    .then_some(row))
}

// 预期 ID 占位及正式 ID 入账都与历史起窗的最终授权串行，锁顺序为交付锁 → 数据库。
pub(crate) static WINDOW_DELIVERY: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub(crate) fn contains_session(conn: &Connection, session_id: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        // 兼容升级前断链后索引为空的行。未核实的关联 ID 只占用历史入口。
        "SELECT EXISTS(SELECT 1 FROM main.opencode_native_creates WHERE session_id = ?1
            OR (session_id IS NULL AND 'ses_tuvis_' || json_extract(record_json,'$.correlation_key') = ?1))",
        [session_id],
        |row| row.get(0),
    )
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn r3_create_restore_bf1_reserved_sid_survives_reopen_without_claiming_creation() {
    let root = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
    let db = root.path().join("ledger.db");
    let project =
        crate::inject::create_path::validate_existing(root.path().to_str().unwrap()).unwrap();
    let service = ServiceDescriptor {
        runtime: RuntimeKey {
            service_id: "fixture".into(),
            pid: 7,
            started_at_ms: 1000,
        },
        endpoint: "http://127.0.0.1:4242".parse().unwrap(),
        password: "fixture".into(),
        version: "2.2.5".into(),
        explicit: false,
    };
    let record = CreateRecord::new("device", "a".repeat(32), project, &service, None);
    let sid = record.expected_session_id().unwrap();
    let conn = Connection::open(&db).unwrap();
    crate::database::schema::init(&conn).unwrap();
    assert!(reserve(&conn, "device", &record).unwrap());
    let indexed: String = conn
        .query_row(
            "SELECT session_id FROM opencode_native_creates",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(indexed, sid);
    let mut lost = record.clone();
    lost.reason_code = Some("OC_TRANSPORT_FAILED".into());
    assert!(update(&conn, "device", &record, &lost).unwrap());
    drop(conn);
    let conn = Connection::open(&db).unwrap();
    assert!(contains_session(&conn, &sid).unwrap());
    let stored = get(&conn, "device", &record.request_id).unwrap().unwrap();
    assert!(stored.session_id.is_none());
    assert!(!stored.has_verified_creation());
    conn.execute("UPDATE opencode_native_creates SET session_id=NULL", [])
        .unwrap();
    assert!(
        contains_session(&conn, &sid).unwrap(),
        "旧记录也须保护预期 ID"
    );
    assert!(!contains_session(&conn, "ses_other").unwrap());
    let mut confirmed = stored.clone();
    confirmed.session_id = Some(sid.clone());
    confirmed.creation_verified = true;
    assert!(update(&conn, "device", &stored, &confirmed).unwrap());
    assert!(contains_session(&conn, &sid).unwrap());
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn r3_create_restore_rebind_cas_requires_same_owner_program_and_unattempted_creation() {
    use crate::remote::pairing::{persist_device, DeviceStore, NewDevice};
    let root = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
    let project =
        crate::inject::create_path::validate_existing(root.path().to_str().unwrap()).unwrap();
    let mut service = ServiceDescriptor {
        runtime: RuntimeKey {
            service_id: "original".into(),
            pid: 11,
            started_at_ms: 1000,
        },
        endpoint: "http://127.0.0.1:40001".parse().unwrap(),
        password: "fixture".into(),
        version: "2.2.5".into(),
        explicit: false,
    };
    let mut before = CreateRecord::new(
        "owner",
        "a".repeat(32),
        project,
        &service,
        Some("fixture".into()),
    );
    before.launch_pin = Some([1; 32]);
    before.program_pin = Some([2; 32]);
    before.session_id = before.expected_session_id();
    before.creation_verified = true;
    before.window = CreateWindow::Created;
    let mut after = before.clone();
    service.runtime.started_at_ms += 1000;
    after.adopt_service(&service);
    after.launch_pin = Some([3; 32]);
    DeviceStore::memory().with(|conn| {
        persist_device(
            conn,
            &NewDevice {
                id: "owner".into(),
                name: "fixture".into(),
                ua: "fixture".into(),
                origin_ip: "127.0.0.1".into(),
                via: "lan".into(),
                paired_at: chrono::Utc::now().timestamp_millis(),
            },
        )
        .unwrap();
        assert!(reserve(conn, "owner", &before).unwrap());
        assert!(!rebind(conn, "other", &before, &after).unwrap());
        let mut changed = after.clone();
        changed.program_pin = Some([4; 32]);
        assert!(!rebind(conn, "owner", &before, &changed).unwrap());
        assert!(rebind(conn, "owner", &before, &after).unwrap());
        assert!(!rebind(conn, "owner", &before, &after).unwrap());
        let rebound = get(conn, "owner", &before.request_id).unwrap().unwrap();
        assert_eq!(rebound.launch_pin, after.launch_pin);
        assert_eq!(rebound.session_id, before.session_id);
        assert_eq!(rebound.first_action_id, before.first_action_id);
        let mut attempted = rebound.clone();
        attempted.window_attempted = true;
        assert!(!may_rebind(conn, &attempted).unwrap());
        attempted.window_attempted = false;
        attempted.first_sentence_status = Some("unconfirmed".into());
        assert!(!may_rebind(conn, &attempted).unwrap());
    });
}
