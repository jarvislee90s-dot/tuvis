//! Windows 逐窗路由：完整窗键独立存储，不读取或回退旧 SID 路由。
//! 写操作接受调用方持有的事务，使重选结果和路由 CAS 能共同提交或回滚。
//!
//! 除 `RouteKey` 外的全部定义仅 Windows 使用（逐窗路由表只在该平台存在）；
//! `RouteKey` 保持跨平台可编译，因为 Windows 期望窗结构跨平台出现在动作账本
//! 签名里，但该结构只在 Windows 构造。
#[cfg(any(windows, target_os = "macos"))]
use rusqlite::{params, Connection, OptionalExtension, Transaction};

#[cfg(any(windows, target_os = "macos"))]
use crate::database::migration::ensure_windows_window_routes_shape;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RouteKey {
    pub session_id: String,
    pub window_identity: String,
    pub window_pid: i64,
    pub window_creation: i64,
    pub window_boot: String,
}

#[cfg(any(windows, target_os = "macos"))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RouteCandidate {
    pub window_started_at_ms: i64,
    pub anchor_route_version: i64,
    pub service_id: String,
    pub runtime_pid: i64,
    pub runtime_started_at_ms: i64,
    pub service_creation: i64,
    pub directory: String,
    pub normalized_address: String,
    pub location: String,
    pub project_id: Option<String>,
    pub route_state: String,
    /// 已有行的预期版本；首次插入必须为 None。
    pub expected_version: Option<i64>,
    pub now: i64,
}

#[cfg(any(windows, target_os = "macos"))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WindowRouteRow {
    pub key: RouteKey,
    pub candidate: RouteCandidate,
    pub route_version: i64,
    pub created_at: i64,
    pub updated_at: i64,
}

#[cfg(any(windows, target_os = "macos"))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReselectionCandidate {
    pub service_id: String,
    pub runtime_pid: i64,
    pub runtime_started_at_ms: i64,
    pub service_creation: i64,
    pub directory: String,
    pub normalized_address: String,
    pub location: String,
    pub project_id: Option<String>,
    pub candidate_route_version: i64,
    pub original_route_version: i64,
    pub now: i64,
}

/// 一条重选收据 + 它所属的完整窗键与请求 ID（状态查询/同窗隔离共用）。
///
/// 收据主键含完整窗键，因此窗口关闭后仍能按 `(device, session, window_identity,
/// request)` 精确读回；同一请求跨窗命中多行时调用方必须拒绝，不得按行序猜窗。
#[cfg(any(windows, target_os = "macos"))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReselectionRecord {
    pub key: RouteKey,
    pub request_id: String,
    pub candidate: ReselectionCandidate,
    pub state: String,
    pub result: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

#[cfg(any(windows, target_os = "macos"))]
fn valid_key(key: &RouteKey) -> bool {
    !key.session_id.is_empty()
        && !key.window_identity.is_empty()
        && key.window_pid > 0
        && key.window_creation > 0
        && !key.window_boot.is_empty()
}

#[cfg(any(windows, target_os = "macos"))]
fn valid_target(
    service: &str,
    pid: i64,
    started: i64,
    creation: i64,
    directory: &str,
    address: &str,
    location: &str,
) -> bool {
    !service.is_empty()
        && pid > 0
        && started > 0
        && creation > 0
        && !directory.is_empty()
        && !address.is_empty()
        && !location.is_empty()
}

