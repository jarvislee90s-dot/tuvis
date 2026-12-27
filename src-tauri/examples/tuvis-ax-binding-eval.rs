//! 离线评估器：把 AX 探针的脱敏输出喂给判定内核，并查本地索引核证线程身份。
//!
//! 用法（只读）：
//!   tuvis-ax-binding-eval <frame-file> <approved-thread-id> <workspace-cwd> <approved-title-hash> <project-label-hash> <approved-generation> <observed-generation>
//!
//! 只读 SQLite（`file:...?mode=ro`），不写 App、不写线程、不改草稿、不发送。
use multi_agents_manager_lib::services::codex_desktop_window::{
    approved_target_for, evaluate_frame_text, HostIdentity, IndexLookup, ProbeReport, TargetBinding,
};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 8 {
        eprintln!(
            "usage: tuvis-ax-binding-eval <frame-file> <thread-id> <workspace-cwd> \
             <approved-title-hash> <project-label-hash> <approved-generation> <observed-generation>"
        );
        std::process::exit(64);
    }
    let frame = match std::fs::read_to_string(&args[1]) {
        Ok(s) => s,
        Err(_e) => {
            eprintln!("ERR=read_frame");
            std::process::exit(2)
        }
    };
    let thread_id = args[2].trim();
    let workspace = args[3].trim();
    // 批准标题哈希必须来自独立批准记录，不能从被观测帧反取。
    let approved_title_hash = args[4].trim();
    // AX 侧的项目组标签哈希（证明"当前行属于哪个项目"），由探针从侧栏结构读出。
    let project_label_hash = args[5].trim();
    let approved_gen: u64 = match args[6].trim().parse() {
        Ok(v) => v,
        Err(_) => {
            eprintln!("ERR=bad_approved_generation");
            std::process::exit(2)
        }
    };
    // 观察代际由产生该帧的调用方独立记录，不能与批准值共用同一个参数。
    let observed_gen: u64 = match args[7].trim().parse() {
        Ok(v) => v,
        Err(_) => {
            eprintln!("ERR=bad_observed_generation");
            std::process::exit(2)
        }
    };

    let report: ProbeReport = match evaluate_frame_text(&frame, observed_gen) {
        Ok(r) => r,
        Err(e) => {
            println!("PARSE=error");
            println!("REASON={e}");
            println!("BINDING=Unverifiable");
            return;
        }
    };
    // 批准宿主必须**独立于被观测帧**。这里从命令行取（批准时由调用方通过
    // `ps -p <pid> -o lstart=` 取得并落盘的快照），绝不从 `report.host` 反取——
    // 否则 trusted() 的宿主比对恒真，等于自证。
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
            println!("PARSE=ok");
            println!("BINDING=Unverifiable");
            println!("REASON=approved_host_missing");
            return;
        }
    };
    let Some(approved) = approved_target_for(
        &approved_host,
        report.rows.len(),
        report.counts.rows_enumerated,
        thread_id,
        workspace,
        approved_title_hash,
        project_label_hash,
        approved_gen,
    ) else {
        println!("PARSE=ok");
        println!("BINDING=Unverifiable");
        println!("REASON=approved_target_incomplete");
        return;
    };

    // 三态：未查询 / 查询成功 / 查询失败。首页帧在到达索引前就返回，不能报成功。
    let index_queried = std::cell::Cell::new(false);
    let index_failed = std::cell::Cell::new(false);
    let lookup = |hash: &str| -> IndexLookup {
        match multi_agents_manager_lib::services::codex_desktop_window::lookup_thread_by_title(
            workspace, hash,
        ) {
            Ok(v) => {
                index_queried.set(true);
                v
            }
            Err(code) => {
                index_queried.set(true);
                index_failed.set(true);
                eprintln!("INDEX_ERROR={code}");
                IndexLookup::None
            }
        }
    };
    let binding = multi_agents_manager_lib::services::codex_desktop_window::resolve_current_target(
        &report, &approved, lookup,
    );

    println!("PARSE=ok");
    println!("WINDOW_TITLE_HASH={}", report.window_title_hash);
    println!("ROWS={}", report.rows.len());
    println!("ROWS_DECLARED={}", report.counts.rows_enumerated);
    println!(
        "CURRENT_ROWS={}",
        report.rows.iter().filter(|r| r.aria_current).count()
    );
    println!("SELF_CONSISTENT={}", report.internally_consistent());
    println!(
        "INDEX_STATE={}",
        if !index_queried.get() {
            "not_queried"
        } else if index_failed.get() {
            "failed"
        } else {
            "ok"
        }
    );
    match &binding {
        TargetBinding::Matched => println!("BINDING=Matched"),
        TargetBinding::OtherThread => println!("BINDING=OtherThread"),
        TargetBinding::Ambiguous => println!("BINDING=Ambiguous"),
        TargetBinding::Unverifiable => println!("BINDING=Unverifiable"),
    }
}
