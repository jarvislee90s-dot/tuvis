//! 端到端真实提供方验证器（**只在明确授权的单次试发中使用**）。
//!
//! 用法：
//!   tuvis-ax-e2e <pid> <row-id> <thread-id> <project-group> <title-hash> \
//!                <workspace-cwd> <project-label-hash> <view-generation> <text>
//!
//! 它做四件事：
//! 1. 只读采样当前视图帧（`ProbeReport`），核证目标会话**已是当前会话**。
//! 2. 装配 `MacAxProvider`，登记会话行 → 线程 → rollout 的映射。
//! 3. 调 `send_once` 走完整状态机（空稿核证 → 填字 → 采纳 → 复核 → 单次提交 → 只读确认）。
//! 4. 打印分档结果（`NotTouched` / `TouchedNotSubmitted` / `MaybeSubmitted` / `Submitted`）。
//!
//! 拒绝任何不满足前置条件的情形：目标不是当前会话、宿主身份为零、composer 不唯一等。

use multi_agents_manager_lib::services::codex_desktop_ax_sender::{
    send_once, InMemoryJournal, SendBudget, SendRequest, TargetKey,
};
use multi_agents_manager_lib::services::codex_desktop_window::{
    approved_target_for, evaluate_frame_text, lookup_thread_by_title, resolve_current_target,
    HostIdentity, IndexLookup, ProbeReport, TargetBinding,
};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 10 {
        eprintln!(
            "usage: tuvis-ax-e2e <pid> <row-id> <thread-id> <project-group> <title-hash> \
             <workspace-cwd> <project-label-hash> <view-generation> <text>"
        );
        std::process::exit(64);
    }
    let pid: u32 = args[1].parse().unwrap_or(0);
    let row_id = &args[2];
    let thread_id = &args[3];
    let project_group = &args[4];
    let title_hash = &args[5];
    let workspace = &args[6];
    let project_label_hash = &args[7];
    let view_generation: u64 = args[8].parse().unwrap_or(0);
    let text = &args[9];

    if pid == 0 || text.is_empty() || view_generation == 0 {
        println!("ERR=bad_args");
        std::process::exit(64);
    }

    // ── 1. 宿主身份：从 env 独立注入（不取自被观测帧） ──
    let host = match (
        std::env::var("AX_APPROVED_HOST_PID")
            .ok()
            .and_then(|v| v.parse::<u32>().ok()),
        std::env::var("AX_APPROVED_HOST_GEN")
            .ok()
            .and_then(|v| v.parse::<u64>().ok()),
        std::env::var("AX_APPROVED_HOST_SESSION")
            .ok()
            .and_then(|v| v.parse::<u64>().ok()),
    ) {
        (Some(p), Some(g), Some(s)) => HostIdentity {
            pid: p,
            launch_generation: g,
            login_session: s,
        },
        _ => {
            println!("ERR=missing_host_env");
            std::process::exit(64);
        }
    };
    if host.pid != pid {
        println!("ERR=host_pid_mismatch");
        std::process::exit(64);
    }

    // ── 2. 只读帧：用真实 AX 采样，核证"目标已是当前会话" ──
    // **自己采样**：验证 Rust 采样器（不再依赖外部帧文件）。
    let sample = match multi_agents_manager_lib::services::codex_desktop_ax_sample::sample_sidebar(
        pid,
        host.launch_generation,
        host.login_session,
    ) {
        Some(s) => s,
        None => {
            println!("ERR=sample_failed");
            std::process::exit(2)
        }
    };
    println!("SAMPLED_ROWS={}", sample.rows.len());
    println!("SAMPLED_FULL={}", sample.completeness_full);
    let frame = sample.frame_text();
    if std::env::var("AX_DUMP_FRAME").is_ok() {
        println!("---FRAME---");
        print!("{frame}");
        println!("---END---");
    }
    let report: ProbeReport = match evaluate_frame_text(&frame, view_generation) {
        Ok(r) => r,
        Err(e) => {
            println!("PARSE=error REASON={e}");
            std::process::exit(2)
        }
    };
    let Some(approved) = approved_target_for(
        &host,
        report.rows.len(),
        report.counts.rows_enumerated,
        thread_id,
        workspace,
        title_hash,
        project_label_hash,
        view_generation,
    ) else {
        println!("BINDING=ApprovedTargetIncomplete");
        std::process::exit(2);
    };
    let binding = resolve_current_target(&report, &approved, |h| {
        lookup_thread_by_title(workspace, h)
            .unwrap_or(multi_agents_manager_lib::services::codex_desktop_window::IndexLookup::None)
    });
    println!("BINDING={binding:?}");
    if binding != TargetBinding::Matched {
        println!("REFUSED=target_not_current");
        std::process::exit(3);
    }

    // ── 3. 装配真实提供方 ──
    let Some(mut provider) =
        multi_agents_manager_lib::services::codex_desktop_ax_macos::MacAxProvider::new(
            pid,
            host.clone(),
        )
    else {
        println!("ERR=provider_init (no accessibility trust?)");
        std::process::exit(4);
    };
    let rollout = match std::env::var("AX_ROLLOUT_PATH") {
        Ok(p) => std::path::PathBuf::from(p),
        Err(_) => {
            println!("ERR=need_AX_ROLLOUT_PATH");
            std::process::exit(64)
        }
    };
    provider.bind_thread(row_id, thread_id, rollout);

    // ── 4. 走完整状态机 ──
    let key = TargetKey {
        device_id: "local-e2e".to_string(),
        host: host.clone(),
        session_row_id: row_id.clone(),
        project_group: project_group.clone(),
        view_generation,
        binding_generation: 1,
        thread_id: thread_id.clone(),
        title_hash: title_hash.clone(),
        workspace_key: workspace.clone(),
        project_label_hash: project_label_hash.clone(),
    };
    let mut journal = InMemoryJournal::default();
    let mut report_for = || Some(report.clone());
    let request = SendRequest {
        action_id: "e2e-1",
        key: &key,
        text,
    };
    let result = send_once(
        &provider,
        &mut journal,
        &request,
        SendBudget {
            adopt_polls: 12,
            adopt_poll_interval_ms: 120,
            verify_polls: 16,
            verify_poll_interval_ms: 250,
        },
        &mut report_for,
        &|h: &str| lookup_thread_by_title(workspace, h).unwrap_or(IndexLookup::None),
    );

    println!("OUTCOME={:?}", result.outcome);
    println!("PHASE={:?}", result.phase);
    println!("REFUSAL={:?}", result.refusal);
}
