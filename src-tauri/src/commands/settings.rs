// 设置、工具检测、子 Agent 命令

use crate::database::SubAgentRecord;
use tauri::Emitter;

#[tauri::command]
pub fn get_setting(key: String) -> Option<String> {
    if key == "antigravity.approval.v1" {
        return None;
    }
    crate::database::get_setting(&key)
}

#[tauri::command]
pub fn set_setting(key: String, value: String) -> Result<(), String> {
    if key == crate::services::antigravity_control::config::KEY || key == "antigravity.approval.v1"
    {
        return Err("reserved".into());
    }
    use crate::services::opencode_native::policy::{
        write_policy, OpenCodeInteractionPolicy, POLICY_KEY,
    };
    if key == POLICY_KEY {
        let policy: OpenCodeInteractionPolicy =
            serde_json::from_value(serde_json::Value::String(value))
                .map_err(|_| "OC_POLICY_INVALID: 无效的 OpenCode 交互策略".to_string())?;
        return write_policy(&crate::remote::pairing::DeviceStore::global(), policy)
            .map_err(|error| error.message);
    }
    crate::database::set_setting(&key, &value);
    Ok(())
}

/// 主题 SSOT 写入（issue #3）：主题事实源是 DB settings KV（`ui_theme`），
/// 主窗口/设置窗口等所有窗口共享同一份。写库后广播全局事件 `tuvis-theme-changed`，
/// 各窗口（独立 WebView，storage 事件不互通）凭此实时跟随；payload 为
/// `{ theme: "dark"|"light"|"system" }`，与前端 theme-provider 的约定一致。
#[tauri::command]
pub fn set_theme(app: tauri::AppHandle, theme: String) {
    crate::database::set_setting("ui_theme", &theme);
    let _ = app.emit("tuvis-theme-changed", serde_json::json!({ "theme": theme }));
}

#[tauri::command]
pub fn detect_tools() -> Vec<crate::linker::detector::ToolDetection> {
    crate::linker::detector::detect_all_tools()
}

#[tauri::command]
pub fn detect_subagents(tool_id: String) -> crate::services::SubagentDetection {
    crate::services::detect_subagents(&tool_id)
}

#[tauri::command]
pub fn list_sub_agents(tool_id: String) -> Vec<SubAgentRecord> {
    crate::database::list_sub_agents(&tool_id)
}

/// 手动关闭未读卡（X 按钮）→ 标记已读（删除未读行）。
/// T1：删行后广播 session-read——看板/宠物是独立 WebView，宠物窗口凭此事件
/// 同步已读置位（否则宠物头顶卡在别处已读后仍滞留，与看板不一致）
///
/// R1：命令改为 async——变更本身轻量，补扫（可能等在飞 2s + 完整扫描）放进
/// 阻塞线程池，不冻结主线程 IPC；applied=false 表示补扫降级，前端不得假成功。
#[tauri::command]
pub async fn mark_session_read(
    app: tauri::AppHandle,
    agent_type: String,
    session_id: String,
    // H07 最终批 I5：DSH 卡的已读按实例限定（None = 非 DSH / 旧客户端）
    instance_id: Option<String>,
) -> crate::commands::session::MutationOutcome {
    crate::database::dao::unread::delete(
        &agent_type.to_lowercase(),
        &session_id,
        instance_id.as_deref(),
    );
    // issue #35-1：已读墓碑——缓存失忆（长间隙清缓存 / 兔维斯 重启）后
    // Insert 边沿与补偿据此不再复活已读未读卡
    crate::database::dao::unread::mark_read(
        &agent_type.to_lowercase(),
        &session_id,
        instance_id.as_deref(),
    );
    let _ = app.emit(
        "session-read",
        serde_json::json!({ "agentType": agent_type, "sessionId": session_id }),
    );
    // R1：完整扫描（可能等在飞 2s）放进阻塞线程池，命令本身不跑扫描
    // F5（复核 R-2 修正）：门槛纪元在**已读写入完成之后**取（applied=false 时前端
    // 以 epoch 大于门槛的快照事件作为「已读已反映」的凭据；入口取值会放行写入之前
    // 启动的旧扫描，让未读态复活）
    match tauri::async_runtime::spawn_blocking(|| {
        let gate_epoch = crate::adapter::scan_bus::scan_epoch();
        crate::adapter::scan_bus::scan_after_mutation(std::time::Duration::from_secs(2), gate_epoch)
    })
    .await
    {
        Ok(result) => crate::commands::session::MutationOutcome {
            applied: result.applied,
            version: result.snapshot.version,
            epoch: result.gate_epoch,
        },
        Err(e) => {
            ::log::error!("已读变更后补扫任务异常: {e}");
            crate::commands::session::MutationOutcome {
                applied: false,
                version: crate::adapter::scan_bus::version(),
                // 补扫任务异常：以「此刻之后」的纪元为门槛，取晚不取早
                epoch: crate::adapter::scan_bus::scan_epoch(),
            }
        }
    }
}

/// 工具勾选列表（含 managed 标志：是否存在启用的分配）
#[tauri::command]
pub fn get_tool_settings() -> Vec<crate::services::tool_settings::ToolSetting> {
    crate::services::tool_settings::get_tool_settings()
}

