//! 共享服务健康检查（R5 Task 02）。
//!
//! 与写入资格严格解析分开：本模块保留“为什么不可用”的诊断结论（未启动/启动中/
//! 旧程序/不可信/认证失败/暂时不可达），严格 `peer::resolve` 仍用于派发前资格。
use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ServiceDiagnosis {
    NotStarted,
    Starting,
    Healthy,
    Changed,
    ProgramStale,
    Untrusted,
    AuthTimeout,
    AuthRejected,
    Unreachable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WindowObservation {
    Unknown,
    #[cfg(any(
        test,
        all(
            feature = "agy-r6-harness",
            debug_assertions,
            any(target_os = "macos", windows)
        )
    ))]
    NoConfig,
    OldWindow,
    Connecting,
    ObserverMissing,
    Connected,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AuthProbe {
    Ok,
    Timeout,
    Rejected,
    Unavailable,
}

/// 官方只读检查（`agy server status`）的结果类别。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ServiceProbe {
    /// 正常返回了服务公告。
    Running,
    /// 两次已核验的官方服务身份不同。
    Changed,
    /// 官方明确报告无活动共享服务。
    Inactive,
    /// 服务进程已存在但仍在初始化（或公告暂未可读）。
    Starting,
    /// 冷启动/短暂不可达（超时、连接拒绝、读取失败）。
    Unreachable,
    /// 检查命令报告认证超时。
    AuthTimeout,
    /// 检查命令报告明确认证拒绝。
    AuthRejected,
    /// 公告或安装程序身份本身不合格（无法核实）。
    Malformed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Announcement {
    pub version: String,
    pub executable: String,
    pub pid: u32,
    pub status: String,
    pub mode: String,
}

/// 隔离样本输入：只包含观察事实，不要求真实进程或用户业务会话在场。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Observation {
    pub announcement: Option<Announcement>,
    pub installed_version: Option<String>,
    pub installed_path: Option<String>,
    pub service_pid: Option<u32>,
    pub service_born: Option<u64>,
    pub service_exe: Option<String>,
    pub service_exe_matches_installed: Option<bool>,
    pub client_connected: Option<bool>,
    pub auth_probe: AuthProbe,
    pub service_probe: ServiceProbe,
    pub window: WindowObservation,
    pub registered_actions: Option<u32>,
    pub authorization_enabled: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Diagnosis {
    pub service: ServiceDiagnosis,
    /// 仅表示该窗口自身是否已连接共享服务；独立健康检查没有窗口时为 Unknown 且恒 false。
    pub connected: bool,
    pub window: WindowObservation,
    /// `None` 表示未采集动作账本，不能把未知当成 0。
    pub send_actions: Option<u32>,
    pub authorization_enabled: bool,
}

/// 纯分类：窗口状态与服务健康分别计算，任一侧失败不影响另一侧。
pub(crate) fn diagnose(obs: &Observation) -> Diagnosis {
    diagnose_mapped(obs, false)
}

/// 只有平台层独立验签并核实了实际旧映像，才允许按异版服务继续检查。
pub(crate) fn diagnose_mapped(obs: &Observation, previous_image_verified: bool) -> Diagnosis {
    let service = classify_service(obs, previous_image_verified);
    let connected = matches!(service, ServiceDiagnosis::Healthy)
        && obs.window == WindowObservation::Connected
        && obs.client_connected == Some(true);
    Diagnosis {
        service,
        connected,
        window: obs.window,
        send_actions: obs.registered_actions,
        authorization_enabled: obs.authorization_enabled,
    }
}

