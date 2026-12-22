//! Claude CLI 单独停止当前回合。只允许一次绑定的 ESC，不推进队列。
use super::*;
use axum::http::HeaderMap;
use serde_json::json;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Request {
    session_id: String,
    expected_host_id: String,
    agent_type: String,
    pid: u32,
    stop_token: Option<String>,
}

pub(crate) async fn preview(
    State(st): State<Arc<RemoteState>>,
    headers: HeaderMap,
    Json(req): Json<Request>,
) -> Response {
    handle(st, headers, req, false).await
}

pub(crate) async fn stop(
    State(st): State<Arc<RemoteState>>,
    headers: HeaderMap,
    Json(req): Json<Request>,
) -> Response {
    handle(st, headers, req, true).await
}

async fn handle(st: Arc<RemoteState>, headers: HeaderMap, req: Request, write: bool) -> Response {
    if antigravity::target(&req.agent_type, &req.session_id) {
        return antigravity::denied();
    }
    if let Some(error) = confirmed_host_guard(&st, &req.expected_host_id) {
        return error;
    }
    if req.agent_type != "claude" || req.pid == 0 || req.session_id.trim().is_empty() {
        return bad_request();
    }
    let Some(device) = device_identity(&st, &headers) else {
        return forbidden_defense();
    };
    if write
        && req
            .stop_token
            .as_deref()
            .is_none_or(|v| v.trim().is_empty())
    {
        return target_changed_response();
    }
    #[cfg(not(target_os = "macos"))]
    let result: Option<serde_json::Value> = {
        let _ = device;
        None
    };
    #[cfg(target_os = "macos")]
    let result = tokio::task::spawn_blocking(move || run(&st, &req, device, write)).await;
    #[cfg(target_os = "macos")]
    let Ok(result) = result
    else {
        return json_no_store(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"error":"stop_unconfirmed"}),
        );
    };
    match result {
        Some(value) => json_no_store(StatusCode::OK, value),
        None if !write => json_no_store(StatusCode::OK, json!({"stopToken":null})),
        None => target_changed_response(),
    }
}

#[cfg(target_os = "macos")]
fn busy(lines: &[String]) -> bool {
    // 历史正文中提到的快捷键不能充当忙态。必须是当前输入框紧邻的底栏。
    let mut tail = lines
        .iter()
        .rev()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty());
    let Some(footer) = tail.next() else {
        return false;
    };
    let Some(bottom) = tail.next() else {
        return false;
    };
    let Some(prompt) = tail.next() else {
        return false;
    };
    let Some(top) = tail.next() else { return false };
    let border = |s: &str| s.starts_with("────") && s.chars().all(|c| c == '─');
    matches!(prompt, "❯" | ">")
        && border(bottom)
        && (border(top) || crate::inject::mode::claude_named_divider(top))
        && footer
            .to_ascii_lowercase()
            .contains(crate::inject::confirm::turn_busy_marker())
        && !macos_has_active_approval(lines)
        && !crate::inject::mode::screen_has_active_question("claude", lines)
}

