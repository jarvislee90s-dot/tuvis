// 会话相关命令

use crate::session::SessionsResponse;
// Manager 的导入在下方 macOS cfg 块内局部引入：get_webview_window 仅 macOS
// 路径消费，顶层导入在 Linux/Windows CI 上是 unused import（-D warnings 即挂）
use tauri::Emitter;

#[tauri::command]
pub async fn get_all_sessions<R: tauri::Runtime>(app: tauri::AppHandle<R>) -> SessionsResponse {
    // P1-1：NQ 生产候选（Windows 候选运行态已建立）必须先分流到 A 专用源，绝不触发
    // 通用历史扫描（B / 其它工具正文零打开）。普通实例、Mac AX、历史 UIA 候选
    // `nq_a_session_source()` 恒 None，逐字沿用下方扫描总线路径。
    let response = match crate::remote::nq_a_session_source() {
        Some(response) => response,
        None => {
            // 读扫描总线的成功快照（常驻扫描线程见 adapter::scan_bus::start）；冷启动尚无首个
            // 成功快照时等待发布，不能把初始化中的 degraded 空结果当成真实空列表。spawn_blocking
            // 保证等待和兜底扫描（sysinfo 全进程刷新 + 各工具文件解析，dsh 冷启动数秒）不占主线程。
            // 托盘状态已迁入扫描线程
            // （常驻线程内部 update_tray），命令层只剩预设刷新这类轻量 UI 操作
            tauri::async_runtime::spawn_blocking(crate::adapter::scan_bus::current_or_scan)
                .await
                .unwrap_or_else(|e| {
                    ::log::error!("会话快照读取任务异常: {e}");
                    SessionsResponse {
                        sessions: Vec::new(),
                        total_count: 0,
                        waiting_count: 0,
                    }
                })
        }
    };
    // 托盘预设刷新对两条路径共用一次：候选分流不得跳过或重复。
    let preset_count = crate::database::list_presets().len();
    let last_count = crate::database::get_setting("last_preset_count")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(usize::MAX);
    if preset_count != last_count {
        let _ = crate::plugins::system_tray::update_tray_with_presets(&app);
        crate::database::set_setting("last_preset_count", &preset_count.to_string());
    }
    response
}

/// 读取带版本元数据的会话快照。旧 `get_all_sessions` 命令保留供旧客户端使用。
#[tauri::command]
pub async fn get_sessions_snapshot() -> Result<crate::adapter::scan_bus::SnapshotRead, String> {
    // P1-1：候选运行态先分流到 A 专用源（不读总线缓存、不进 spawn_blocking 补扫）；
    // 普通实例 / Mac AX / 历史 UIA 候选逐字沿用下方扫描总线读口。
    if let Some(source) = crate::remote::nq_a_session_source() {
        return Ok(crate::adapter::scan_bus::nq_candidate_snapshot_read(source));
    }
    tauri::async_runtime::spawn_blocking(crate::adapter::scan_bus::current_snapshot_read)
        .await
        .map_err(|e| {
            ::log::error!("版本化会话快照读取任务异常: {e}");
            e.to_string()
        })
}

/// 扫描总线状态（前端档位跟随的观测口）：mode 为 active/idle/away（serde lowercase），
/// version 为快照发布版本（单调递增，前端据此判断数据是否已刷新）。
/// F3 裁决「诊断字段即可」：`degraded` = 扫描疑似 hang（在飞超 120s，需重启恢复）；
/// `snapshotAgeMs` = 最近快照龄（毫秒；无快照为 null）——补扫超时降级时可查
#[tauri::command]
pub fn scan_bus_status() -> serde_json::Value {
    let snapshot_age_ms =
        crate::adapter::scan_bus::snapshot().map(|s| s.scanned_at.elapsed().as_millis() as u64);
    serde_json::json!({
        "mode": crate::adapter::scan_bus::mode(),
        "version": crate::adapter::scan_bus::version(),
        "degraded": crate::adapter::scan_bus::is_degraded(),
        "snapshotAgeMs": snapshot_age_ms,
        "runtime": crate::adapter::scan_bus::runtime_observability(),
    })
}

/// 前端可见性心跳（主窗可见且聚焦 / 浮窗展开）：置「有人在看」，TTL 内节奏降档到 idle。
/// **窗口级**上升沿（某窗口 false→true 或新窗口首次 true）立即请求一次 Action 补扫——
/// 窗口重新聚焦时数据立刻新鲜，不必等下一个档位周期（最坏 30s）；桌宠已展开时
/// 主窗重新聚焦同样能刷新（旧口径按总体状态判定，会被宠物浮窗吞掉）。
///
/// `window` 区分心跳来源窗口：Tauri WebView label（主窗 "main"、宠物 "pet"）。
/// 旧前端只传 `watching`（无 window）→ 归入 "global" 键，语义仍兼容。
#[tauri::command]
pub fn scan_bus_watch(window: Option<String>, watching: bool) {
    let window = normalize_watch_window(window);
    if crate::adapter::scan_bus::set_user_watching(&window, watching) {
        crate::adapter::scan_bus::request_scan(crate::adapter::scan_bus::ScanReason::Action);
    }
}

/// 心跳窗口归一：缺省（老前端 / 远端调用）记到 "global"；空白串同缺省，避免造出无名窗口
fn normalize_watch_window(window: Option<String>) -> String {
    match window.map(|s| s.trim().to_string()) {
        Some(s) if !s.is_empty() => s,
        _ => "global".to_string(),
    }
}

/// 取函数体源码（按花括号配对；签名必须唯一命中实现处）。测试专用。
#[cfg(test)]
fn function_body<'a>(src: &'a str, signature: &str) -> &'a str {
    let start = src.find(signature).expect("函数签名缺失");
    let open = src[start..].find('{').expect("函数体缺失") + start;
    let mut depth = 0usize;
    for (i, c) in src[open..].char_indices() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return &src[open..=open + i];
                }
            }
            _ => {}
        }
    }
    panic!("函数体未闭合");
}

#[cfg(test)]
mod r1_mutation_scan_tests {
    use super::{add_read_gate, apply_dismissals, function_body, DismissItem};
    use crate::adapter::scan_bus;

    fn empty_resp() -> crate::session::SessionsResponse {
        crate::session::SessionsResponse {
            sessions: Vec::new(),
            total_count: 0,
            waiting_count: 0,
        }
    }

    /// R1：单卡命令必须**非阻塞**（async + spawn_blocking），不得再同步跑
    /// scan_now_blocking（同步命令在主线程执行，扫描会冻结全部窗口 IPC）。
    #[test]
    fn single_card_commands_are_async_and_spawn_blocking() {
        let session_src = include_str!("session.rs");
        let dismiss = function_body(
            session_src,
            concat!("pub async fn dismiss_session", "_card("),
        );
        assert!(
            dismiss.contains("spawn_blocking"),
            "dismiss_session_card 必须 async + spawn_blocking，实际: {dismiss}"
        );
        assert!(
            !dismiss.contains(concat!("scan_now_", "blocking")),
            "dismiss_session_card 不得同步跑完整扫描"
        );
        assert!(
            dismiss.contains("apply_dismissals"),
            "R9：单卡 dismiss 必须复用批量 apply_dismissals（未读池权威口径一致）"
        );

        let settings_src = include_str!("settings.rs");
        let mark = function_body(settings_src, concat!("pub async fn mark_session", "_read("));
        assert!(
            mark.contains("spawn_blocking"),
            "mark_session_read 必须 async + spawn_blocking，实际: {mark}"
        );
        assert!(
            !mark.contains(concat!("scan_now_", "blocking")),
            "mark_session_read 不得同步跑完整扫描"
        );
    }