/// 单工具程序定位详情（设置页「程序定位」行：来源/绝对入口/真实 binary/版本）。
/// 版本探测有界（3s）且是**诊断信息**：失败/超时 → version = None（前端展示
/// 「未知」），绝不据此宣称未安装或版本错配。
#[tauri::command]
pub async fn get_tool_program(
    tool_id: String,
    // 版本探测是独立的额外开销（启动 CLI 子进程，OpenCode 二进制较大冷启动慢）：
    // 打开设置页只解析路径（false）；用户点「刷新」才探测版本（Some(true)）。
    probe_version: Option<bool>,
) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        use crate::linker::program_locator;
        if !program_locator::LOCATOR_TOOLS.contains(&tool_id.as_str()) {
            return Err(format!("CLI_UNSUPPORTED: 工具 {} 不支持程序定位", tool_id));
        }
        let explicit_path =
            crate::database::dao::settings::get_setting(&program_locator::setting_key(&tool_id));
        match program_locator::resolve_tool_program(&tool_id) {
            Ok(program) => {
                let version = if probe_version.unwrap_or(false) {
                    program_locator::probe_version(&program.launch_entry)
                } else {
                    None
                };
                Ok(serde_json::json!({
                    "toolId": tool_id,
                    "resolved": true,
                    "source": program.source.as_str(),
                    "launchEntry": program.launch_entry.to_string_lossy(),
                    "binary": program.binary.to_string_lossy(),
                    "wrapper": program.wrapper,
                    "version": version,
                    "explicitPath": explicit_path,
                    "error": null,
                }))
            }
            Err(error) => Ok(serde_json::json!({
                "toolId": tool_id,
                "resolved": false,
                "source": null,
                "launchEntry": null,
                "binary": null,
                "wrapper": false,
                "version": null,
                "explicitPath": explicit_path,
                "error": { "code": error.code, "message": error.message },
            })),
        }
    })
    .await
    .map_err(|error| format!("TOOL_PROGRAM_TASK_FAILED: 读取程序定位详情失败：{error}"))?
}

/// 设置/清除单工具显式程序路径。`path = null/空` = 清除为自动；非法路径
/// （非绝对/不存在/不可执行/OpenCode 指向包装器/含 cmd 无法表示字符）→ Err
/// 且不落库。只接受桌面选择器给出的绝对路径，不做远程任意输入。
#[tauri::command]
pub fn set_tool_program(tool_id: String, path: Option<String>) -> Result<(), String> {
    crate::linker::program_locator::set_explicit_program(&tool_id, path.as_deref())
}

/// 批量保存重入互斥（review-2 Important 1）：异步化后两次调用可真并行，而
/// 还原/回滚路径的 create_link 是「先删后建」（linker/mod.rs），并发方会在
/// 竞态窗口内删掉对方刚还原的真实目录——同一时刻只允许一次批量保存
static APPLY_GUARD: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// 批量保存工具勾选（取消勾选清理 / 重新勾选重建，返回明细）
#[tauri::command]
pub async fn update_tool_settings(
    app: tauri::AppHandle,
    changes: Vec<crate::services::tool_settings::ToolSettingChange>,
) -> Result<crate::services::tool_settings::ApplyResult, String> {
    // issue #36-2：非 async 命令在主线程执行，apply 内含 copy_dir_recursive 等大目录
    // 文件操作，保存期间会冻结全部窗口的 IPC——移到运行时阻塞线程池执行（Tauri 官方
    // 对重活的建议），主线程与 async worker 均不受阻。
    // 守卫在阻塞线程内获取（std MutexGuard 不可跨 await）
    let result = tauri::async_runtime::spawn_blocking(move || {
        // review-3：区分两种 try_lock 失败——WouldBlock 是真重入（拒绝）；
        // Poisoned 是前次持有者 panic 后锁已空闲，而守卫数据是 ()（无可损坏状态），
        // 中毒保护无意义，into_inner 恢复放行重试，否则一次 panic 会让后续保存
        // 永久误报「进行中」直到重启
        let _guard = match APPLY_GUARD.try_lock() {
            Ok(guard) => guard,
            Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                return Err(
                    "W5_APPLY_IN_PROGRESS: tool settings save already in progress".to_string(),
                )
            }
        };
        Ok::<crate::services::tool_settings::ApplyResult, String>(
            crate::services::tool_settings::apply_tool_changes(changes),
        )
    })
    .await
    .map_err(|e| {
        // JoinError（后台任务 panic）不得伪装成「已应用」：走 Err 让前端报错
        //（review-2 Important 2：空 ApplyResult + 无条件 success toast = 伪成功）。
        // 结构化错误码由前端 i18n 渲染（同 issue #36-3 模式，review-3）
        log::error!("update_tool_settings background task failed: {e}");
        format!("W5_APPLY_TASK_FAILED: {e}")
    })??;
    // N2：跨窗口广播工具勾选变化。设置窗口与主窗口是独立 WebView、各持 QueryClient，
    // 设置页本地的 invalidateQueries 触达不到主窗口——主窗口靠此事件失效缓存
    let _ = app.emit("tools-changed", ());
    Ok(result)
}

/// 前端工具列下发项（资源视图 / 设置声音区的唯一样式来源）
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EnabledTool {
    pub id: String,
    pub label: String,
    /// 资源能力标志（前端据其渲染「暂不支持」，不按工具 id 硬编码）。
    /// skill 启停：dsh 已放开（用户 2026-09-14 验收裁决要求 UI 增减链接管理；
    /// 依据：①后台补链已事实性写 ~/.dsh/skills 且链接有效 ②dsh skill-filesystem
    /// 源码有专用符号链接处理分支 + followSymlinks 配置，跟随符号链接是受支持形态；
    /// 随注册表演化，有 skill_dir 分支的工具即为支持）
    pub skill_toggle_supported: bool,
    pub mcp_supported: bool,
    pub plugin_supported: bool,
    /// Antigravity App 与 CLI 安装态分别下发（其他工具缺席）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_installed: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cli_installed: Option<bool>,
    /// Antigravity 是否有专用 Skill 预设应用能力（macOS 与 Windows 均开放受管整包复制写入）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub antigravity_skill_write: Option<bool>,
    /// Antigravity 全局 MCP 预设/管理能力（独立于 Skill 写入开关）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub antigravity_mcp_supported: Option<bool>,
}

/// 前端工具列的唯一下发源（W5：勾选状态驱动，替代三处硬编码 TOOLS）
#[tauri::command]
pub fn list_enabled_tools() -> Vec<EnabledTool> {
    crate::adapter::TOOL_IDS
        .iter()
        .filter(|id| crate::database::dao::agent_tool::get_tool_enabled(id))
        .filter_map(|id| {
            crate::adapter::adapter_by_id(id).map(|a| {
                let antigravity = (*id == "antigravity")
                    .then(|| crate::adapter::antigravity::detect_installations());
                EnabledTool {
                    id: id.to_string(),
                    label: a.name().to_string(),
                    // Antigravity P1 专用资源面板不使用通用 skill/MCP/plugin 写入位；
                    // 能力值如实为 false（由前端走独立 AntigravityResources 视图）。
                    skill_toggle_supported: *id != "antigravity"
                        && crate::adapter::primary_skill_dir(id).is_some(),
                    mcp_supported: *id != "antigravity" && a.mcp_config_path().is_some(),
                    plugin_supported: *id != "antigravity" && !a.plugin_dirs().is_empty(),
                    app_installed: antigravity.map(|i| i.app),
                    cli_installed: antigravity.map(|i| i.cli),
                    antigravity_skill_write: antigravity
                        .map(|_| crate::services::resource::antigravity::skill_write_enabled()),
                    antigravity_mcp_supported: antigravity
                        .map(|_| crate::services::resource::antigravity::mcp_write_enabled()),
                }
            })
        })
        .collect()
}