fn classify_service(obs: &Observation, previous_image_verified: bool) -> ServiceDiagnosis {
    use ServiceDiagnosis as S;
    let Some(ann) = obs.announcement.as_ref() else {
        return match obs.service_probe {
            ServiceProbe::Changed => S::Changed,
            ServiceProbe::Inactive => S::NotStarted,
            ServiceProbe::Starting => S::Starting,
            ServiceProbe::Unreachable => S::Unreachable,
            ServiceProbe::AuthTimeout => S::AuthTimeout,
            ServiceProbe::AuthRejected => S::AuthRejected,
            ServiceProbe::Malformed => S::Untrusted,
            // 探针说正常返回但没有任何公告：服务进程在则为启动中，否则无法核实。
            ServiceProbe::Running => {
                if obs.service_pid.is_some_and(|p| p > 0) {
                    S::Starting
                } else {
                    S::Untrusted
                }
            }
        };
    };
    if ann.status == "starting" {
        return S::Starting;
    }
    let shape_ok = ann.status == "running"
        && ann.mode == "local"
        && ann.pid > 0
        && !ann.version.is_empty()
        && !ann.executable.is_empty();
    if !shape_ok {
        return S::Untrusted;
    }
    let pid_match = obs.service_pid == Some(ann.pid);
    let born_ok = obs.service_born.unwrap_or(0) > 0;
    let exe_observed = obs.service_exe.is_some() && obs.service_exe_matches_installed.is_some();
    if !pid_match || !born_ok || !exe_observed {
        return S::Untrusted;
    }
    let exe_matches = obs.service_exe_matches_installed == Some(true)
        && obs
            .service_exe
            .as_deref()
            .zip(obs.installed_path.as_deref())
            .is_some_and(|(e, p)| e == p);
    let advertised_install = obs.installed_path.as_deref().is_some_and(|p| {
        #[cfg(windows)]
        return crate::services::antigravity_control::peer::same_executable(
            std::path::Path::new(p),
            &ann.executable,
        );
        #[cfg(not(windows))]
        return p == ann.executable;
    });
    if exe_matches && !advertised_install {
        return S::Untrusted;
    }
    let previous_verified = previous_image_verified
        && advertised_install
        && obs.service_exe_matches_installed == Some(false)
        && obs
            .service_exe
            .as_deref()
            .zip(obs.installed_path.as_deref())
            .is_some_and(|(e, p)| {
                crate::services::antigravity_quota::previous_candidate(
                    std::path::Path::new(p),
                    std::path::Path::new(e),
                )
            });
    let path_differs = !exe_matches
        && (obs.service_exe_matches_installed == Some(false)
            || obs
                .service_exe
                .as_deref()
                .is_some_and(|e| obs.installed_path.as_deref() != Some(e))
            || obs.installed_path.as_deref() != Some(ann.executable.as_str()));
    let version_differs = obs.installed_version.as_deref() != Some(ann.version.as_str());
    if (path_differs || version_differs) && !(previous_verified && version_differs) {
        let installed = obs
            .installed_version
            .as_deref()
            .and_then(|v| semver::Version::parse(v).ok());
        let announced = semver::Version::parse(&ann.version).ok();
        // 已识别的官方旧程序：公告与进程/文件均在场且版本低于当前安装或可执行文件不同。
        if let (Some(installed), Some(announced)) = (installed, announced) {
            if announced < installed || (path_differs && announced <= installed) {
                return S::ProgramStale;
            }
        }
        if path_differs && obs.service_exe.is_some() {
            return S::ProgramStale;
        }
        return S::Untrusted;
    }
    // 身份一致后，探针/认证结果决定是否健康。
    match obs.service_probe {
        ServiceProbe::AuthTimeout => S::AuthTimeout,
        ServiceProbe::AuthRejected => S::AuthRejected,
        ServiceProbe::Unreachable => S::Unreachable,
        ServiceProbe::Starting => S::Starting,
        ServiceProbe::Changed => S::Changed,
        ServiceProbe::Inactive => S::Untrusted,
        ServiceProbe::Malformed => S::Untrusted,
        ServiceProbe::Running => match obs.auth_probe {
            AuthProbe::Timeout => S::AuthTimeout,
            AuthProbe::Rejected => S::AuthRejected,
            AuthProbe::Ok | AuthProbe::Unavailable => S::Healthy,
        },
    }
}

// ---- R5 Task 03：共享服务换代恢复规划 ----

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub(crate) struct RecoveryContext {
    pub active_turns: Option<u32>,
    pub other_connected_clients: Option<u32>,
    pub pending_or_unknown_actions: u32,
    pub window_rejoined: bool,
    pub old_frame_only: bool,
    /// 官方安全恢复方式是否已被当前版本证据核实（未核实不得提供/执行停止操作）。
    pub safe_official_recovery_verified: bool,
    pub generation_changed: bool,
    pub pending_unknown: bool,
    pub previous_service: Option<(u32, u64)>,
    pub current_service: Option<(u32, u64)>,
}