/// 返回 false 表示版本冲突；插入版本为 1，更新严格递增一次。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn reserve_window_route(
    tx: &Transaction<'_>,
    key: &RouteKey,
    c: &RouteCandidate,
) -> rusqlite::Result<bool> {
    ensure_windows_window_routes_shape(tx)?;
    if !valid_key(key)
        || c.window_started_at_ms <= 0
        || c.anchor_route_version <= 0
        || c.route_state.is_empty()
        || !valid_target(
            &c.service_id,
            c.runtime_pid,
            c.runtime_started_at_ms,
            c.service_creation,
            &c.directory,
            &c.normalized_address,
            &c.location,
        )
    {
        return Err(rusqlite::Error::InvalidParameterName(
            "invalid window route identity".into(),
        ));
    }
    let changed = if let Some(version) = c.expected_version {
        tx.execute("UPDATE main.opencode_windows_window_routes SET window_started_at_ms=?6, anchor_route_version=?7, service_id=?8, runtime_pid=?9, runtime_started_at_ms=?10, service_creation=?11, directory=?12, normalized_address=?13, location=?14, project_id=?15, route_state=?16, route_version=route_version+1, updated_at=?17 WHERE session_id=?1 AND window_identity=?2 AND window_pid=?3 AND window_creation=?4 AND window_boot=?5 AND route_version=?18",
            params![key.session_id,key.window_identity,key.window_pid,key.window_creation,key.window_boot,c.window_started_at_ms,c.anchor_route_version,c.service_id,c.runtime_pid,c.runtime_started_at_ms,c.service_creation,c.directory,c.normalized_address,c.location,c.project_id,c.route_state,c.now,version])?
    } else {
        tx.execute("INSERT INTO main.opencode_windows_window_routes (session_id,window_identity,window_pid,window_creation,window_boot,window_started_at_ms,anchor_route_version,service_id,runtime_pid,runtime_started_at_ms,service_creation,directory,normalized_address,location,project_id,route_state,route_version,created_at,updated_at) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,1,?17,?17) ON CONFLICT(session_id,window_identity,window_pid,window_creation,window_boot) DO NOTHING",
            params![key.session_id,key.window_identity,key.window_pid,key.window_creation,key.window_boot,c.window_started_at_ms,c.anchor_route_version,c.service_id,c.runtime_pid,c.runtime_started_at_ms,c.service_creation,c.directory,c.normalized_address,c.location,c.project_id,c.route_state,c.now])?
    };
    Ok(changed == 1)
}

/// 首次创建路由；完整窗键已存在时保留原行。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn create_window_route_if_absent(
    tx: &Transaction<'_>,
    key: &RouteKey,
    candidate: &RouteCandidate,
) -> rusqlite::Result<bool> {
    let mut candidate = candidate.clone();
    candidate.expected_version = None;
    reserve_window_route(tx, key, &candidate)
}

/// 以完整窗键和预期版本原子更新候选，成功时版本只递增一次。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn update_window_route_candidate_cas(
    tx: &Transaction<'_>,
    key: &RouteKey,
    expected_version: i64,
    candidate: &RouteCandidate,
) -> rusqlite::Result<bool> {
    let mut candidate = candidate.clone();
    candidate.expected_version = Some(expected_version);
    reserve_window_route(tx, key, &candidate)
}

#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn get_window_route(
    conn: &Connection,
    key: &RouteKey,
) -> rusqlite::Result<Option<WindowRouteRow>> {
    ensure_windows_window_routes_shape(conn)?;
    if !valid_key(key) {
        return Ok(None);
    }
    conn.query_row("SELECT window_started_at_ms,anchor_route_version,service_id,runtime_pid,runtime_started_at_ms,service_creation,directory,normalized_address,location,project_id,route_state,route_version,created_at,updated_at FROM main.opencode_windows_window_routes WHERE session_id=?1 AND window_identity=?2 AND window_pid=?3 AND window_creation=?4 AND window_boot=?5",
        params![key.session_id,key.window_identity,key.window_pid,key.window_creation,key.window_boot], |r| {
            let version = r.get(11)?;
            Ok(WindowRouteRow { key: key.clone(), candidate: RouteCandidate { window_started_at_ms:r.get(0)?, anchor_route_version:r.get(1)?, service_id:r.get(2)?, runtime_pid:r.get(3)?, runtime_started_at_ms:r.get(4)?, service_creation:r.get(5)?, directory:r.get(6)?, normalized_address:r.get(7)?, location:r.get(8)?, project_id:r.get(9)?, route_state:r.get(10)?, expected_version:Some(version), now:r.get(13)? }, route_version:version, created_at:r.get(12)?, updated_at:r.get(13)? })
        }).optional()
}

/// 旧写入口归属屏障（Windows）：该会话是否存在任一 `active` 逐窗路由。
/// 只读、零写；表形状不可用按真实错误返回（调用方 fail closed）。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn has_active_session_route_conn(
    conn: &Connection,
    session_id: &str,
) -> rusqlite::Result<bool> {
    if session_id.is_empty() {
        return Ok(false);
    }
    ensure_windows_window_routes_shape(conn)?;
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM main.opencode_windows_window_routes WHERE session_id=?1 AND route_state='active')",
        [session_id],
        |row| row.get(0),
    )
}