/// T5 信号健康度：per-tool hook 通道状态（设置页「信号健康度」分区按需查询；
/// 无轮询——仅分区打开/手动刷新时调用）。数据链路全复用既有设施：注册状态读
/// KV、事件读 30s TTL 事件目录、会话归属走 scan_bus::ensure_fresh（动作路径取
/// 新鲜快照：快照龄超窗才补扫一次并等待，与扫描总线共用同一把单飞，零额外扫描
/// 预算）
#[tauri::command]
pub async fn hook_signal_health() -> Vec<crate::monitor::hooks::ToolSignalHealth> {
    // 会话扫描是重活（sysinfo 全进程刷新 + 文件解析），同步命令在主线程执行会
    // 冻结全部窗口 IPC——移到运行时阻塞线程池执行（同 get_all_sessions 命令惯例）
    tauri::async_runtime::spawn_blocking(|| {
        let tools: Vec<(String, String)> = crate::adapter::all_adapters()
            .into_iter()
            .filter(|a| a.hook_supported())
            .map(|a| (a.agent_type().tool_id().to_string(), a.name().to_string()))
            .collect();
        // 会话归属属于动作路径：宁可等一次补扫，也不拿陈旧快照做归属判定
        //（超时上限 3s，超时后按现有快照降级继续，不阻塞面板）
        let response = crate::adapter::scan_bus::ensure_fresh(
            std::time::Duration::from_secs(2),
            std::time::Duration::from_secs(3),
        )
        .data
        .clone();
        let registered_of = |tool_id: &str| {
            crate::database::get_setting(&format!("hooks_registered_{tool_id}")).as_deref()
                == Some("true")
        };
        let tools_ref: Vec<(&str, &str)> = tools
            .iter()
            .map(|(id, label)| (id.as_str(), label.as_str()))
            .collect();
        let mut health = crate::monitor::hooks::compute_tool_signal_health(
            &tools_ref,
            &registered_of,
            &crate::monitor::hooks::read_hook_events(),
            &response.sessions,
        );
        // 1A 未注册原因在命令层后处理（而非塞进 compute 纯函数），两个理由：
        // ① compute_tool_signal_health 的签名/注入口径不动，既有 signal_health_tests
        // 零改动（测试面最小）；② reason 的输入 helper 探测依赖 current_exe/home，
        // 属环境敏感信息，不宜混进 tempdir/内存可测的纯函数——探测单独跑一次，
        // 结论经 unregistered_reason_for 纯函数（hooks.rs 侧可测）落到行上
        let helper_present = crate::monitor::hooks::probe_hook_listener_helper();
        let agy_state = dirs::home_dir().map(|home| {
            let helper = crate::monitor::hooks::antigravity_hook_listener_path(&home);
            inspect_antigravity_signal_health(&home, &helper)
        });
        for h in &mut health {
            if h.tool_id == "antigravity" {
                if let Some(state) = agy_state {
                    h.hook_state = Some(state.hook_state.to_string());
                    h.statusline_state = Some(state.statusline_state.to_string());
                    h.registered = state.hook_state == "managed";
                }
            }
            h.unregistered_reason = crate::monitor::hooks::unregistered_reason_for(
                &h.tool_id,
                h.registered,
                helper_present,
            );
        }
        health
    })
    .await
    .unwrap_or_else(|e| {
        // JoinError（后台任务 panic）→ 空表（前端渲染空态，不伪装成功数据）
        ::log::error!("hook_signal_health 扫描任务异常: {e}");
        Vec::new()
    })
}

/// Antigravity 信号通道分项健康快照（供纯函数测试与 IPC 共用）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AntigravitySignalState {
    pub hook_state: &'static str,
    pub statusline_state: &'static str,
}

/// Antigravity 信号通道安装结果（分项如实上报，不强行覆盖非托管第三方配置或损坏文件）。
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AntigravitySignalInstallReport {
    pub hook_state: String,
    pub statusline_state: String,
    pub hook_outcome: String,
    pub statusline_outcome: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hook_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub statusline_error: Option<String>,
}

/// Antigravity 信号通道安全卸载结果（仅移除归属 Tuvis 的条目）。
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AntigravitySignalUninstallReport {
    pub hook_removed: usize,
    pub statusline_removed: bool,
    pub hook_state: String,
    pub statusline_state: String,
}

/// 只读检查指定根目录下的 Antigravity Hook 与 CLI `statusLine` 健康状态。
pub(crate) fn inspect_antigravity_signal_health(
    home: &std::path::Path,
    helper_path: &std::path::Path,
) -> AntigravitySignalState {
    let hooks_cfg = crate::monitor::hooks::antigravity_hooks_config_path(home);
    let hook_state = crate::monitor::hooks::antigravity_hooks_config_state(
        &hooks_cfg,
        crate::adapter::antigravity::ANTIGRAVITY_DEFAULT_HOOK_EVENTS,
        helper_path,
    )
    .as_str();
    let statusline_cfg = crate::monitor::antigravity::statusline::statusline_config_path(home);
    let statusline_state =
        crate::monitor::antigravity::statusline::statusline_config_state_in_file(
            &statusline_cfg,
            helper_path,
        )
        .as_str();
    AntigravitySignalState {
        hook_state,
        statusline_state,
    }
}

