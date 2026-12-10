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
    pub session_id: Option<String>,
    pub window: CreateWindow,
    #[serde(default)]
    pub window_attempted: bool,
    #[serde(default)]
    pub confirmed_window: Option<crate::services::opencode_native::binding_gate::LockedWindow>,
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
            session_id: None,
            window: CreateWindow::Pending,
            window_attempted: false,
            confirmed_window: None,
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

    pub fn matches_service(&self, service: &ServiceDescriptor) -> bool {
        let credential_hash: [u8; 32] = Sha256::digest(service.password.as_bytes()).into();
        self.runtime == service.runtime
            && self.endpoint == service.endpoint.as_str()
            && self.version == service.version
            && self.credential_hash == credential_hash
    }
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
        "INSERT INTO opencode_native_creates (device_id, request_id, record_json)
         VALUES (?, ?, ?) ON CONFLICT(device_id, request_id) DO NOTHING",
        params![device_id, record.request_id, json],
    )
    .map(|rows| rows == 1)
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
            after.session_id,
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

/// 用完整属主与会话边界核对首句正式回执，避免读取或解析另一个设备的动作。
pub(crate) fn first_sentence_confirmed(
    conn: &Connection,
    device: &str,
    record: &CreateRecord,
) -> rusqlite::Result<bool> {
    let Some(session_id) = record.session_id.as_deref() else {
        return Ok(false);
    };
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM opencode_native_actions
          WHERE action_id = ?1 AND device_id = ?2 AND session_id = ?3
            AND directory = ?4 AND operation = 'send' AND state = 'confirmed'
            AND native_id = 'msg_' || ?1)",
        params![
            record.first_action_id,
            device,
            session_id,
            record.project.path
        ],
        |row| row.get(0),
    )
}

// 串联原生 ID 入账与通用窗口交付的最终授权。只在首次记入 ID 时取锁。
pub(crate) static WINDOW_DELIVERY: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub(crate) fn contains_session(conn: &Connection, session_id: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM opencode_native_creates WHERE session_id = ?)",
        [session_id],
        |row| row.get(0),
    )
}