#[cfg(target_os = "macos")]
fn run(
    st: &Arc<RemoteState>,
    req: &Request,
    (device, name): (String, String),
    write: bool,
) -> Option<serde_json::Value> {
    use crate::inject::{
        macos_console::{ScopedScreenTarget, ScreenReadTarget},
        queue,
    };
    use crate::session::{AgentType, ProcessForm};
    let sid = &req.session_id;
    let pid = req.pid;
    // 读屏预检不能持有队列派发锁，否则恰好到来的手动发送或接力事件会让位。
    let _flight = if write {
        Some(queue::try_acquire_inflight(sid)?)
    } else {
        None
    };
    let key = format!("claude-stop:{sid}");
    let table = &st.capability_table;
    let generation = || {
        table
            .menu_screens
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .map(|entry| entry.generation)
    };
    let observed_generation = generation();
    let snapshot = (st.fresh_session_snapshot)(if write {
        FreshSessionMode::Forced
    } else {
        FreshSessionMode::Cached
    });
    let mut matches = snapshot
        .data
        .sessions
        .iter()
        .filter(|s| s.id == *sid && s.agent_type == AgentType::Claude);
    let session = matches.next()?;
    if snapshot.degraded
        || matches.next().is_some()
        || session.pid != pid
        || session.form != ProcessForm::Cli
        || !queue::is_running(&session.status)
    {
        return None;
    }
    if !queue::claude_target_unambiguous(&snapshot.data.sessions, session) {
        return None;
    }
    let _permit = policy::acquire_legacy(&st.store, AgentType::Claude).ok()?;
    let home = (st.home_source)()?;
    let prompt = || match crate::remote::content::claude_turn(std::path::Path::new(&home), sid)? {
        crate::remote::content::ClaudeTurn::Active(id) => Some(id),
        crate::remote::content::ClaudeTurn::Ended => None,
    };
    let turn = prompt()?;
    let _scope = ScopedScreenTarget::begin();
    let read = || (st.screen_probe)(sid, pid);
    if !busy(&read()?) {
        return None;
    }
    let target = ScreenReadTarget::current(pid)?;
    if !target.identity.foreground {
        return None;
    }
    let mut hash = Sha256::new();
    hash.update(serde_json::to_vec(&("claude-stop", sid, pid, &req.expected_host_id, &turn)).ok()?);
    if !hash_screen_target(&mut hash, pid) {
        return None;
    }
    let digest = sha256_hex(&hash.finalize());
    // 按回合去重，多个已配对设备也只能消费一次；对外令牌再绑定发起设备。
    let token_for = |raw: String| sha256_hex(format!("{raw}\0{device}").as_bytes());
    if !write {
        // 只在发布时短暂串行。旧预检不可覆盖后续回合，也不能重开已消费的令牌。
        let _publish = queue::try_acquire_inflight(sid)?;
        if observed_generation != generation() {
            return None;
        }
        let token =
            observe_menu_identity(table, &key, Some(("claude-stop", &digest))).map(token_for);
        return Some(json!({"stopToken":token}));
    }
    let expected = signed_screen_identity(table, &key, "claude-stop", &digest).map(token_for)?;
    if req.stop_token.as_ref() != Some(&expected) {
        return None;
    }
    let verify = |lines: &[String]| {
        busy(lines)
            .then_some(())
            .ok_or_else(|| "INJECT_SCREEN_ABORT: 终端已不再显示运行中的回合".to_string())
    };
    let claim = || {
        if prompt().as_ref() != Some(&turn)
            || confirmed_host_guard(st, &req.expected_host_id).is_some()
        {
            return Err("INJECT_TARGET_DRIFT: 回合已变化".to_string());
        }
        let mut entries = table.menu_screens.lock().unwrap_or_else(|e| e.into_inner());
        let entry = entries
            .get_mut(&key)
            .filter(|e| !e.consumed && e.observed.as_ref().is_some_and(|(_, d)| d == &digest))
            .ok_or_else(|| "INJECT_TARGET_DRIFT: 停止请求已失效".to_string())?;
        entry.consumed = true;
        Ok(())
    };
    let result = st.injector.locate_and_send_key_bound_deadline_checked(
        pid,
        "esc",
        &crate::inject::families::family_for("claude")?,
        Some(std::time::Instant::now() + std::time::Duration::from_secs(5)),
        Some(&target),
        Some(&verify),
        &claim,
    );
    if result.as_ref().is_err_and(|e| key_definitely_unsent(e)) {
        return None;
    }
    let mut idle = 0;
    if result.is_ok() {
        for _ in 0..10 {
            std::thread::sleep(std::time::Duration::from_millis(120));
            let Some(lines) = read() else { break };
            if ScreenReadTarget::current(pid).as_ref() != Some(&target) {
                break;
            }
            if macos_claude_approval_dismissed(&lines) {
                idle += 1;
            } else {
                idle = 0;
            }
            if idle == 2 {
                break;
            }
        }
    }
    let status = if idle == 2 { "stopped" } else { "unconfirmed" };
    endpoint_audit(st, &device, &name, "claude", sid, "esc", "stop", status);
    Some(json!({"status":status}))
}