/// 安全安装 Antigravity Hook（绝不注册 `PreToolUse`）与 CLI `statusLine`（绝不覆盖用户自定义栏）。
#[cfg(test)]
pub(crate) fn install_antigravity_signal_channels_in(
    home: &std::path::Path,
    helper_path: &std::path::Path,
    is_windows: bool,
) -> AntigravitySignalInstallReport {
    install_antigravity_signal_channels_with_writer(
        home,
        helper_path,
        is_windows,
        crate::monitor::antigravity::statusline::write_config_pretty,
    )
}

pub(crate) fn install_antigravity_signal_channels_with_writer(
    home: &std::path::Path,
    helper_path: &std::path::Path,
    is_windows: bool,
    write: impl FnOnce(&std::path::Path, &serde_json::Value, &serde_json::Value) -> Result<(), String>,
) -> AntigravitySignalInstallReport {
    install_antigravity_signal_channels_with_snapshot(home, helper_path, is_windows, write).0
}

/// 安装信号通道并返回状态行安装锁内确定的「实际写入前后值」（仅在本次真实改变时 Some）。
pub(crate) fn install_antigravity_signal_channels_with_snapshot(
    home: &std::path::Path,
    helper_path: &std::path::Path,
    is_windows: bool,
    write: impl FnOnce(&std::path::Path, &serde_json::Value, &serde_json::Value) -> Result<(), String>,
) -> (
    AntigravitySignalInstallReport,
    Option<(Option<serde_json::Value>, serde_json::Value)>,
) {
    let hooks_cfg = crate::monitor::hooks::antigravity_hooks_config_path(home);
    let (hook_outcome, hook_error) = match crate::monitor::hooks::register_antigravity_hooks_in_file(
        &hooks_cfg,
        crate::adapter::antigravity::ANTIGRAVITY_DEFAULT_HOOK_EVENTS,
        helper_path,
    ) {
        Ok(res) if res.added > 0 || res.updated > 0 => ("installed".to_string(), None),
        Ok(_) => ("alreadyManaged".to_string(), None),
        Err(err) => ("failed".to_string(), Some(err)),
    };

    let statusline_cfg = crate::monitor::antigravity::statusline::statusline_config_path(home);
    let mut changed = None;
    let (statusline_outcome, statusline_error) =
        match crate::monitor::antigravity::statusline::install_statusline_with_writer_snapshot(
            &statusline_cfg,
            helper_path,
            is_windows,
            write,
        ) {
            Ok(snapshot) => {
                changed = snapshot.changed;
                match snapshot.outcome {
                    crate::monitor::antigravity::statusline::StatusLineInstallOutcome::Installed => {
                        ("installed".to_string(), None)
                    }
                    crate::monitor::antigravity::statusline::StatusLineInstallOutcome::AlreadyManaged { .. } => {
                        ("alreadyManaged".to_string(), None)
                    }
                    crate::monitor::antigravity::statusline::StatusLineInstallOutcome::SkippedUserCustom => {
                        ("skippedUserCustom".to_string(), None)
                    }
                }
            }
            Err(err) => ("failed".to_string(), Some(err)),
        };

    let after = inspect_antigravity_signal_health(home, helper_path);
    (
        AntigravitySignalInstallReport {
            hook_state: after.hook_state.to_string(),
            statusline_state: after.statusline_state.to_string(),
            hook_outcome,
            statusline_outcome,
            hook_error,
            statusline_error,
        },
        changed,
    )
}

/// 安全卸载 Antigravity Hook 与 CLI `statusLine`（仅移除归属 Tuvis 且内容匹配的条目）。
#[cfg(test)]
pub(crate) fn uninstall_antigravity_signal_channels_in(
    home: &std::path::Path,
    helper_path: &std::path::Path,
) -> Result<AntigravitySignalUninstallReport, String> {
    uninstall_antigravity_signal_channels_with_writer(
        home,
        helper_path,
        crate::monitor::antigravity::statusline::write_config_pretty,
    )
}

pub(crate) fn uninstall_antigravity_signal_channels_with_writer(
    home: &std::path::Path,
    helper_path: &std::path::Path,
    write: impl FnOnce(&std::path::Path, &serde_json::Value, &serde_json::Value) -> Result<(), String>,
) -> Result<AntigravitySignalUninstallReport, String> {
    let hooks_cfg = crate::monitor::hooks::antigravity_hooks_config_path(home);
    let hook_removed =
        crate::monitor::hooks::unregister_antigravity_hooks_in_file(&hooks_cfg, helper_path)?;
    let statusline_cfg = crate::monitor::antigravity::statusline::statusline_config_path(home);
    let statusline_removed =
        crate::monitor::antigravity::statusline::uninstall_statusline_with_writer(
            &statusline_cfg,
            helper_path,
            write,
        )?;
    let after = inspect_antigravity_signal_health(home, helper_path);
    Ok(AntigravitySignalUninstallReport {
        hook_removed,
        statusline_removed,
        hook_state: after.hook_state.to_string(),
        statusline_state: after.statusline_state.to_string(),
    })
}

/// 安装/修复 Antigravity 信号通道（Hook + CLI `statusLine`）。
/// 默认绝不注册 `PreToolUse`，绝不覆盖用户自定义 `statusLine` 或非法 JSON。
#[tauri::command]
pub async fn install_antigravity_signal_channels() -> Result<AntigravitySignalInstallReport, String>
{
    tauri::async_runtime::spawn_blocking(|| {
        let home = dirs::home_dir().ok_or_else(|| "无法定位用户主目录".to_string())?;
        let helper = crate::monitor::hooks::install_hook_listener_helper()
            .unwrap_or_else(|| crate::monitor::hooks::antigravity_hook_listener_path(&home));
        Ok(install_antigravity_signal_channels_with_writer(
            &home,
            &helper,
            cfg!(windows),
            crate::services::antigravity_control::config::write_statusline,
        ))
    })
    .await
    .map_err(|e| {
        format!("AGY_SIGNAL_INSTALL_TASK_FAILED: 安装 Antigravity 信号通道任务异常: {e}")
    })?
}