    /// R1：一键清除 N 项只允许触发 **1 次**扫描，且返回版本必须晚于变更前版本。
    #[test]
    fn batch_dismissal_scans_once_and_advances_version() {
        let _guard = scan_bus::test_guard();
        scan_bus::reset_for_test();
        crate::monitor::SESSION_DISMISALS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        let _ = scan_bus::publish_for_test(empty_resp);
        let before_version = scan_bus::version();
        let before_scans = scan_bus::scan_total();
        let items: Vec<DismissItem> = (0..10)
            .map(|i| DismissItem {
                window_identity: None,
                agent_type: "claude".to_string(),
                session_id: format!("r1-batch-{i}"),
                instance_id: None,
                status: "idle".to_string(),
            })
            .collect();
        let gate_epoch = scan_bus::scan_epoch();
        let result = apply_dismissals(items, |_, _| {});
        assert_eq!(
            scan_bus::scan_total() - before_scans,
            1,
            "批量 10 项只能触发 1 次扫描（N 张卡 ≠ N 次扫描）"
        );
        assert!(result.applied, "无在飞扫描时批量补扫必须视为已应用");
        assert_eq!(result.gate_epoch, gate_epoch);
        assert!(
            result.snapshot.epoch > result.gate_epoch,
            "已应用快照必须来自晚于请求启动的扫描"
        );
        assert!(
            result.snapshot.version > before_version,
            "返回版本 {} 必须晚于变更前 {}",
            result.snapshot.version,
            before_version
        );
        let inserted = crate::monitor::SESSION_DISMISALS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len();
        assert!(inserted >= 10, "10 项隐藏变更都应落进 dismiss 集合");
        crate::monitor::SESSION_DISMISALS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    /// 复核 R-2：变更中途启动的扫描读的是**变更前**状态，其纪元不得被门槛放行。
    /// 旧实现在命令入口（任何变更之前）捕获纪元，于是这份旧快照的 epoch 已越过
    /// 门槛 → applied=false 路径上前端会提前清 pending 并写入旧载荷（卡片复活）。
    #[test]
    fn gate_epoch_excludes_scans_started_during_mutation() {
        let _guard = scan_bus::test_guard();
        scan_bus::reset_for_test();
        let _ = scan_bus::publish_for_test(empty_resp);
        let now = chrono::Utc::now().timestamp_millis();
        crate::database::dao::unread::try_upsert(
            &crate::database::dao::unread::UnreadSessionRecord {
                dsh_instance_id: None,
                tool_id: "claude".to_string(),
                session_id: "f5-epoch-order".to_string(),
                project_name: "p".to_string(),
                title: None,
                last_message: None,
                turned_green_at_ms: now,
                expires_at_ms: now + 3_600_000,
            },
        );
        let before = scan_bus::scan_epoch();
        let mid_scan_epoch = std::sync::Arc::new(std::sync::Mutex::new(None));
        let sink = mid_scan_epoch.clone();
        let result = apply_dismissals(
            vec![DismissItem {
                window_identity: None,
                agent_type: "claude".to_string(),
                session_id: "f5-epoch-order".to_string(),
                status: "idle".to_string(),
                instance_id: None,
            }],
            move |_, _| {
                // 变更进行中另一轮扫描启动（emit_read 只在未读分支调用）：
                // 它读到的是变更前的未读池，产物不可作为「变更已反映」的凭据
                let snap = scan_bus::publish_for_test(empty_resp);
                *sink.lock().unwrap_or_else(|e| e.into_inner()) = Some(snap.epoch);
            },
        );
        let mid = mid_scan_epoch
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .expect("未读项必须走 emit_read 分支");
        assert!(
            result.gate_epoch >= mid,
            "变更中途启动的扫描（epoch {mid}）必须被门槛（{}）挡在外面：\
             它启动于写入之前，产物是旧视图，放行会让卡片复活",
            result.gate_epoch
        );
        assert!(
            result.snapshot.epoch > result.gate_epoch,
            "已应用快照必须来自门槛之后启动的扫描（{} -> {}）",
            result.gate_epoch,
            result.snapshot.epoch
        );
        assert!(
            result.snapshot.epoch > mid,
            "变更后的补扫快照 epoch（{}）必须晚于变更中途的扫描（{mid}）",
            result.snapshot.epoch
        );
        // 入口纪元只是「门槛不得早于它」的下界参照（真正的门槛在写入之后）
        assert!(
            result.gate_epoch >= before,
            "门槛不得早于命令入口纪元（{before}）"
        );
        crate::database::dao::unread::delete("claude", "f5-epoch-order", None);
    }

    /// 复核 R-2（结构锁）：`mark_session_read` 的门槛必须在**未读写入之后**现取。
    /// 命令体本身要 AppHandle + async 运行时，无法像 apply_dismissals 那样直调，
    /// 故用源码顺序锁住「先写后取」，防止后续改动把取值挪回入口第一行。
    #[test]
    fn mark_read_gate_epoch_is_taken_after_the_writes() {
        let settings_src = include_str!("settings.rs");
        let mark = function_body(settings_src, concat!("pub async fn mark_session", "_read("));
        let delete = mark
            .find("unread::delete")
            .expect("mark_session_read 必须删未读行");
        let tombstone = mark
            .find("unread::mark_read")
            .expect("mark_session_read 必须写已读墓碑");
        let gate = mark
            .find(concat!("scan_bus::", "scan_epoch()"))
            .expect("门槛纪元必须现取 scan_epoch()");
        assert!(
            delete < gate && tombstone < gate,
            "门槛纪元必须在未读池写入之后捕获（挪回入口 = 放行写入前启动的旧扫描），\
             实际函数体:\n{mark}"
        );
    }

    /// F5：直达 focus 回执必须回传写入完成后的 gate，供前端 read pending 等到后续快照。
    #[test]
    fn focus_read_gate_is_captured_after_write_and_attached_to_success() {
        let session_src = include_str!("session.rs");
        let mark_read = function_body(session_src, concat!("fn mark_read_", "on_jump("));
        let delete = mark_read
            .find("unread::delete")
            .expect("跳转成功必须删除对应未读行");
        let tombstone = mark_read
            .find("unread::mark_read")
            .expect("跳转成功必须写已读墓碑");
        let gate = mark_read
            .find(concat!("scan_bus::", "scan_epoch()"))
            .expect("跳转已读必须在写入后捕获 gate epoch");
        let action = mark_read
            .find(concat!(
                "request_scan(",
                "crate::adapter::scan_bus::ScanReason::Action"
            ))
            .expect("跳转写入后必须排 Action 扫描");
        assert!(delete < tombstone && tombstone < gate && gate < action);

        let focus = function_body(session_src, concat!("pub fn focus_", "session("));
        assert!(
            focus.contains("focus_success_payload"),
            "成功 focus 分支必须附带 readGateEpoch（旧字段保持不变）"
        );
        assert!(
            !focus.contains("mark_read_on_jump("),
            "直达写入和 gate 载荷必须统一经 focus_success_payload"
        );
    }

    #[test]
    fn focus_read_gate_is_an_additive_success_field() {
        let payload = add_read_gate(
            serde_json::json!({ "type": "focused", "via": "tty" }),
            Some(9),
        );
        assert_eq!(payload["type"], "focused");
        assert_eq!(payload["via"], "tty");
        assert_eq!(payload["readGateEpoch"].as_u64(), Some(9));

        let legacy_payload = add_read_gate(serde_json::json!({ "via": "dsh-desktop" }), None);
        assert_eq!(legacy_payload["via"], "dsh-desktop");
        assert!(legacy_payload.get("readGateEpoch").is_none());
    }
}

#[cfg(test)]
mod scan_bus_status_tests {
    use super::*;