/// 稳定机器码（与 serde snake_case 一致），用于跨前后端与日志。
pub(crate) fn service_state_code(s: ServiceDiagnosis) -> &'static str {
    match s {
        ServiceDiagnosis::NotStarted => "not_started",
        ServiceDiagnosis::Starting => "starting",
        ServiceDiagnosis::Healthy => "healthy",
        ServiceDiagnosis::Changed => "service_changed",
        ServiceDiagnosis::ProgramStale => "program_stale",
        ServiceDiagnosis::Untrusted => "untrusted",
        ServiceDiagnosis::AuthTimeout => "auth_timeout",
        ServiceDiagnosis::AuthRejected => "auth_rejected",
        ServiceDiagnosis::Unreachable => "unreachable",
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceImpact {
    pub active_turns: Option<u32>,
    pub other_connected_clients: Option<u32>,
    pub pending_actions: Option<u32>,
    pub official_help_verified: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ServiceRecoveryStatus {
    #[serde(flatten)]
    pub impact: ServiceImpact,
    pub service_state: &'static str,
    pub recovery_prompt: &'static str,
    pub needs_recovery: bool,
    pub safe_stop_available: bool,
    pub can_resume_send: bool,
    pub reopen_window: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RecoveryPlan {
    /// 稳定机器码（如 stale_restart_required），前端做 i18n 映射，后端不拼接用户文案。
    pub prompt: &'static str,
    pub needs_recovery: bool,
    pub invalidates_service_identity: bool,
    pub user_action_required: bool,
    pub safe_stop_available: bool,
    pub can_resume_send: bool,
    pub reopen_window: bool,
}

/// 换代恢复计划（纯函数）：只给提示/资格，不自动结束任何进程或迁移会话。
pub(crate) fn plan_recovery(
    obs: &Observation,
    d: &Diagnosis,
    ctx: &RecoveryContext,
) -> RecoveryPlan {
    use ServiceDiagnosis as S;
    let service_changed = match (ctx.previous_service, ctx.current_service) {
        (Some(a), Some(b)) => a != b,
        (Some(_), None) => true,
        _ => false,
    };
    let mut plan = RecoveryPlan {
        prompt: "none",
        needs_recovery: false,
        invalidates_service_identity: service_changed || ctx.generation_changed,
        user_action_required: false,
        safe_stop_available: false,
        can_resume_send: false,
        reopen_window: false,
    };
    let active = ctx.active_turns.is_some_and(|v| v > 0);
    let other_clients = ctx.other_connected_clients.is_some_and(|v| v > 0);
    let pending = ctx.pending_or_unknown_actions > 0;
    match d.service {
        S::ProgramStale => {
            plan.invalidates_service_identity = true;
            plan.needs_recovery = true;
            plan.user_action_required = true;
            plan.prompt = if active {
                "stale_active_turns"
            } else if other_clients {
                "stale_other_clients"
            } else if pending {
                "stale_pending_actions"
            } else {
                "stale_restart_required"
            };
            plan.safe_stop_available = ctx.safe_official_recovery_verified
                && ctx.active_turns == Some(0)
                && ctx.other_connected_clients == Some(0)
                && !pending
                && !ctx.pending_unknown;
        }
        S::Changed => {
            plan.invalidates_service_identity = true;
            plan.prompt = "old_frame_wait";
        }
        S::Healthy => {
            if ctx.old_frame_only {
                // 原窗口重连但仍持旧帧：不提前恢复发送，等待新服务代际后的有效帧。
                plan.prompt = "old_frame_wait";
                plan.user_action_required = true;
            } else if d.connected
                && ctx.window_rejoined
                && obs.window == WindowObservation::Connected
            {
                plan.can_resume_send = !pending && !ctx.pending_unknown;
            } else if (obs.window == WindowObservation::Connected
                && obs.client_connected == Some(false))
                || obs.window == WindowObservation::OldWindow
            {
                plan.prompt = "reopen_window";
                plan.reopen_window = true;
                plan.user_action_required = true;
            }
        }
        S::NotStarted => {
            // 旧服务已经退出：不要求用户处理旧进程，重新检查即可发现新服务。
            plan.prompt = "rediscover_service";
            plan.needs_recovery = false;
        }
        S::Starting => {
            plan.prompt = "service_starting";
        }
        S::Unreachable => {
            plan.prompt = "service_unreachable";
            plan.user_action_required = true;
        }
        S::AuthTimeout => {
            plan.prompt = "auth_timeout";
            plan.user_action_required = true;
        }
        S::AuthRejected => {
            plan.prompt = "auth_rejected";
            plan.user_action_required = true;
        }
        S::Untrusted => {
            plan.prompt = "service_untrusted";
            plan.user_action_required = true;
        }
    }
    plan
}