/// 安全卸载 Antigravity 信号通道（仅移除归属 Tuvis 的条目）。
#[tauri::command]
pub async fn uninstall_antigravity_signal_channels(
) -> Result<AntigravitySignalUninstallReport, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let home = dirs::home_dir().ok_or_else(|| "无法定位用户主目录".to_string())?;
        let helper = crate::monitor::hooks::antigravity_hook_listener_path(&home);
        uninstall_antigravity_signal_channels_with_writer(
            &home,
            &helper,
            crate::services::antigravity_control::config::write_statusline,
        )
    })
    .await
    .map_err(|e| {
        format!("AGY_SIGNAL_UNINSTALL_TASK_FAILED: 卸载 Antigravity 信号通道任务异常: {e}")
    })?
}

#[cfg(test)]
mod action_path_snapshot_lock_tests {
    /// 源码锁：设置页「信号健康度」的会话归属属于动作路径，必须经
    /// `scan_bus::ensure_fresh` 取新鲜快照，不得回退到直调扫描。
    /// 断言串用 `concat!` 拼接：`include_str!` 会把本文件（含本测试）一并纳入被检
    /// 源码，整串字面量直接写在断言里会自我命中（同 commands/session.rs 先例）。
    #[test]
    fn session_attribution_uses_fresh_snapshot() {
        let src = include_str!("settings.rs");
        let fresh = concat!("scan_bus::", "ensure_fresh");
        let direct_scan = concat!("adapter::", "get_all_sessions");
        assert!(
            src.contains(fresh),
            "会话归属应经 scan_bus::ensure_fresh 取新鲜快照"
        );
        assert!(
            !src.contains(direct_scan),
            "不得直调 get_all_sessions（动作路径须保证快照新鲜）"
        );
    }

    /// OpenCode v2.4.1：`OPENCODE_CONFIG_DIR` 是全局配置目录的**替代**，不是追加；
    /// XDG 根需再拼 `opencode/`，默认 home 根同理。安装器必须写进 loader 实际枚举的目录。
    /// 覆盖仅 Windows 启用，macOS 仍走固定根。
    #[test]
    fn opencode_observer_config_dir_prefers_upstream_override_then_xdg_then_home() {
        use super::resolve_opencode_tui_config_dir;
        use std::path::PathBuf;

        let custom = PathBuf::from("D:/custom/opencode");
        assert_eq!(
            resolve_opencode_tui_config_dir(
                Some(custom.clone()),
                Some(PathBuf::from("C:/xdg")),
                Some(PathBuf::from("C:/Users/u")),
                true,
            )
            .unwrap(),
            custom
        );
        assert_eq!(
            resolve_opencode_tui_config_dir(
                Some(PathBuf::new()),
                Some(PathBuf::from("C:/xdg")),
                Some(PathBuf::from("C:/Users/u")),
                true,
            )
            .unwrap(),
            PathBuf::from("C:/xdg/opencode")
        );
        assert_eq!(
            resolve_opencode_tui_config_dir(
                Some(custom),
                None,
                Some(PathBuf::from("C:/Users/u")),
                false,
            )
            .unwrap(),
            PathBuf::from("C:/Users/u/.config/opencode"),
            "非 Windows 不得让覆盖目录拆散观察插件与桥接配置"
        );
        assert_eq!(
            resolve_opencode_tui_config_dir(None, None, Some(PathBuf::from("C:/Users/u")), false,)
                .unwrap(),
            PathBuf::from("C:/Users/u/.config/opencode")
        );
        assert!(resolve_opencode_tui_config_dir(None, None, None, true).is_err());
    }

    /// P2 任务 7：Antigravity 信号健康度分项检测与安全安装/卸载（隔离 tempdir，不触真实 ~/.gemini）。
    #[test]
    fn agy_p2_signal_health() {
        use super::{
            inspect_antigravity_signal_health, install_antigravity_signal_channels_in,
            uninstall_antigravity_signal_channels_in,
        };
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let safe_helper = home.join(".tuvis").join("bin").join("tuvis-hook-listener");

        // 1) 未注册：两项均为 missing
        let initial = inspect_antigravity_signal_health(home, &safe_helper);
        assert_eq!(initial.hook_state, "missing");
        assert_eq!(initial.statusline_state, "missing");

        // 2) 安全安装：两项转为 managed，且绝不注册 PreToolUse
        let installed = install_antigravity_signal_channels_in(home, &safe_helper, false);
        assert_eq!(installed.hook_state, "managed");
        assert_eq!(installed.statusline_state, "managed");
        assert_eq!(installed.hook_outcome, "installed");
        assert_eq!(installed.statusline_outcome, "installed");
        let hooks_raw = std::fs::read_to_string(home.join(".gemini/config/hooks.json")).unwrap();
        assert!(
            !hooks_raw.contains("PreToolUse"),
            "默认绝不得注册 PreToolUse"
        );

        // 3) 安全卸载：仅移除我方条目，回到 missing
        let uninstalled = uninstall_antigravity_signal_channels_in(home, &safe_helper).unwrap();
        assert!(uninstalled.hook_removed > 0);
        assert!(uninstalled.statusline_removed);
        assert_eq!(uninstalled.hook_state, "missing");
        assert_eq!(uninstalled.statusline_state, "missing");

        // 4) 存在用户自定义 statusLine：绝不覆盖，状态如实报告 userCustom
        let sl_path = home.join(".gemini/antigravity-cli/settings.json");
        std::fs::create_dir_all(sl_path.parent().unwrap()).unwrap();
        std::fs::write(
            &sl_path,
            r#"{"statusLine":{"command":"/usr/local/bin/my-statusline","stack_with_default":false}}"#,
        )
        .unwrap();
        let custom_report = install_antigravity_signal_channels_in(home, &safe_helper, false);
        assert_eq!(custom_report.hook_state, "managed");
        assert_eq!(custom_report.statusline_state, "userCustom");
        assert_eq!(custom_report.statusline_outcome, "skippedUserCustom");
        let sl_after = std::fs::read_to_string(&sl_path).unwrap();
        assert!(
            sl_after.contains("/usr/local/bin/my-statusline"),
            "绝不得覆盖用户自定义 statusLine"
        );

        // 5) 非法 JSON 损坏：如实报 invalidJson 且拒绝覆盖
        let hooks_path = home.join(".gemini/config/hooks.json");
        std::fs::write(&hooks_path, "{ not valid json").unwrap();
        std::fs::write(&sl_path, "{ broken").unwrap();
        let broken_state = inspect_antigravity_signal_health(home, &safe_helper);
        assert_eq!(broken_state.hook_state, "invalidJson");
        assert_eq!(broken_state.statusline_state, "invalidJson");
        let broken_install = install_antigravity_signal_channels_in(home, &safe_helper, false);
        assert_eq!(broken_install.hook_outcome, "failed");
        assert_eq!(broken_install.statusline_outcome, "failed");
        assert_eq!(
            std::fs::read_to_string(&hooks_path).unwrap(),
            "{ not valid json"
        );
        assert_eq!(std::fs::read_to_string(&sl_path).unwrap(), "{ broken");

        // 6) Windows 不安全路径（含空格）自检拒绝 statusLine 安装
        let tmp_win = tempfile::tempdir().unwrap();
        let unsafe_win_helper =
            std::path::PathBuf::from("C:/Users/My Name/.tuvis/bin/tuvis-hook-listener.exe");
        let win_report =
            install_antigravity_signal_channels_in(tmp_win.path(), &unsafe_win_helper, true);
        assert_eq!(win_report.statusline_outcome, "failed");
        assert!(win_report
            .statusline_error
            .as_deref()
            .is_some_and(|e| e.contains("STATUSLINE_CMD_WIN_WHITESPACE")));
    }