    /// Fix 2 诊断字段回归锁：`scan_bus_status` 必须给出降级标志与快照龄——
    /// F3 裁决是「诊断字段即可」，前端/巡检据此区分「新鲜」与「补扫超时降级」。
    #[test]
    fn status_reports_degraded_flag_and_snapshot_age() {
        let _guard = crate::adapter::scan_bus::test_guard();
        crate::adapter::scan_bus::reset_for_test();
        crate::adapter::scan_bus::publish_for_test(|| SessionsResponse {
            sessions: Vec::new(),
            total_count: 0,
            waiting_count: 0,
        });
        let v = scan_bus_status();
        assert_eq!(
            v.get("degraded").and_then(|x| x.as_bool()),
            Some(false),
            "无在飞扫描时不得标记 degraded"
        );
        assert!(
            v.get("snapshotAgeMs").and_then(|x| x.as_u64()).is_some(),
            "有快照时必须给出 snapshotAgeMs"
        );
        assert_eq!(v.get("version").and_then(|x| x.as_u64()), Some(1));
        let runtime = v.get("runtime").expect("状态必须包含统一运行指标");
        assert!(runtime.get("runId").and_then(|x| x.as_str()).is_some());
        assert_eq!(
            runtime.get("processId").and_then(|x| x.as_u64()),
            Some(std::process::id() as u64)
        );
        assert!(runtime.get("target").and_then(|x| x.as_str()).is_some());
        for key in [
            "actionScans",
            "eventScans",
            "periodicScans",
            "coldStartScans",
            "lastDurationMs",
            "consecutiveFailures",
            "retryBackoffRemainingMs",
            "workerRestarts",
            "mutationWaitSamples",
        ] {
            assert_eq!(
                runtime.get(key).and_then(|x| x.as_u64()),
                Some(0),
                "runtime 字段 {key} 必须存在且初始为零"
            );
        }
        assert!(runtime
            .get("mutationWaitP95Ms")
            .is_some_and(|x| x.is_null()));
    }
}

/// 跳转成功 → 标记该会话已读（仅影响对应未读行；同工具其他未读卡保留，spec W4）。
/// 广播 session-read 后返回写后 gate 并排 Action，宠物等辅助窗口可立即同步并等待快照。
fn mark_read_on_jump(
    app: &tauri::AppHandle,
    session_id: &Option<String>,
    agent_type: &Option<String>,
    instance: Option<&str>,
) -> Option<u64> {
    if let (Some(sid), Some(agent)) = (session_id, agent_type) {
        crate::database::dao::unread::delete(&agent.to_lowercase(), sid, instance);
        // issue #35-1：已读墓碑——缓存失忆（长间隙清缓存 / 兔维斯 重启）后
        // Insert 边沿与补偿据此不再复活已读未读卡
        crate::database::dao::unread::mark_read(&agent.to_lowercase(), sid, instance);
        let _ = app.emit(
            "session-read",
            serde_json::json!({ "agentType": agent, "sessionId": sid }),
        );
        // F5：返回写入完成后的 gate epoch；前端先乐观清 unread，再等 epoch 更大的快照。
        let gate_epoch = crate::adapter::scan_bus::scan_epoch();
        // Action 不吃事件合并节流；即使已有扫描在飞，也要把写后重算排在其后。
        crate::adapter::scan_bus::request_scan(crate::adapter::scan_bus::ScanReason::Action);
        Some(gate_epoch)
    } else {
        None
    }
}

/// 给成功 focus 的既有回执附加可选 gate；旧字段由调用方 payload 原样保留。
fn add_read_gate(mut payload: serde_json::Value, gate_epoch: Option<u64>) -> serde_json::Value {
    if let Some(gate_epoch) = gate_epoch {
        payload["readGateEpoch"] = serde_json::json!(gate_epoch);
    }
    payload
}

fn focus_success_payload(
    app: &tauri::AppHandle,
    session_id: &Option<String>,
    agent_type: &Option<String>,
    instance: Option<&str>,
    payload: serde_json::Value,
) -> serde_json::Value {
    add_read_gate(
        payload,
        mark_read_on_jump(app, session_id, agent_type, instance),
    )
}

// 参数即 Tauri IPC 契约（前端 invoke 逐名传参），不宜打包为结构体
#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub fn focus_session(
    app: tauri::AppHandle,
    pid: u32,
    session_id: Option<String>,
    agent_type: Option<String>,
    project_name: Option<String>,
    last_message: Option<String>,
    title: Option<String>,
    form: Option<String>,
    unread: Option<bool>,
    // H07 最终批 I5：DSH 卡按实例限定已读（None = 非 DSH / 旧客户端）
    instance_id: Option<String>,
) -> Result<serde_json::Value, String> {
    // dsh（H1）：桌面端宿主在场 → 聚焦桌面 APP 窗口；不在场才回落 web 宿主路径。
    // 插入点在平台 cfg 分派之前（跨平台前置）；macOS web 回落路径与 Windows
    // 无桌面宿主时的行为（现有：无 dsh 跳转 → 维持原样）均不变
    if agent_type.as_deref() == Some("dsh") {
        let system = sysinfo::System::new_all();
        if let Some(pid) = crate::monitor::dsh::find_dsh_desktop_host_pid(&system) {
            #[cfg(windows)]
            {
                match crate::window::win32::focus_window_for_pid(pid) {
                    Ok(()) => {
                        return Ok(focus_success_payload(
                            &app,
                            &session_id,
                            &agent_type,
                            instance_id.as_deref(),
                            serde_json::json!({ "via": "dsh-desktop" }),
                        ));
                    }
                    Err(e) => {
                        return Err(format!(
                            "SESSION_FOCUS_FAIL: 无法聚焦 DeepSeek Harness 窗口：{e}"
                        ))
                    }
                }
            }
            #[cfg(target_os = "macos")]
            {
                if let Some(p) = system.process(sysinfo::Pid::from_u32(pid)) {
                    if let Some(exe) = p.exe().and_then(|e| e.to_str()) {
                        if let Some(bundle) =
                            crate::window::app_activation::app_bundle_from_exe(exe)
                        {
                            if crate::window::app_activation::activate_app_bundle(&bundle).is_ok() {
                                return Ok(focus_success_payload(
                                    &app,
                                    &session_id,
                                    &agent_type,
                                    instance_id.as_deref(),
                                    serde_json::json!({ "via": "dsh-desktop" }),
                                ));
                            }
                        }
                    }
                }
                // macOS 激活失败 → 落入下方 web 路径（不 return）
            }
            #[cfg(not(any(windows, target_os = "macos")))]
            {
                let _ = pid; // Linux 不支持聚焦（window/mod 既有口径）
            }
        }
    }
    #[cfg(windows)]
    {
        // mut：P2-1 验证轮询/兜底前会在原地刷新进程表（快照不再是一次性照片）
        let mut system = sysinfo::System::new_all();
        // unread 参数（未读标记）在 Windows 深度链接路径暂不消费（已读回标统一在
        // 跳转成功分支执行）；保留签名以与前端 JumpTarget.unread 对齐
        let _ = unread;
        // P1-1（Windows）：App 形态且带 sessionId 且工具为 workbuddy/codex 时，
        // 深度链接为第一顺位（session 级直达）：handler 校验通过 → 派发 → 前台验证成功
        // → 标已读返回；任一步失败无缝落回现有 resolve_and_focus → reactivate_tool_app 链路。
        // codex 由 handler 校验天然门控（无 handler 机器自动跳过，实测语义见 P1-2）。
        // zcode 不在此列（2026-09-09 实机验收后移出）：zcode://workspace/open 每次
        // 无条件弹信任确认、落点为新会话 composer（非定位已有会话）、每次拉起一个
        // 转发进程——跳转改为下方 resolve_and_focus 的 pid 单窗口路径直接聚焦唯一
        // 窗口（ZCode 单窗口多标签，卡片携带宿主 pid，窗口零歧义），失败由
        // reactivate_tool_app 兜底（zcode 已在其谓词与认领关键字内）
        if form.as_deref() == Some("app") {
            if let (Some(sid), Some(agent)) = (session_id.as_deref(), agent_type.as_deref()) {
                if matches!(agent, "workbuddy" | "codex")
                    && crate::window::deep_link::scheme_handler_exists(agent)
                {
                    let url = crate::window::deep_link::session_url(agent, sid);
                    if let Some(url) = url {
                        if crate::window::deep_link::open_url(&url).is_ok() {
                            if crate::window::win32::verify_foreground_tool(
                                &mut system,
                                agent,
                                2_000,
                                250,
                            ) {
                                return Ok(focus_success_payload(
                                    &app,
                                    &session_id,
                                    &agent_type,
                                    instance_id.as_deref(),
                                    serde_json::json!({
                                        "type": "focused",
                                        "via": "deep-link"
                                    }),
                                ));
                            }
                            // P2-1（B 兜底保险，issue #34）：派发已发生但前台验证未确认
                            // ——宿主可能恰在验证窗口后被冷启动。落保底链路前重刷快照，
                            // 使 running_projects / resolve_and_focus / reactivate_
                            // tool_app 能认出派发期间新出现的宿主进程；everything 全量
                            // 刷新，下游消费的 cwd/exe 均取最新
                            system.refresh_processes_specifics(
                                sysinfo::ProcessesToUpdate::All,
                                true,
                                sysinfo::ProcessRefreshKind::everything(),
                            );
                        }
                    }
                }
            }
        }
        // marker 与按需注入 helper 贴的标题标记一致：TUVIS:<session_id 剥连字符后
        // 前 12 位>。口径单一出处 = window::disambig::marker_from_session_id（#57
        // 漂移封口：本处（匹配侧）与 tuvis-marker helper（注入侧）走同一函数，
        // 两端各有字面向量测试；12 位理由与剥连字符的口径见该函数文档）
        let marker = session_id
            .as_deref()
            .map(crate::window::disambig::marker_from_session_id);
        // 面板反推：当前所有运行会话的 (工具id, 项目名)，用于排除其他工具的终端窗口
        // （codex 终端标题=项目名，无 "codex" 关键词可静态认领）。进程扫描即可，无文件解析开销
        let running_projects = running_projects_from_processes(&system);
        // 配对不确定门（issue #48）：同工具同项目 ≥2 个进程在跑时，卡片 pid 与会话的
        // 启发式配对（kimi=wire mtime 最新 / opencode=time_updated DESC）可能互换——
        // 跳转禁用一切演绎锁定（单窗口即锁/幸存者推理），只认正向证据，否则交选择器。
        // 项目名比对忽略大小写（Windows 路径不区分大小写），与 running_projects 的
        // cwd file_name 同源
        let require_evidence = {
            let agent = agent_type.as_deref().unwrap_or_default().to_lowercase();
            match project_name.as_deref().map(str::to_lowercase) {
                Some(p) if !p.is_empty() => {
                    running_projects
                        .iter()
                        .filter(|(a, pr)| a.to_lowercase() == agent && pr.to_lowercase() == p)
                        .count()
                        >= 2
                }
                _ => false,
            }
        };
        // 按需注入（spec 2026-09-12 §3.2）：claude/codex CLI 会话在判定链前贴
        // marker，① 层即可精确命中。**配对不确定时必须一并禁用**（第四轮 3c 实证）：
        // 注入目标取自卡片 pid，pid 本身可能配对交叉 → marker 贴到兄弟会话的终端，
        // ① 层随之高置信锁错窗（marker 命中构成自证循环，不是正向证据）。禁用后
        // 该场景回落双命中仲裁/选择器，"锁对或选择器、绝不锁错"契约恢复。
        // helper 缺失/失败/超时仍然全部静默回落
        if on_demand_injection_allowed(agent_type.as_deref(), form.as_deref(), require_evidence) {
            if let Some(sid) = session_id.as_deref() {
                if let Some(m) = marker.as_deref() {
                    crate::window::win32::inject_marker_on_demand(sid, pid, m);
                }
            }
        }
        let hints = crate::window::win32::JumpHints {
            session_marker: marker.as_deref(),
            agent_keyword: agent_type.as_deref(),
            project_name: project_name.as_deref(),
            last_message: last_message.as_deref(),
            title: title.as_deref(),
            require_positive_evidence: require_evidence,
        };
        match crate::window::win32::resolve_and_focus(&system, pid, &hints, &running_projects) {
            Ok(crate::window::win32::FocusOutcome::Focused) => {
                // 聚焦成功清痕（round-5）：剥掉本次注入的 marker，标题回到干净态
                //（下次跳转重新注入，按需注入本就是一次性模式）。清除范围与注入的
                // 工具/形态门一致；Ambiguous 选择器分支不清——marker 还在候选标题上，
                // 供用户辨认，关选择器后自然过期/下次注入时被剥
                if on_demand_marker_applies(agent_type.as_deref(), form.as_deref()) {
                    crate::window::win32::clear_marker_after_focus(pid);
                }
                Ok(focus_success_payload(
                    &app,
                    &session_id,
                    &agent_type,
                    instance_id.as_deref(),
                    serde_json::json!({ "type": "focused" }),
                ))
            }
            Ok(crate::window::win32::FocusOutcome::Ambiguous(windows)) => {
                Ok(serde_json::json!({ "type": "ambiguous", "windows": windows }))
            }
            Err(e) => {
                // pid 失效兜底（W2）：pid 已死时按工具激活宿主 APP 窗口
                let pid_dead = system.process(sysinfo::Pid::from_u32(pid)).is_none();
                if pid_dead
                    && crate::window::win32::reactivate_tool_app(&system, agent_type.as_deref())
                        .is_ok()
                {
                    Ok(focus_success_payload(
                        &app,
                        &session_id,
                        &agent_type,
                        instance_id.as_deref(),
                        serde_json::json!({ "type": "focused" }),
                    ))
                } else {
                    Err(e)
                }
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (project_name, last_message, title, form, unread);
        // dsh（M1）：宿主是终端启动的 node 进程，通常持有 TTY——若 TTY 链路
        // 先行会聚焦终端并误标已读，dsh 路由永远不可达（review Important）。
        // 故 dsh 精确匹配必须在 TTY 链路之前短路；也不走 APP 激活链路——
        // 聚焦/打开 dsh web 标签页（无 per-session URL，设计 P4 定案）；失败给出提示
        #[cfg(target_os = "macos")]
        if agent_type.as_deref() == Some("dsh") {
            // get_webview_window 的 Manager trait 导入收在 cfg 块内（见文件头注释）
            use tauri::Manager;
            match crate::window::dsh_tab::focus_dsh_tab() {
                Ok(mut out) => {
                    // 跳转成功即隐藏看板（用户 2026-09-14 验收裁决）：dsh 落点是
                    // 浏览器标签，看板窗口留在原地遮挡视线；收进托盘（点托盘可
                    // 再唤出），与「关窗即隐藏」的托盘应用形态一致
                    if let Some(w) = app.get_webview_window("main") {
                        let _ = w.hide();
                    }
                    out["via"] = serde_json::Value::String("dsh".into());
                    return Ok(focus_success_payload(
                        &app,
                        &session_id,
                        &agent_type,
                        instance_id.as_deref(),
                        out,
                    ));
                }
                Err(e) => {
                    return Err(format!(
                        "SESSION_DSH_FOCUS_FAIL: 无法聚焦 dsh 页面：{e}（请手动打开 dsh web）"
                    ))
                }
            }
        }
        // CLI 形态：TTY 链路（tmux/iTerm2/Terminal.app）
        if crate::window::focus_terminal_for_pid(pid).is_ok() {
            return Ok(focus_success_payload(
                &app,
                &session_id,
                &agent_type,
                instance_id.as_deref(),
                serde_json::json!({ "type": "focused", "via": "tty" }),
            ));
        }
        // APP 形态 / pid 失效兜底：深度链接 → bundle 激活 → 按工具枚举（W2）。
        // via=app-fallback：CLI 会话 TTY 聚焦失败走到这里的 UX 提示依据（review M3）
        #[cfg(target_os = "macos")]
        if let Some(mut out) =
            crate::window::activate_agent_app(pid, agent_type.as_deref(), session_id.as_deref())
        {
            // P1-2（review）：macOS 深链无前台验证，路由成败不可证 → 不标已读
            //（宁可让用户再点一次/X 关闭，不可误删未读卡）；bundle/枚举兜底激活
            // 仍按 spec §5「兜底激活同样算跳转成功」回标已读
            let via = out.get("via").and_then(|v| v.as_str());
            if macos_deep_link_marks_read(via) {
                out["via"] = serde_json::Value::String("app-fallback".into());
                out = focus_success_payload(
                    &app,
                    &session_id,
                    &agent_type,
                    instance_id.as_deref(),
                    out,
                );
            }
            return Ok(out);
        }
        // 非 macOS 桌面平台无 APP 激活链路，防未使用告警
        #[cfg(not(target_os = "macos"))]
        let _ = (agent_type, session_id);
        // 措辞兼容两种场景：pid 存活的 CLI 会话（有 TTY 但聚焦失败，P2-2 后不再做
        // APP 兜底）与 pid=0/已死（TTY 无从聚焦 + 宿主 APP 枚举未命中）
        Err(format!(
            "无法聚焦目标（pid={}）：终端与宿主 APP 均未能聚焦",
            pid
        ))
    }
}

/// 按需注入工具/形态门（spec §3.2）：仅无可靠静态标题键的 claude/codex 且 CLI
/// 形态。kimi/opencode 标题键已实测够用，注入只会污染其标题
#[cfg(any(windows, test))]
fn on_demand_marker_applies(agent: Option<&str>, form: Option<&str>) -> bool {
    matches!(agent, Some("claude" | "codex")) && form != Some("app")
}

/// 按需注入总门 = 工具/形态门 ∧ ¬配对不确定。配对不确定（同工具同项目 ≥2 进程）
/// 时卡片 pid 可能与会话交叉，注入目标随之错配，marker 命中构成自证循环——
/// 第四轮 3c 实证 codex 同项目双开两次静默锁错，故此场景禁注入、回落既有层
#[cfg(any(windows, test))]
fn on_demand_injection_allowed(
    agent: Option<&str>,
    form: Option<&str>,
    pairing_ambiguous: bool,
) -> bool {
    on_demand_marker_applies(agent, form) && !pairing_ambiguous
}

/// macOS 深链成功是否回标已读（P1-2 判定核心，cfg(test) 使其 Windows 侧可测）：
/// via=deep-link → 不标（无前台验证，路由成败不可证）；其余（bundle/枚举兜底）→ 标
#[cfg(any(target_os = "macos", test))]
fn macos_deep_link_marks_read(via: Option<&str>) -> bool {
    via != Some("deep-link")
}

/// 窗口选择器点选后按句柄聚焦
#[tauri::command]
pub fn focus_hwnd(hwnd: isize) -> Result<(), String> {
    #[cfg(windows)]
    {
        crate::window::win32::focus_hwnd(hwnd)
    }
    #[cfg(not(windows))]
    {
        let _ = hwnd;
        Err("SESSION_PLATFORM_UNSUPPORTED: 当前平台不支持".to_string())
    }
}

/// 变更类命令的统一回执（R1）：`applied=false` = 变更后补扫等待超时（degraded），
/// 前端不得按成功展示。`version` = 返回快照的发布版本。
///
/// F5（2026-10-31 定案，复核 R-2 修正）：`epoch` = 「变更已反映」的**门槛纪元**，
/// 在**全部变更写入完成之后**捕获。`applied=false` 时前端保留 pending，以
/// `epoch > 门槛` 的 `scan-bus-snapshot` 事件作为「变更已反映到权威快照」的凭据
/// （有界 10s 超时收口）。门槛取晚不取早：入口（变更前）捕获的那次读数会放行
/// 「写入之前启动、之后发布」的旧快照，前端据它清 pending 就让卡片复活。
#[derive(Debug, Clone, Copy, serde::Serialize)]
pub struct MutationOutcome {
    pub applied: bool,
    pub version: u64,
    pub epoch: u64,
}

/// 批量隐藏项（R1 一键清除）：字段 camelCase 对齐前端 invoke 载荷
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DismissItem {
    pub agent_type: String,
    pub session_id: String,
    pub status: String,
    /// H07 最终批 I5：DSH 卡的已读按实例限定（None = 非 DSH / 旧客户端）
    #[serde(default)]
    pub instance_id: Option<String>,
    #[serde(default)]
    pub window_identity: Option<String>,
}

/// 批量变更内核（R1，测试可直调）：逐项按**未读池权威**分流——
/// 未读卡走已读语义（与单卡 mark_session_read 同口径），其余写进程内 dismiss 集合；
/// 全部变更完成后**只补扫一次**（N 张卡 ≠ N 次扫描）。
///
/// F5（复核 R-2 修正）：`gate_epoch` 必须在**全部变更写入完成之后**捕获。
/// `scan_epoch` 于扫描启动时递增且先于任何读取，故「快照 epoch > 门槛」等价于
/// 「该扫描启动于写入完成之后」，其产物必然含本次变更；入口捕获会放行
/// 「写入之前启动、之后才发布」的旧快照，applied=false 时前端据此提前收口 → 卡片复活。
fn apply_dismissals(
    items: Vec<DismissItem>,
    emit_read: impl Fn(&str, &str),
) -> crate::adapter::scan_bus::MutationScan {
    let now = chrono::Utc::now().timestamp_millis();
    let unread: std::collections::HashSet<(String, String, String)> =
        crate::database::dao::unread::list(now)
            .into_iter()
            .map(|r| {
                (
                    r.tool_id,
                    r.session_id,
                    r.dsh_instance_id.unwrap_or_default(),
                )
            })
            .collect();
    let mut to_dismiss = Vec::new();
    let snapshot = crate::adapter::scan_bus::snapshot();
    let empty = Default::default();
    let windows = snapshot
        .as_ref()
        .map(|s| &s.opencode_windows)
        .unwrap_or(&empty);
    for it in items {
        let tool = it.agent_type.to_lowercase();
        if tool == "opencode"
            && (it.window_identity.is_some()
                || windows.active.iter().any(|w| w.session_id == it.session_id))
        {
            if let Some(scope) = crate::adapter::opencode::dismissal_scope(
                &it.session_id,
                it.window_identity.as_deref(),
                &it.status,
                windows,
                snapshot
                    .as_ref()
                    .map_or(&[], |s| s.data.sessions.as_slice()),
            ) {
                to_dismiss.push((tool, scope, it.status.to_lowercase()));
            }
            continue;
        }
        let key = (
            tool.clone(),
            it.session_id.clone(),
            it.instance_id.clone().unwrap_or_default(),
        );
        if unread.contains(&key) {
            crate::database::dao::unread::delete(&tool, &it.session_id, it.instance_id.as_deref());
            // issue #35-1：已读墓碑，防止缓存失忆后未读卡复活
            crate::database::dao::unread::mark_read(
                &tool,
                &it.session_id,
                it.instance_id.as_deref(),
            );
            emit_read(&it.agent_type, &it.session_id);
        } else {
            to_dismiss.push((tool, it.session_id, it.status.to_lowercase()));
        }
    }
    if !to_dismiss.is_empty() {
        let mut set = crate::monitor::SESSION_DISMISALS
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for item in to_dismiss {
            set.insert(item);
        }
    }
    // 门槛 = 变更全部落地之后的纪元（隐藏集合已在锁内释放，未读写已提交）
    let gate_epoch = crate::adapter::scan_bus::scan_epoch();
    crate::adapter::scan_bus::scan_after_mutation(std::time::Duration::from_secs(2), gate_epoch)
}

/// 手动关闭活跃 App 卡（T2 X 按钮，「暂离不提示」）：写入进程内 dismiss 集合，
/// 从看板与宠物隐藏；同一会话状态变化后 key 不匹配自然重现。
/// 不碰 unread_sessions 表（未读卡的 X 走 mark_session_read 已读语义）。
/// status 用前端 SessionStatus 字符串（serde lowercase，如 "waiting"），
/// 与 filter_dismissed_cards 的归一化（Debug 形态转小写）一致。
///
/// R1：命令改为 async——变更本身是轻量内存写，**补扫**（可能等在飞 2s + 完整扫描）
/// 放进阻塞线程池；同步命令在主线程跑扫描会冻结全部窗口 IPC。
#[tauri::command]
pub async fn dismiss_session_card(
    app: tauri::AppHandle,
    agent_type: String,
    session_id: String,
    status: String,
    window_identity: Option<String>,
    // H07 最终批 I5：DSH 卡按实例限定已读
    instance_id: Option<String>,
) -> MutationOutcome {
    // R9：单卡与批量共用 apply_dismissals（未读池权威分流 + 一次补扫），
    // 避免两条路径对「未读卡 X = 已读」的判定漂移
    let item = DismissItem {
        window_identity,
        agent_type,
        session_id,
        status,
        instance_id,
    };
    // F5：门槛纪元由 apply_dismissals 在变更落地后捕获；命令入口不取（复核 R-2：
    // 入口值偏小，会放行写入之前启动的扫描）
    // R1：完整扫描（可能等在飞 2s）放进阻塞线程池，命令本身不跑扫描
    let result = tauri::async_runtime::spawn_blocking(move || {
        apply_dismissals(vec![item], |agent_type, session_id| {
            let _ = app.emit(
                "session-read",
                serde_json::json!({ "agentType": agent_type, "sessionId": session_id }),
            );
        })
    })
    .await;
    match result {
        Ok(result) => MutationOutcome {
            applied: result.applied,
            version: result.snapshot.version,
            epoch: result.gate_epoch,
        },
        Err(e) => {
            ::log::error!("dismiss 变更后补扫任务异常: {e}");
            MutationOutcome {
                applied: false,
                version: crate::adapter::scan_bus::version(),
                // 阻塞任务异常（变更可能只做了一半）：以「此刻之后启动的扫描」为门槛，
                // 取晚不取早——宁可等 10s 有界收口，不在旧快照上提前清 pending
                epoch: crate::adapter::scan_bus::scan_epoch(),
            }
        }
    }
}

/// 一键清除（R1）：批量隐藏/标已读，全部变更完成后只补扫一次。
/// 未读卡的「X」是已读语义（spec W4）——按未读池权威判定，与单卡命令同口径。
#[tauri::command]
pub async fn dismiss_session_cards(
    app: tauri::AppHandle,
    items: Vec<DismissItem>,
) -> MutationOutcome {
    // F5：门槛纪元在 apply_dismissals 内、变更落地之后捕获（与单卡同口径）
    let result = tauri::async_runtime::spawn_blocking(move || {
        apply_dismissals(items, |agent_type, session_id| {
            let _ = app.emit(
                "session-read",
                serde_json::json!({ "agentType": agent_type, "sessionId": session_id }),
            );
        })
    })
    .await;
    match result {
        Ok(r) => MutationOutcome {
            applied: r.applied,
            version: r.snapshot.version,
            epoch: r.gate_epoch,
        },
        Err(e) => {
            ::log::error!("一键清除补扫任务异常: {e}");
            MutationOutcome {
                applied: false,
                version: crate::adapter::scan_bus::version(),
                // 同单卡异常分支：取「此刻之后」的纪元，偏保守不放行旧快照
                epoch: crate::adapter::scan_bus::scan_epoch(),
            }
        }
    }
}

/// R5 一键 resume（桌面卡「在电脑上打开」）：按 session_id 在当前快照里找会话，
/// 交 inject::resume 核心开终端恢复（Windows wt/conhost、macOS iTerm2/Terminal）。
/// 数据同源：动作路径经扫描总线的 ensure_fresh 取新鲜快照（龄超 2s 则补扫并等待，
/// 上限 3s；超时按现有快照降级继续），与看板同一份数据。命令表未收录的
/// 工具 / 无 cwd 由核心返回哨兵串，转译为前端可展示的中文文案；本机路径不写审计
/// （audit_write 需设备身份，审计口径 = 远端设备动作留痕，见 inject::resume 模块注释）。
/// 评审 M3：快照读取 + 核心并进同一 spawn_blocking——核心内 `where wt` 首调探测是
/// 同步进程等待，留在闭包里不占 tokio worker（冷启动兜底扫描同样不进主线程）。
/// F4 项 4A：恢复流转 → 桌面命令结果映射（纯函数可测）。桌面命令无 pending
/// 状态面板：待确认/被拒都以可读 Err 承载（前端 toast 直展），语义与移动端
/// pending 回执同源（同一状态机，不同 surface）。
fn map_restore_flow_to_result(
    flow: Result<crate::inject::restore_pending::RestoreFlow, String>,
) -> Result<(), String> {
    match flow {
        Ok(crate::inject::restore_pending::RestoreFlow::Dispatched { confirmed: true })
        | Ok(crate::inject::restore_pending::RestoreFlow::PendingConfirmed) => Ok(()),
        Ok(crate::inject::restore_pending::RestoreFlow::Dispatched { confirmed: false }) => Err(
            "RESTORE_PENDING: 恢复已出手但窗口观察未核实（待确认态）——请人工核对主机终端；确认前不会重复开窗"
                .to_string(),
        ),
        Ok(crate::inject::restore_pending::RestoreFlow::PendingRefused) => Err(
            "RESTORE_PENDING: 恢复待确认中（上次请求未核实）——请人工核对主机终端；确认前不会重复开窗"
                .to_string(),
        ),
        Ok(crate::inject::restore_pending::RestoreFlow::Abandoned) => Ok(()),
        // IC fix round 1（P1-B）：起窗权在途（准备/交付仍在执行）——放弃暂缓，
        // 占位保持（诚实回执：交付进行中无法放弃，请等待核对；执行收口后放弃
        // 走 Abandoned 既有语义）
        Ok(crate::inject::restore_pending::RestoreFlow::AbandonDeferred) => Err(
            "RESTORE_DELIVERY_IN_FLIGHT: 恢复交付进行中，暂无法放弃（起窗权在途，占位保持）\
             ——请等待窗口核对完成后再试"
                .to_string(),
        ),
        Err(e) => Err(e),
    }
}

/// R5 一键 resume（桌面卡「在电脑上打开」）：按 session_id 在当前快照里找会话，
/// 交 inject::restore_pending 状态机开终端恢复（Windows wt/conhost、macOS
/// iTerm2/Terminal；F4 项 4A 起 opencode 回执=真实窗口观察——pending 待确认态，
/// 未核实不冒充成功）。数据同源：动作路径经扫描总线的 ensure_fresh 取新鲜快照
/// （龄超 2s 则补扫并等待，上限 3s；超时按现有快照降级继续），与看板同一份数据；
/// 按工具和 id 消歧，并核对归档；旧调用未指定工具时仅接受唯一目标。命令表未收录的
/// 工具 / 无 cwd 由核心返回哨兵串，转译为前端可展示的中文文案；本机路径不写审计
/// （audit_write 需设备身份，审计口径 = 远端设备动作留痕，见 inject::resume 模块注释）。
/// 评审 M3：快照读取 + 核心并进同一 spawn_blocking——核心内 `where wt` 首调探测是
/// 同步进程等待，留在闭包里不占 tokio worker（冷启动兜底扫描同样不进主线程）。
#[tauri::command]
pub async fn session_open(
    app: tauri::AppHandle,
    session_id: String,
    agent_type: Option<String>,
) -> Result<(), String> {
    let sid = session_id.trim().to_string();
    if sid.is_empty() {
        return Err("SESSION_ID_MISSING: 缺少 session_id".to_string());
    }
    if agent_type
        .as_deref()
        .is_some_and(|tool| crate::database::agent_type_from_tool_id(tool).is_none())
    {
        return Err("INVALID_AGENT_TYPE: 不支持的工具类型".to_string());
    }
    tauri::async_runtime::spawn_blocking(move || {
        let matches_tool = |tool: &str| agent_type.as_deref().is_none_or(|t| t == tool);
        let mut live: Vec<_> = crate::adapter::scan_bus::ensure_fresh(
            std::time::Duration::from_secs(2),
            std::time::Duration::from_secs(3),
        )
        .data
        .sessions
        .iter()
        .filter(|s| s.id == sid && matches_tool(s.agent_type.tool_id()))
        .cloned()
        .collect();
        let archived: Vec<_> = crate::database::query_archive_all()
            .into_iter()
            .filter(|row| row.session_id == sid && matches_tool(&row.agent_type))
            .collect();
        if live.len() > 1 || archived.len() > 1 {
            return Err("AMBIGUOUS_SESSION: 会话目标不唯一，已拒绝打开".to_string());
        }
        if let (Some(active), Some(row)) = (live.first(), archived.first()) {
            if active.agent_type.tool_id() != row.agent_type
                || active.project_path != row.project_path
                || active.dsh_instance_id != row.dsh_instance_id
            {
                return Err("AMBIGUOUS_SESSION: 会话目标不一致，已拒绝打开".to_string());
            }
        }
        let mut session = live
            .pop()
            .ok_or_else(|| "会话不在当前列表（可能已退出）".to_string())?;
        let is_opencode = session.agent_type == crate::session::AgentType::OpenCode;
        let guarded_sid = session.id.clone();
        let check_creation = |sid: &str| {
            let conn = crate::database::connection::DB
                .lock()
                .map_err(|_| "OC_STORE_FAILED: 无法检查创建记录".to_string())?;
            crate::database::dao::opencode_creates::contains_session(&conn, sid)
                .map_err(|_| "OC_STORE_FAILED: 无法检查创建记录".to_string())
        };
        if is_opencode && check_creation(&guarded_sid)? {
            return Err("OC_RESTORE_PENDING: 请先检查原创建记录".to_string());
        }
        let guard_delivery = move |spec: &crate::inject::resume::SpawnSpec| {
            if !is_opencode {
                return crate::inject::resume::spawn_terminal(spec);
            }
            let _delivery = crate::database::dao::opencode_creates::WINDOW_DELIVERY
                .lock()
                .unwrap_or_else(|err| err.into_inner());
            if check_creation(&guarded_sid)? {
                return Err("OC_RESTORE_PENDING: 请先检查原创建记录".to_string());
            }
            crate::inject::resume::spawn_terminal(spec)
        };
        // T3 信任归一：命中已信任条款复用其精确 casing（防 claude 信任弹窗挂起）。
        // 桌面发起 → 桌面 surface：不冒用会话状态卡浮窗（NotificationPayload 形态
        // 是会话卡，信任提醒非会话卡）——走系统通知 toast（consume_codex_trust_notice
        // 同款 builder 直发通道，评审修复：预检提醒桌面侧用户可见承载）
        let home = dirs::home_dir();
        let trust_prompt =
            crate::inject::resume::normalize_cwd_for_trust(&mut session, home.as_deref());
        #[cfg(windows)]
        let flow = if is_opencode
            && crate::services::opencode_native::history_restore_windows::current_service()
                .is_ok_and(|service| service.version == "2.4.3")
        {
            let tracked = |spawn: &mut dyn FnMut() -> Result<
                crate::window::launch_track::LaunchAnchor,
                String,
            >| {
                let _delivery = crate::database::dao::opencode_creates::WINDOW_DELIVERY
                    .lock()
                    .unwrap_or_else(|err| err.into_inner());
                if check_creation(&sid)? {
                    return Err("OC_RESTORE_PENDING: 请先检查原创建记录".to_string());
                }
                spawn()
            };
            crate::inject::restore_pending::open_windows_history(&session, &tracked, false)
        } else {
            crate::inject::restore_pending::open_restore_with_pending(
                &session,
                &guard_delivery,
                false,
            )
        };
        #[cfg(not(windows))]
        let flow = crate::inject::restore_pending::open_restore_with_pending(
            &session,
            &guard_delivery,
            false,
        );
        let r = map_restore_flow_to_result(flow);
        if trust_prompt && r.is_ok() {
            log::warn!(
                "一键打开未信任预检（session={}）：{}",
                session.id,
                crate::inject::resume::TRUST_PROMPT_REMINDER
            );
            // 通知发送失败降级 log（文案已在 log 存证，重开会话卡状态不丢失）
            use tauri_plugin_notification::NotificationExt;
            if let Err(e) = app
                .notification()
                .builder()
                .title("Tuvis")
                .body(crate::inject::resume::TRUST_PROMPT_REMINDER)
                .show()
            {
                log::warn!("未信任预检系统通知发送失败: {e}");
            }
        }
        r
    })
    .await
    .map_err(|e| format!("SESSION_SCAN_FAIL: 会话扫描任务异常: {e}"))?
    .map_err(|e| translate_restore_error(&e))
}

/// 一键恢复错误 → 桌面 toast 文案转译（session_open 专用；GB fix round 1 从命令
/// 内联 match fn 化可测——GR1 GB-1：G2 三核对哨兵以**带前缀形态**
/// `"哨兵: 中文…"` 产出，旧裸哨兵 `==` 转译臂恒 miss = 死码，toast 直展带前缀
/// 原文）。哨兵（裸码或带前缀）→ 可读中文；其余原文透传。
pub(crate) fn translate_restore_error(e: &str) -> String {
    // 旧裸哨兵（既有契约面，精确等值保持）
    match e {
        "no_resume_command" => return "该工具 resume 命令待查证，暂不支持一键打开".to_string(),
        "no_cwd" => return "该会话没有项目目录信息，无法在电脑上打开".to_string(),
        _ => {}
    }
    // G2 起窗前三核对哨兵（前缀形态识别，零起窗零 pending，toast 直展中文文案）
    match crate::inject::resume::resume_validation_error_code(e) {
        Some(code) if code == crate::inject::resume::OC_RESUME_ENDPOINT_NOT_LOOPBACK => {
            "恢复登记端点非回环（只允许连接本机 serve），已拒绝打开".to_string()
        }
        Some(code) if code == crate::inject::resume::OC_RESUME_REGISTRATION_UNVERIFIED => {
            "恢复登记进程已不在运行（旧代际登记残迹），已拒绝打开；请重启 opencode 服务后重试"
                .to_string()
        }
        Some(code) if code == crate::inject::resume::OC_RESUME_DIRECTORY_UNRESOLVED => {
            "目标会话目录不存在或不可解析，已拒绝打开".to_string()
        }
        _ => e.to_string(),
    }
}

/// 从进程快照收集运行会话的 (工具id, 项目目录名)——仅进程扫描，无文件解析开销
#[cfg(windows)]
pub(crate) fn running_projects_from_processes(system: &sysinfo::System) -> Vec<(String, String)> {
    use crate::monitor::process as monitor_process;
    let mut v = Vec::new();
    for (agent, procs) in [
        ("claude", monitor_process::find_claude_processes(system)),
        ("codex", monitor_process::find_codex_processes(system)),
        ("opencode", monitor_process::find_opencode_processes(system)),
        ("openclaw", monitor_process::find_openclaw_processes(system)),
        ("kimi", monitor_process::find_kimi_processes(system)),
    ] {
        for p in procs {
            if let Some(name) = p
                .cwd
                .as_ref()
                .and_then(|c| c.file_name())
                .map(|n| n.to_string_lossy().to_string())
            {
                if !name.is_empty() {
                    v.push((agent.to_string(), name));
                }
            }
        }
    }
    v
}

/// 杀进程内核（CLI 会话硬杀）：桌面 kill_session 与远程 /session-close 共用。
/// sysinfo kill_with(Signal::Term)：macOS/Linux=SIGTERM；Windows 不支持 Term 信号
/// （kill_with 返回 None）→ 回落 process.kill()（TerminateProcess），两平台都保证结束。
pub fn kill_pid(pid: u32) -> Result<(), String> {
    use sysinfo::{Pid, Signal};
    if let Some(process) = sysinfo::System::new_all().process(Pid::from_u32(pid)) {
        if process
            .kill_with(Signal::Term)
            .unwrap_or_else(|| process.kill())
        {
            Ok(())
        } else {
            Err(format!(
                "SESSION_TERMINATION_FAILED:{pid}: 无法终止进程 {pid}"
            ))
        }
    } else {
        Err(format!("SESSION_PID_GONE:{pid}: 进程 {} 不存在", pid))
    }
}

#[tauri::command]
pub fn kill_session(pid: u32) -> Result<(), String> {
    let r = kill_pid(pid);
    if r.is_ok() {
        // F5 即时重算：进程已杀 → 动作补扫让该会话卡随新快照立即消失；
        // 失败（进程已不在）不改动数据，无需补扫
        crate::adapter::scan_bus::request_scan(crate::adapter::scan_bus::ScanReason::Action);
    }
    r
}

#[cfg(test)]
mod macos_deep_link_read_tests {
    use super::macos_deep_link_marks_read;

    /// P1-2 回归锁：macOS 深链（无前台验证，路由成败不可证）成功也不得回标已读；
    /// bundle/枚举兜底激活（spec §5「同样算跳转成功」）与 TTY 直达照旧标已读
    #[test]
    fn deep_link_via_never_marks_read() {
        assert!(!macos_deep_link_marks_read(Some("deep-link")));
        assert!(macos_deep_link_marks_read(None)); // bundle/枚举兜底（无 via 标记）
        assert!(macos_deep_link_marks_read(Some("tty")));
        assert!(macos_deep_link_marks_read(Some("app-fallback")));
    }
}

#[cfg(test)]
mod on_demand_tests {
    // 门控契约（spec §3.2）：仅 claude/codex 且仅 CLI 形态注入；其余零开销跳过
    use super::{on_demand_injection_allowed, on_demand_marker_applies};

    #[test]
    fn applies_to_claude_and_codex_cli_only() {
        assert!(on_demand_marker_applies(Some("claude"), Some("cli")));
        assert!(on_demand_marker_applies(Some("codex"), Some("cli")));
        assert!(on_demand_marker_applies(Some("claude"), None)); // form 缺失按 CLI 处理
        assert!(!on_demand_marker_applies(Some("claude"), Some("app")));
        assert!(!on_demand_marker_applies(Some("kimi"), Some("cli"))); // 标题键够用
        assert!(!on_demand_marker_applies(Some("opencode"), Some("cli"))); // 同上
        assert!(!on_demand_marker_applies(None, Some("cli")));
    }

    #[test]
    fn pairing_ambiguous_disables_injection() {
        // 第四轮 3c 回归锁：同工具同项目双开（配对不确定）时禁用注入——
        // 错配 pid 注入会把 marker 贴到兄弟会话终端，① 层自证循环锁错窗
        assert!(on_demand_injection_allowed(
            Some("codex"),
            Some("cli"),
            false
        ));
        assert!(!on_demand_injection_allowed(
            Some("codex"),
            Some("cli"),
            true
        ));
        assert!(!on_demand_injection_allowed(
            Some("claude"),
            Some("cli"),
            true
        ));
        assert!(!on_demand_injection_allowed(
            Some("kimi"),
            Some("cli"),
            false
        ));
    }
}

#[cfg(test)]
mod scan_watch_window_tests {
    use super::normalize_watch_window;

    /// 心跳窗口契约（Task 2）：缺省/空白 → "global"（老前端不带 window 仍兼容）；
    /// 显式窗口标签原样保留（主窗 "main"、宠物浮窗 "pet"）
    #[test]
    fn defaults_to_global_and_trims_explicit_window() {
        assert_eq!(normalize_watch_window(None), "global");
        assert_eq!(normalize_watch_window(Some(String::new())), "global");
        assert_eq!(normalize_watch_window(Some("   ".to_string())), "global");
        assert_eq!(normalize_watch_window(Some("pet".to_string())), "pet");
        assert_eq!(normalize_watch_window(Some(" main ".to_string())), "main");
    }

    /// Task 2：窗口级上升沿 → 恰好一次 Action 补扫（不得叠加周期扫描）；
    /// 续期 / 单窗退出 / 下降沿都不得补扫
    #[test]
    fn watch_requests_action_scan_once_per_window_rising_edge() {
        use crate::adapter::scan_bus::{self, ScanReason};
        let _guard = scan_bus::test_guard();
        scan_bus::reset_for_test();
        let (tx, rx) = std::sync::mpsc::channel();
        scan_bus::set_test_tx_for_test(Some(tx));

        super::scan_bus_watch(Some("main".to_string()), true);
        assert!(
            matches!(rx.try_recv(), Ok(ScanReason::Action)),
            "首次在看 → Action 补扫"
        );
        super::scan_bus_watch(Some("main".to_string()), true);
        assert!(rx.try_recv().is_err(), "续期不得重复补扫");

        super::scan_bus_watch(Some("pet".to_string()), true);
        assert!(
            matches!(rx.try_recv(), Ok(ScanReason::Action)),
            "桌宠已展开时主窗聚焦 = 该窗口上升沿，也要补扫"
        );

        super::scan_bus_watch(Some("pet".to_string()), false);
        assert!(rx.try_recv().is_err(), "退出不是上升沿");
        super::scan_bus_watch(Some("pet".to_string()), true);
        assert!(
            matches!(rx.try_recv(), Ok(ScanReason::Action)),
            "重新可见 = 该窗口上升沿"
        );

        super::scan_bus_watch(None, true);
        assert!(
            matches!(rx.try_recv(), Ok(ScanReason::Action)),
            "老前端（无窗口标签）归入 global 源，首次在看同样补扫"
        );
        super::scan_bus_watch(None, true);
        assert!(rx.try_recv().is_err(), "global 源续期不补扫");

        scan_bus::set_test_tx_for_test(None);
    }
}

#[cfg(test)]
mod session_snapshot_lock_tests {
    /// 源码锁：命令层不得再直调扫描（每请求全量扫描 = 前端 3 秒轮询下的 CPU 抖动
    /// 根因），一律读 scan_bus 共享快照。
    /// 断言串用 `concat!` 拼接：`include_str!` 会把本文件（含本测试）一并纳入被检
    /// 源码，整串字面量直接写在断言里会自我命中——负向断言永远失败、正向断言永远
    /// 通过（恒真恒假两条废锁）
    #[test]
    fn sessions_command_reads_snapshot_instead_of_scanning() {
        let src = include_str!("session.rs");
        let direct_scan = concat!("adapter::", "get_all_sessions");
        let snapshot_read = concat!("scan_bus::", "current_or_scan");
        assert!(
            !src.contains(direct_scan),
            "命令层不得再直调扫描；只允许读 scan_bus 共享快照"
        );
        assert!(src.contains(snapshot_read), "命令层应经共享快照读取会话");
    }
}

#[cfg(test)]
mod marker_literal_tests {
    // 匹配侧 marker 构造回归锁（与本文件 focus_session 的内联构造逐字一致；
    // 口径内联于命令内，按互引纪律不抽取 helper，靠本锁镜像防漂移）。
    // 与注入侧锁成对：src/bin/tuvis-marker.rs marker_strips_hyphens_and_takes_12
    // 对同一 session id 断言同一字面量，两侧改动必须同步（互引：focus_session
    // marker 注释 / tuvis-marker.rs 模块注释）
    #[test]
    fn matching_side_marker_literal_matches_helper_side() {
        let session_id = "01a08083-5ca0-4948-8276-9a0b8c7d6e5f";
        let marker = format!(
            "TUVIS:{}",
            session_id
                .chars()
                .filter(|c| *c != '-')
                .take(12)
                .collect::<String>()
        );
        assert_eq!(marker, "TUVIS:01a080835ca0");
    }
}

#[cfg(test)]
mod f4_restore_pending_mapping_tests {
    use super::map_restore_flow_to_result;
    use crate::inject::restore_pending::RestoreFlow;

    /// F4 项 4A 桌面面：pending 未核销（观察未核实）不得冒充成功——待确认态以
    /// 可读 Err 承载（RESTORE_PENDING 前缀 + 人工核对指引），与移动端 pending
    /// 回执同一状态机产物。
    #[test]
    fn pending_unsettled_maps_to_readable_error_not_ok() {
        let r = map_restore_flow_to_result(Ok(RestoreFlow::Dispatched { confirmed: false }))
            .unwrap_err();
        assert!(
            r.starts_with("RESTORE_PENDING:") && r.contains("人工核对"),
            "待确认必须显性化（不假成功）：{r}"
        );
        let r2 = map_restore_flow_to_result(Ok(RestoreFlow::PendingRefused)).unwrap_err();
        assert!(
            r2.starts_with("RESTORE_PENDING:") && r2.contains("不会重复开窗"),
            "复请求被拒同形（不重复开窗语义在文案）：{r2}"
        );
    }

    /// 确认面（出手后观察确认 / 复查核销）与放弃面 → Ok（零行为变更面）。
    #[test]
    fn confirmed_and_abandoned_map_to_ok() {
        for flow in [
            RestoreFlow::Dispatched { confirmed: true },
            RestoreFlow::PendingConfirmed,
            RestoreFlow::Abandoned,
        ] {
            assert!(
                map_restore_flow_to_result(Ok(flow.clone())).is_ok(),
                "确认/核销/放弃必须是 Ok：{flow:?}"
            );
        }
        // 出手失败原样透传（哨兵串转译在命令层既有臂）
        let e = map_restore_flow_to_result(Err("no_cwd".to_string())).unwrap_err();
        assert_eq!(e, "no_cwd");
    }

    /// IC fix round 1（P1-B）桌面面：起窗权在途（准备/交付仍在执行）时放弃被
    /// 暂缓——不得 Ok（放弃未发生，不冒充成功），以 RESTORE_DELIVERY_IN_FLIGHT
    /// 前缀 + 等待核对指引诚实承载。
    #[test]
    fn abandon_deferred_maps_to_honest_deferred_error() {
        let r = map_restore_flow_to_result(Ok(RestoreFlow::AbandonDeferred)).unwrap_err();
        assert!(
            r.starts_with("RESTORE_DELIVERY_IN_FLIGHT:") && r.contains("等待"),
            "放弃暂缓必须显性化（不假成功不假放弃）：{r}"
        );
    }
}

/// GB fix round 1（GR1 GB-1）：G2 三核对哨兵的桌面 toast 转译臂测试——哨兵以
/// **带前缀形态** `"哨兵: 中文…"` 产出，旧裸哨兵 `==` 转译臂恒 miss（死码），
/// toast 直展带前缀原文。断言恢复：三种带前缀形态（+ 裸码防御形态）→ 申报文案；
/// 非哨兵失败原文透传。
/// （GE 重冻结补 `#[cfg(test)]`：fix1 遗漏模块门导致测试体编译进生产 lib
/// （clippy unused-imports 活体）——补门零行为变化，测试仍随 `cargo test` 运行。）
#[cfg(test)]
mod g2_restore_error_translation_tests {
    use super::translate_restore_error;
    use crate::inject::resume::{
        OC_RESUME_DIRECTORY_UNRESOLVED, OC_RESUME_ENDPOINT_NOT_LOOPBACK,
        OC_RESUME_REGISTRATION_UNVERIFIED,
    };

    /// 三种带前缀形态 → 各自申报文案（GR1 指出的死码臂逐臂锁定）。
    #[test]
    fn prefixed_g2_sentinels_translate_to_declared_toasts() {
        let endpoint_prefixed = format!(
            "{OC_RESUME_ENDPOINT_NOT_LOOPBACK}: 登记端点非回环（http://192.168.1.10:49374），拒绝起窗"
        );
        assert_eq!(
            translate_restore_error(&endpoint_prefixed),
            "恢复登记端点非回环（只允许连接本机 serve），已拒绝打开",
            "带前缀形态必须命中转译臂（修复前恒 miss 直展原文）"
        );
        let registration_prefixed = format!(
            "{OC_RESUME_REGISTRATION_UNVERIFIED}: 登记进程（pid 99）已不在运行或启动事实不可读——登记为旧代际残迹，拒绝起窗；请重启 opencode 服务后重试"
        );
        assert_eq!(
            translate_restore_error(&registration_prefixed),
            "恢复登记进程已不在运行（旧代际登记残迹），已拒绝打开；请重启 opencode 服务后重试"
        );
        let directory_prefixed = format!(
            "{OC_RESUME_DIRECTORY_UNRESOLVED}: 目标会话目录不可解析（/tmp/gone），拒绝起窗"
        );
        assert_eq!(
            translate_restore_error(&directory_prefixed),
            "目标会话目录不存在或不可解析，已拒绝打开"
        );
    }

    /// 裸码形态同样命中（防御：上游若回退裸码产出不致再死码）；旧裸哨兵既有
    /// 转译保持。
    #[test]
    fn bare_g2_codes_and_legacy_sentinels_still_translate() {
        assert_eq!(
            translate_restore_error(OC_RESUME_ENDPOINT_NOT_LOOPBACK),
            "恢复登记端点非回环（只允许连接本机 serve），已拒绝打开"
        );
        assert_eq!(
            translate_restore_error(OC_RESUME_REGISTRATION_UNVERIFIED),
            "恢复登记进程已不在运行（旧代际登记残迹），已拒绝打开；请重启 opencode 服务后重试"
        );
        assert_eq!(
            translate_restore_error(OC_RESUME_DIRECTORY_UNRESOLVED),
            "目标会话目录不存在或不可解析，已拒绝打开"
        );
        assert_eq!(
            translate_restore_error("no_resume_command"),
            "该工具 resume 命令待查证，暂不支持一键打开"
        );
        assert_eq!(
            translate_restore_error("no_cwd"),
            "该会话没有项目目录信息，无法在电脑上打开"
        );
    }

    /// 非哨兵失败（出手后错误）原文透传——不得被误吞。
    #[test]
    fn non_sentinel_failures_pass_through_unchanged() {
        let raw = "RESUME_ALL_CHANNELS_FAIL: 全部 resume 通道失败：Terminal.app: osascript 失败";
        assert_eq!(translate_restore_error(raw), raw);
        assert_eq!(
            translate_restore_error("osascript 执行失败（退出码 1）"),
            "osascript 执行失败（退出码 1）"
        );
    }
}

// ==== P1-1 RED：候选模式下两个桌面首屏快照命令必须先分流到 A 专用源 ====
//
// 行为级证明在 `adapter::scan_bus::nq_desktop_snapshot_dispatch_tests`：
// `get_sessions_snapshot` 无 AppHandle，可在候选运行态 + 无 worker + 无缓存时
// 直接调用真实命令。
//
// `get_all_sessions` 的入口参数是 `tauri::AppHandle`：本仓库未启用 tauri 的
// `test` feature（无 `tauri::test::mock_app`），也没有既有 AppHandle 测试缝，
// 单测无法构造该入口。故这里用源码顺序锁住与行为等价的契约：候选分流
// （`nq_a_session_source`）必须出现在通用扫描调用之前。实现修好后两条命令
// 都应命中；缺测试缝的说明见最终报告。
#[cfg(test)]
mod nq_candidate_desktop_snapshot_dispatch_tests {
    use super::function_body;

    fn assert_nq_branch_precedes_generic_scan(src: &str, signature: &str, scan_call: &str) {
        let body = function_body(src, signature);
        // concat! 防 include_str! 自命中：本测试源码就在被检文件里。
        let branch = body
            .find(concat!("nq_a_", "session_source("))
            .unwrap_or_else(|| {
                panic!(
                    "{signature} 必须在触发通用扫描前分流到 nq_a_session_source（A 专用源）；\
                     实际函数体:\n{body}"
                )
            });
        let scan = body.find(scan_call).unwrap_or_else(|| {
            panic!("{signature} 未找到通用扫描调用 `{scan_call}`；实际函数体:\n{body}")
        });
        assert!(
            branch < scan,
            "{signature} 的 NQ 分流必须早于通用扫描（branch={branch}, scan={scan}）：\n{body}"
        );
    }

    /// `get_all_sessions` 包着 `scan_bus::current_or_scan`（scan_bus.rs 的
    /// `current_snapshot_or_scan` 冷启动补扫入口）：候选分流必须在它之前。
    /// P1-1 泛型化后签名带 `<R: tauri::Runtime>`，needle 随之更新（语义不变）。
    #[test]
    fn get_all_sessions_branches_to_nq_source_before_generic_scan() {
        let src = include_str!("session.rs");
        assert_nq_branch_precedes_generic_scan(
            src,
            concat!("pub async fn get_all_", "sessions<R: tauri::Runtime>("),
            concat!("scan_bus::", "current_or_scan"),
        );
    }

    /// 两个首屏命令共享同一分流契约，防止只修一个入口。
    #[test]
    fn get_sessions_snapshot_branches_to_nq_source_before_generic_scan() {
        let src = include_str!("session.rs");
        assert_nq_branch_precedes_generic_scan(
            src,
            concat!("pub async fn get_sessions_", "snapshot("),
            concat!("scan_bus::", "current_snapshot_read"),
        );
    }
}