/// 重复请求保留原候选，调用方可读取既有行并核对意图。
///
/// `original_route_version` = 0 表示本窗尚无持久路由行（首次插入）；>0 表示本次
/// 切换锚定的原行版本（CAS 期望值），两者都记录在收据里供状态查询核对。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn reserve_reselection(
    tx: &Transaction<'_>,
    device: &str,
    key: &RouteKey,
    request: &str,
    c: &ReselectionCandidate,
) -> rusqlite::Result<bool> {
    ensure_windows_window_routes_shape(tx)?;
    if !valid_key(key)
        || device.is_empty()
        || request.is_empty()
        || c.candidate_route_version <= 0
        || c.original_route_version < 0
        || !valid_target(
            &c.service_id,
            c.runtime_pid,
            c.runtime_started_at_ms,
            c.service_creation,
            &c.directory,
            &c.normalized_address,
            &c.location,
        )
    {
        return Err(rusqlite::Error::InvalidParameterName(
            "invalid reselection identity".into(),
        ));
    }
    Ok(tx.execute("INSERT INTO main.opencode_windows_window_reselections (device_id,session_id,window_identity,window_pid,window_creation,window_boot,request_id,service_id,runtime_pid,runtime_started_at_ms,service_creation,directory,normalized_address,location,project_id,candidate_route_version,original_route_version,state,result,created_at,updated_at) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,'in_progress',NULL,?18,?18) ON CONFLICT(device_id,session_id,window_identity,window_pid,window_creation,window_boot,request_id) DO NOTHING", params![device,key.session_id,key.window_identity,key.window_pid,key.window_creation,key.window_boot,request,c.service_id,c.runtime_pid,c.runtime_started_at_ms,c.service_creation,c.directory,c.normalized_address,c.location,c.project_id,c.candidate_route_version,c.original_route_version,c.now])? == 1)
}

#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn finish_reselection(
    tx: &Transaction<'_>,
    device: &str,
    key: &RouteKey,
    request: &str,
    state: &str,
    result: Option<&str>,
    now: i64,
) -> rusqlite::Result<bool> {
    ensure_windows_window_routes_shape(tx)?;
    if !valid_key(key)
        || device.is_empty()
        || request.is_empty()
        || !matches!(state, "committed" | "not_applied")
    {
        return Err(rusqlite::Error::InvalidParameterName(
            "invalid reselection result".into(),
        ));
    }
    Ok(tx.execute("UPDATE main.opencode_windows_window_reselections SET state=?8,result=?9,updated_at=?10 WHERE device_id=?1 AND session_id=?2 AND window_identity=?3 AND window_pid=?4 AND window_creation=?5 AND window_boot=?6 AND request_id=?7 AND state='in_progress'", params![device,key.session_id,key.window_identity,key.window_pid,key.window_creation,key.window_boot,request,state,result,now])? == 1)
}

/// 按 `(device, session, 可选 window_identity, request)` 读取重选收据。
///
/// 只做收据读回，不触碰路由行；窗口已关闭（观察消失）时仍能凭持久收据查询。
/// `window_identity` 缺省时允许跨窗匹配（最多取 2 行用于消歧），命中多行由调用方
/// 要求客户端显式带窗——本函数绝不按行序或时间替调用方选窗。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn find_reselection_rows(
    conn: &Connection,
    device: &str,
    session_id: &str,
    window_identity: Option<&str>,
    request: &str,
) -> rusqlite::Result<Vec<ReselectionRecord>> {
    ensure_windows_window_routes_shape(conn)?;
    if device.is_empty() || session_id.is_empty() || request.is_empty() {
        return Ok(Vec::new());
    }
    let mut stmt = conn.prepare(
        "SELECT window_identity,window_pid,window_creation,window_boot,request_id,service_id,runtime_pid,runtime_started_at_ms,service_creation,directory,normalized_address,location,project_id,candidate_route_version,original_route_version,state,result,created_at,updated_at \
         FROM main.opencode_windows_window_reselections \
         WHERE device_id=?1 AND session_id=?2 AND request_id=?3 AND (?4 IS NULL OR window_identity=?4) \
         ORDER BY created_at,window_identity,window_pid LIMIT 2",
    )?;
    let rows = stmt.query_map(params![device, session_id, request, window_identity], |r| {
        Ok(ReselectionRecord {
            key: RouteKey {
                session_id: session_id.to_owned(),
                window_identity: r.get(0)?,
                window_pid: r.get(1)?,
                window_creation: r.get(2)?,
                window_boot: r.get(3)?,
            },
            request_id: r.get(4)?,
            candidate: ReselectionCandidate {
                service_id: r.get(5)?,
                runtime_pid: r.get(6)?,
                runtime_started_at_ms: r.get(7)?,
                service_creation: r.get(8)?,
                directory: r.get(9)?,
                normalized_address: r.get(10)?,
                location: r.get(11)?,
                project_id: r.get(12)?,
                candidate_route_version: r.get(13)?,
                original_route_version: r.get(14)?,
                now: r.get(17)?,
            },
            state: r.get(15)?,
            result: r.get(16)?,
            created_at: r.get(17)?,
            updated_at: r.get(18)?,
        })
    })?;
    rows.collect()
}
