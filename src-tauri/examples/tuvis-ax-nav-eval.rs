//! 离线导航评估器：把真实 AX 帧喂给 `prove_target_row`，验证阶段二的行证明。
//!
//! 用法（只读）：
//!   tuvis-ax-nav-eval <frame-file> <target-row-id> <target-thread-id> \
//!                     <workspace-cwd> <target-title-hash> <project-label-hash> \
//!                     <approved-generation> <observed-generation>
//!
//! 只做纯计算：不读 App、不点击、不写文件。宿主证据由环境变量独立注入。

use multi_agents_manager_lib::services::codex_desktop_window::{
    approved_target_for, evaluate_frame_text, prove_target_row, HostIdentity, TargetRowProof,
    TargetRowRefusal,
};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 9 {
        eprintln!(
            "usage: tuvis-ax-nav-eval <frame-file> <target-row-id> <thread-id> <workspace-cwd> \
             <title-hash> <project-label-hash> <approved-gen> <observed-gen>"
        );
        std::process::exit(64);
    }
    let frame = match std::fs::read_to_string(&args[1]) {
        Ok(s) => s,
        Err(_) => {
            eprintln!("ERR=read_frame");
            std::process::exit(2)
        }
    };
    let target_row_id = args[2].trim();
    let thread_id = args[3].trim();
    let workspace = args[4].trim();
    let title_hash = args[5].trim();
    let project_label_hash = args[6].trim();
    let approved_gen: u64 = args[7].trim().parse().unwrap_or(0);
    let observed_gen: u64 = args[8].trim().parse().unwrap_or(0);

    let report = match evaluate_frame_text(&frame, observed_gen) {
        Ok(r) => r,
        Err(e) => {
            println!("PARSE=error");
            println!("REASON={e}");
            println!("ROW_PROOF=FrameUntrusted");
            return;
        }
    };
    println!("PARSE=ok");
    println!("ROWS={}", report.rows.len());
    println!(
        "CURRENT_ROWS={}",
        report.rows.iter().filter(|r| r.aria_current).count()
    );

    let approved_host = match (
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
        (Some(pid), Some(gen), Some(session)) => HostIdentity {
            pid,
            launch_generation: gen,
            login_session: session,
        },
        _ => {
            println!("ROW_PROOF=HostMissing");
            return;
        }
    };
    let Some(approved) = approved_target_for(
        &approved_host,
        report.rows.len(),
        report.counts.rows_enumerated,
        thread_id,
        workspace,
        title_hash,
        project_label_hash,
        approved_gen,
    ) else {
        println!("ROW_PROOF=ApprovedTargetIncomplete");
        return;
    };

    match prove_target_row(&report, &approved, target_row_id) {
        TargetRowProof::Navigable {
            row_identity,
            project_group,
        } => {
            println!("ROW_PROOF=Navigable");
            println!("PRESS_ADDRESS={row_identity}/{project_group}");
        }
        TargetRowProof::AlreadyCurrent => println!("ROW_PROOF=AlreadyCurrent"),
        TargetRowProof::NotNavigable(r) => {
            println!("ROW_PROOF=NotNavigable");
            println!("REASON={}", refusal_name(r));
        }
    }
}

fn refusal_name(r: TargetRowRefusal) -> &'static str {
    match r {
        TargetRowRefusal::RowAbsent => "RowAbsent",
        TargetRowRefusal::RowAmbiguous => "RowAmbiguous",
        TargetRowRefusal::GroupUnproven => "GroupUnproven",
        TargetRowRefusal::FrameUntrusted => "FrameUntrusted",
        TargetRowRefusal::RowIdentityMissing => "RowIdentityMissing",
    }
}