    /// Windows 锁等待不得占用 Tauri 主线程：三个观察插件命令必须 async + spawn_blocking。
    #[test]
    fn opencode_observer_commands_offload_blocking_lock_work() {
        let src = include_str!("settings.rs");
        for signature in [
            concat!("pub async fn opencode_tui_observer", "_status("),
            concat!("pub async fn opencode_tui_observer", "_install("),
            concat!("pub async fn opencode_tui_observer", "_uninstall("),
        ] {
            let body = function_body(src, signature);
            assert!(
                body.contains("spawn_blocking"),
                "{signature} 必须把跨进程锁等待放进阻塞池"
            );
        }
    }

    /// 取函数体源码（按花括号配对）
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

    /// R1：mark_session_read 必须 async + spawn_blocking（补扫进阻塞池，
    /// 不冻结主线程 IPC），且不再同步跑 scan_now_blocking。
    #[test]
    fn mark_session_read_is_async_non_blocking() {
        // 签名用 concat! 拆分：include_str! 含本测试自身，整串字面量会先命中测试代码
        let signature = concat!("pub async fn mark_session", "_read(");
        let body = function_body(include_str!("settings.rs"), signature);
        assert!(
            body.contains("spawn_blocking"),
            "mark_session_read 必须 async + spawn_blocking，实际: {body}"
        );
        assert!(
            !body.contains(concat!("scan_now_", "blocking")),
            "mark_session_read 不得同步跑完整扫描"
        );
    }
}

#[tauri::command]
pub fn opencode_interaction_policy_get(
) -> crate::services::opencode_native::policy::OpenCodeInteractionPolicy {
    crate::services::opencode_native::policy::read_policy(
        &crate::remote::pairing::DeviceStore::global(),
    )
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenCodeInteractionPolicyStatus {
    policy: crate::services::opencode_native::policy::OpenCodeInteractionPolicy,
    legacy_configurable: bool,
}

#[tauri::command]
pub fn opencode_interaction_policy_status() -> OpenCodeInteractionPolicyStatus {
    OpenCodeInteractionPolicyStatus {
        policy: opencode_interaction_policy_get(),
        legacy_configurable: false,
    }
}

/// OpenCode v2.4.1 配置目录优先级（上游 `Global.config` 与 `OPENCODE_CONFIG_DIR`
/// 替换层静态核对）：显式覆盖目录**替代**默认全局根；否则 XDG 根下 `opencode/`；
/// 否则 `~/.config/opencode`。loader 随后枚举该目录的 `plugin/` 与 `plugins/`。
///
/// 覆盖仅在 Windows 启用：macOS 原生双插件（观察 + 桥接）仍按既有固定根工作，
/// 不让环境变量把观察插件与桥接配置拆到两处。
fn resolve_opencode_tui_config_dir(
    override_dir: Option<std::path::PathBuf>,
    xdg_config_home: Option<std::path::PathBuf>,
    home: Option<std::path::PathBuf>,
    honor_override: bool,
) -> Result<std::path::PathBuf, String> {
    if honor_override {
        if let Some(path) = override_dir.filter(|p| !p.as_os_str().is_empty()) {
            return Ok(path);
        }
    }
    if let Some(path) = xdg_config_home.filter(|p| !p.as_os_str().is_empty()) {
        return Ok(path.join("opencode"));
    }
    home.map(|home| home.join(".config").join("opencode"))
        .ok_or_else(|| "无法解析 OpenCode 配置目录".to_string())
}

fn opencode_tui_observer_config_dir() -> Result<std::path::PathBuf, String> {
    resolve_opencode_tui_config_dir(
        std::env::var_os("OPENCODE_CONFIG_DIR").map(std::path::PathBuf::from),
        std::env::var_os("XDG_CONFIG_HOME").map(std::path::PathBuf::from),
        dirs::home_dir(),
        cfg!(target_os = "windows"),
    )
}

#[cfg(windows)]
fn observer_load_state(
    install_root: &std::path::Path,
    installed_id: Option<&str>,
    loaded: &[(std::path::PathBuf, Option<String>)],
) -> &'static str {
    let (Some(installed_id), Ok(root)) = (installed_id, std::fs::canonicalize(install_root)) else {
        return "unobserved";
    };
    // 设置页没有目标窗口选择器。不能用任意一个匹配窗口清除另一个窗口的重开提示。
    let mut all_match = !loaded.is_empty();
    for (path, loaded_id) in loaded {
        match (std::fs::canonicalize(path), loaded_id.as_deref()) {
            (Ok(actual), _) if actual != root => return "mismatch",
            (Ok(_), Some(id)) if id != installed_id => return "mismatch",
            (Ok(_), Some(_)) => {}
            _ => all_match = false,
        }
    }
    if all_match {
        "matched"
    } else {
        "unobserved"
    }
}

/// Windows 上等待观察插件锁可能阻塞；三个命令都进阻塞池，避免卡住 Tauri 主线程。
#[tauri::command]
pub async fn opencode_tui_observer_status() -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(|| {
        use crate::monitor::opencode_tui_observer_install as installer;
        let root = opencode_tui_observer_config_dir()?;
        #[cfg(windows)]
        {
            let (status, installed_id) = installer::windows_status_at(&root)?;
            let loaded = crate::monitor::opencode_observation::loaded_observers();
            let load_state = observer_load_state(&root, installed_id.as_deref(), &loaded);
            Ok(serde_json::json!({
                "status": status,
                "installRoot": root.to_string_lossy(),
                "loadedRoots": loaded.iter().map(|(path, _)| path.to_string_lossy()).collect::<Vec<_>>(),
                "loadState": load_state,
            }))
        }
        #[cfg(not(windows))]
        serde_json::to_value(installer::status_at(&root, installer::PLUGIN)?).map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| format!("observer status task failed: {error}"))?
}

#[tauri::command]
pub async fn opencode_tui_observer_install(
) -> Result<crate::monitor::opencode_tui_observer_install::InstallStatus, String> {
    tauri::async_runtime::spawn_blocking(|| {
        use crate::monitor::opencode_tui_observer_install as installer;
        #[cfg(windows)]
        let plugin = installer::windows_plugin_asset().1.as_bytes();
        #[cfg(not(windows))]
        let plugin = installer::PLUGIN;
        installer::install_at(&opencode_tui_observer_config_dir()?, plugin)
    })
    .await
    .map_err(|error| format!("observer install task failed: {error}"))?
}

#[tauri::command]
pub async fn opencode_tui_observer_uninstall(
) -> Result<crate::monitor::opencode_tui_observer_install::InstallStatus, String> {
    tauri::async_runtime::spawn_blocking(|| {
        crate::monitor::opencode_tui_observer_install::uninstall_at(
            &opencode_tui_observer_config_dir()?,
        )
    })
    .await
    .map_err(|error| format!("observer uninstall task failed: {error}"))?
}

#[tauri::command]
pub async fn opencode_bridge_status() -> crate::remote::OpenCodeBridgeView {
    crate::remote::opencode_bridge_view().await
}

#[tauri::command]
pub async fn opencode_bridge_install() -> Result<crate::remote::OpenCodeBridgeView, String> {
    crate::remote::opencode_bridge_install().await
}

#[tauri::command]
pub async fn opencode_bridge_uninstall() -> Result<crate::remote::OpenCodeBridgeView, String> {
    crate::remote::opencode_bridge_uninstall().await
}

#[tauri::command]
pub async fn opencode_bridge_reload() -> Result<crate::remote::OpenCodeBridgeView, String> {
    crate::remote::opencode_bridge_reload().await
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenCodeRemoteStatus {
    enabled: bool,
    observer: Option<serde_json::Value>,
    bridge: crate::remote::OpenCodeBridgeView,
    issues: Vec<String>,
}

static OPENCODE_REMOTE_SETTINGS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

impl OpenCodeRemoteStatus {
    fn observer_status(&self) -> Option<&str> {
        let observer = self.observer.as_ref()?;
        observer
            .as_str()
            .or_else(|| observer.get("status")?.as_str())
    }
}

async fn inspect_opencode_remote(issues: Vec<String>) -> OpenCodeRemoteStatus {
    let store = crate::remote::pairing::DeviceStore::global();
    let observer = opencode_tui_observer_status().await;
    let mut view = OpenCodeRemoteStatus {
        enabled: crate::services::opencode_native::policy::remote_enabled(&store),
        observer: observer.as_ref().ok().cloned(),
        bridge: crate::remote::opencode_bridge_view().await,
        issues,
    };
    if let Err(error) = observer {
        view.issues.push(error);
    }
    view
}

async fn read_opencode_remote() -> Result<OpenCodeRemoteStatus, String> {
    use crate::services::opencode_native::policy;
    let store = crate::remote::pairing::DeviceStore::global();
    let mut view = inspect_opencode_remote(Vec::new()).await;
    if policy::remote_enabled_setting(&store)
        .map_err(|error| error.to_string())?
        .is_none()
    {
        // 一次性延续旧卡明确开启的状态，不以仅发现桥文件赋予权限。
        // 读取失败时不固化迁移结果，下次重试仍可判断原状态。
        if let Some(observer) = view.observer_status().filter(|_| {
            !view.bridge.bridge_management_supported || !view.bridge.install.is_unreadable()
        }) {
            let previously_on = matches!(observer, "current" | "outdated")
                && (!view.bridge.native_platform_supported
                    || view.bridge.install.is_managed_registration());
            view.enabled = previously_on;
            save_opencode_remote(view.enabled)?;
        }
    }
    Ok(view)
}

/// 启动只读检查磁盘插件；不加载、安装或修复资产，不需要打开设置页。
pub(crate) async fn inspect_opencode_remote_on_launch() {
    use crate::services::opencode_native::policy;
    let store = crate::remote::pairing::DeviceStore::global();
    if matches!(policy::remote_enabled_setting(&store), Ok(Some(false))) {
        return;
    }
    match opencode_remote_status().await {
        Ok(view)
            if view.enabled
                && (view.observer_status() != Some("current")
                    || (view.bridge.bridge_management_supported
                        && !view.bridge.install.is_current())) =>
        {
            log::info!("OpenCode 远程控制启动检查发现插件未就绪，可在设置中修复");
        }
        Err(error) => log::warn!("OpenCode 远程控制启动检查失败: {error}"),
        _ => {}
    }
}

#[tauri::command]
pub async fn opencode_remote_status() -> Result<OpenCodeRemoteStatus, String> {
    let _guard = OPENCODE_REMOTE_SETTINGS.lock().await;
    read_opencode_remote().await
}

async fn install_missing_opencode_plugins(view: &OpenCodeRemoteStatus) -> Vec<String> {
    let mut issues = Vec::new();
    if view
        .observer_status()
        .is_some_and(|status| status != "current")
    {
        if let Err(error) = opencode_tui_observer_install().await {
            issues.push(error);
        }
    }
    if view.bridge.bridge_management_supported && !view.bridge.install.is_current() {
        if let Err(error) = crate::remote::opencode_bridge_install().await {
            issues.push(error);
        }
    }
    issues
}

fn save_opencode_remote(enabled: bool) -> Result<(), String> {
    let state = crate::remote::native_state();
    crate::services::opencode_native::policy::set_remote_enabled(&state.store, enabled)
        .map_err(|error| error.to_string())?;
    if enabled {
        crate::remote::resume_opencode_outbox(state);
    } else {
        // 只撤销新的派发，不拆 Windows 原动作核对仍需使用的桥。
        state.opencode_native.stop_outbox();
    }
    Ok(())
}

#[tauri::command]
pub async fn opencode_remote_set_enabled(enabled: bool) -> Result<OpenCodeRemoteStatus, String> {
    let _guard = OPENCODE_REMOTE_SETTINGS.lock().await;
    if !enabled {
        save_opencode_remote(false)?;
        return Ok(inspect_opencode_remote(Vec::new()).await);
    }
    let view = read_opencode_remote().await?;
    let clean = view.observer_status() == Some("absent")
        && (!view.bridge.bridge_management_supported || view.bridge.install.is_missing());
    // 中断安装也保留用户已开启的意图，下次启动只检查并提供修复。
    save_opencode_remote(true)?;
    let issues = if !view.enabled && clean {
        install_missing_opencode_plugins(&view).await
    } else {
        Vec::new()
    };
    Ok(inspect_opencode_remote(issues).await)
}

#[tauri::command]
pub async fn opencode_remote_repair_plugins() -> Result<OpenCodeRemoteStatus, String> {
    let _guard = OPENCODE_REMOTE_SETTINGS.lock().await;
    let view = read_opencode_remote().await?;
    if !view.enabled {
        return Ok(view);
    }
    let issues = install_missing_opencode_plugins(&view).await;
    Ok(inspect_opencode_remote(issues).await)
}

#[tauri::command]
pub async fn opencode_remote_uninstall_plugins() -> Result<OpenCodeRemoteStatus, String> {
    let _guard = OPENCODE_REMOTE_SETTINGS.lock().await;
    save_opencode_remote(false)?;
    let mut issues = Vec::new();
    if let Err(error) = opencode_tui_observer_uninstall().await {
        issues.push(error);
    }
    if cfg!(any(windows, target_os = "macos")) {
        if let Err(error) = crate::remote::opencode_bridge_uninstall().await {
            issues.push(error);
        }
    }
    Ok(inspect_opencode_remote(issues).await)
}

#[tauri::command]
pub fn opencode_interaction_policy_set(
    app: tauri::AppHandle,
    policy: crate::services::opencode_native::policy::OpenCodeInteractionPolicy,
) -> Result<(), String> {
    crate::services::opencode_native::policy::write_policy(
        &crate::remote::pairing::DeviceStore::global(),
        policy,
    )
    .map_err(|error| error.message)?;
    let _ = app.emit("opencode-interaction-policy-changed", policy);
    Ok(())
}

#[cfg(all(test, windows))]
mod observer_load_state_tests {
    use super::observer_load_state;
    use std::path::PathBuf;

    /// 在临时根下建真实目录并回传路径；helper 内部走 canonicalize，路径必须存在。
    fn real_dir(root: &std::path::Path, name: &str) -> PathBuf {
        let path = root.join(name);
        std::fs::create_dir(&path).expect("创建临时观察根");
        path
    }

    #[test]
    fn observer_same_root_with_old_id_reports_mismatch() {
        let tmp = tempfile::tempdir().expect("临时目录");
        let root = real_dir(tmp.path(), "config");
        let loaded = vec![(root.clone(), Some("old-id".to_string()))];

        assert_eq!(
            observer_load_state(&root, Some("new-id"), &loaded),
            "mismatch"
        );
    }

    #[test]
    fn observer_matching_window_does_not_clear_old_window_mismatch() {
        let tmp = tempfile::tempdir().expect("临时目录");
        let root = real_dir(tmp.path(), "config");
        let loaded = vec![
            (root.clone(), Some("new-id".to_string())),
            (root.clone(), Some("old-id".to_string())),
        ];

        assert_eq!(
            observer_load_state(&root, Some("new-id"), &loaded),
            "mismatch"
        );
    }

    #[test]
    fn observer_other_root_window_reports_mismatch_even_with_current_id() {
        let tmp = tempfile::tempdir().expect("临时目录");
        let root = real_dir(tmp.path(), "config");
        let other_root = real_dir(tmp.path(), "other-config");
        let loaded = vec![(other_root, Some("new-id".to_string()))];

        assert_eq!(
            observer_load_state(&root, Some("new-id"), &loaded),
            "mismatch"
        );
    }

    #[test]
    fn observer_legacy_window_without_id_reports_unobserved() {
        let tmp = tempfile::tempdir().expect("临时目录");
        let root = real_dir(tmp.path(), "config");
        let loaded = vec![(root.clone(), None)];

        assert_eq!(
            observer_load_state(&root, Some("new-id"), &loaded),
            "unobserved"
        );
    }

    #[test]
    fn observer_no_loaded_window_reports_unobserved() {
        let tmp = tempfile::tempdir().expect("临时目录");
        let root = real_dir(tmp.path(), "config");

        assert_eq!(
            observer_load_state(&root, Some("new-id"), &[]),
            "unobserved"
        );
    }

    #[test]
    fn observer_same_root_with_current_id_reports_matched() {
        let tmp = tempfile::tempdir().expect("临时目录");
        let root = real_dir(tmp.path(), "config");
        let loaded = vec![(root.clone(), Some("new-id".to_string()))];

        assert_eq!(
            observer_load_state(&root, Some("new-id"), &loaded),
            "matched"
        );
    }

    #[test]
    fn observer_missing_installed_id_reports_unobserved() {
        let tmp = tempfile::tempdir().expect("临时目录");
        let root = real_dir(tmp.path(), "config");
        let loaded = vec![(root.clone(), Some("new-id".to_string()))];

        assert_eq!(observer_load_state(&root, None, &loaded), "unobserved");
    }
}
