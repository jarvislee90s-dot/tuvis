//! AG-P4-R4 WP2 Task 05 后端测试：投递形态 argv 分类与 D 不上板 / 不抢原窗。
use super::*;
use std::collections::HashMap;
use std::path::PathBuf;

fn argv(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|s| (*s).to_owned()).collect()
}

#[test]
fn agy_r4_t05_classify_delivery_shape_equals_and_separate() {
    use launch::Launch;
    for parts in [
        &["--server", "--conversation", "X", "--prompt-interactive=hi"][..],
        &[
            "--server",
            "--conversation",
            "X",
            "--prompt-interactive",
            "hi",
        ],
        &["--conversation=X", "--prompt-interactive=hi", "--server"],
        &[
            "--server",
            "--prompt-interactive",
            "你好 --server --conversation Y",
            "--conversation",
            "X",
        ],
    ] {
        let args = argv(parts);
        let got = launch::classify(&args);
        assert_eq!(
            format!("{got:?}"),
            "DeliveryShape",
            "delivery shape must be classified as DeliveryShape, got {got:?} for {args:?}"
        );
        assert_ne!(got, Launch::Shared);
        assert_ne!(got, Launch::Other);

        // Process snapshot classifier must exclude the same argv form without in-memory registry.
        let item = ProcessSnapshotItem {
            pid: 976_001,
            start_time: 1_760_000_001,
            cpu_usage: 0.0,
            name: "agy".into(),
            exe: Some(PathBuf::from("/usr/local/bin/agy")),
            cmd: std::iter::once("agy".to_owned()).chain(args).collect(),
            cwd: Some(PathBuf::from("/tmp/proj")),
        };
        assert!(
            classify_process_snapshot(&[item]).is_empty(),
            "delivery-shape argv must not be classified as a candidate CLI window"
        );
    }
}

#[test]
fn agy_r4_t05_classify_delivery_shape_negatives() {
    for parts in [
        // --server + --conversation without --prompt-interactive remains a resume candidate.
        &["--server", "--conversation", "X"][..],
        // Single --prompt-interactive is not a delivery shape.
        &["--prompt-interactive=hi"],
        &["--prompt-interactive", "hi"],
        &["--prompt-interactive=--server"],
        &["--prompt-interactive", "--server"],
        // --server only inside the prompt body or a value flag must not count.
        &[
            "--prompt-interactive=--server",
            "--conversation",
            "X",
            "--prompt-interactive",
        ],
        // Missing --conversation is not the delivery shape.
        &["--server", "--prompt-interactive=hi"],
        &["--server", "--prompt-interactive", "hi"],
        // Another flag value equal to --prompt-interactive is a value, not the flag.
        &[
            "--server",
            "--conversation",
            "X",
            "--model",
            "--prompt-interactive",
        ],
        // Malformed double prompt-interactive or duplicate server still must not silently pass as delivery.
        &[
            "--server",
            "--conversation",
            "X",
            "--prompt-interactive",
            "hi",
            "--prompt-interactive",
            "again",
        ],
    ] {
        let args = argv(parts);
        let got = launch::classify(&args);
        assert_ne!(
            format!("{got:?}"),
            "DeliveryShape",
            "must not be DeliveryShape for {args:?}"
        );
    }

    // Prompt body containing literal --prompt-interactive must not be mistaken for the flag token.
    let body_args = argv(&[
        "--server",
        "--conversation",
        "X",
        "--prompt-interactive",
        "--prompt-interactive=inner",
    ]);
    assert_ne!(
        format!("{:?}", launch::classify(&body_args)),
        "DeliveryShape",
        "prompt body value must not be re-parsed as another --prompt-interactive flag"
    );
}

#[cfg(target_os = "macos")]
fn spawn_synthetic_agy(delivery: bool) -> (std::process::Child, u64, u64, tempfile::TempDir) {
    use std::process::Command;
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("agy.c");
    let bin = tmp.path().join("agy");
    std::fs::write(
        &src,
        "#include <unistd.h>\nint main(void){for(;;)pause();}\n",
    )
    .unwrap();
    assert!(Command::new("cc")
        .arg(&src)
        .arg("-o")
        .arg(&bin)
        .status()
        .unwrap()
        .success());
    let mut cmd = Command::new(&bin);
    if delivery {
        cmd.args([
            "--server",
            "--conversation",
            "root-d",
            "--prompt-interactive=hi",
        ]);
    } else {
        cmd.args(["--server", "--conversation", "root-a"]);
    }
    let child = cmd.spawn().unwrap();
    let pid = child.id();
    std::thread::sleep(std::time::Duration::from_millis(100));
    let born = crate::monitor::hook_listener::view::process(pid)
        .unwrap()
        .born;
    let gen = crate::monitor::hook_listener::view::seconds(born);
    (child, born, gen, tmp)
}

/// Task 05 D：模拟重启后 `is_delivery` 内存表为空，用真实活进程 argv 与落盘 ViewFrame 验证：
/// D 不建业务卡、不被按 PID 复核选作业务帧；普通 `--server --conversation` 续接窗不被误伤。
#[cfg(target_os = "macos")]
#[test]
fn agy_r4_t05_delivery_shape_excluded_from_board_and_views() {
    use crate::monitor::antigravity::discovery::SessionRoster;
    use crate::monitor::hook_listener::{parse_statusline_stdin, view::publish};
    let mut d_child;
    let (mut d_child_inner, d_born, d_gen, _dtmp) = spawn_synthetic_agy(true);
    d_child = d_child_inner;
    let (mut a_child, a_born, a_gen, _atmp) = spawn_synthetic_agy(false);
    let d_pid = d_child.id();
    let a_pid = a_child.id();

    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let events = home.join(".tuvis/events");
        std::fs::create_dir_all(&events).unwrap();
        std::fs::create_dir_all(home.join(".gemini/antigravity-cli")).unwrap();
        let now_ts = chrono::Utc::now().timestamp();
        for (pid, born, root) in [(d_pid, d_born, "root-d"), (a_pid, a_born, "root-a")] {
            let sl = parse_statusline_stdin(
                &serde_json::json!({
                    "conversation_id": root, "status": "idle"
                })
                .to_string(),
            );
            publish(&events, pid, born, born + 5, sl.as_ref(), now_ts).unwrap();
        }

        // 1) 进程快照分类不得把 D 当 CLI 候选；普通 --server --conversation A 必须保留。
        let items = [
            ProcessSnapshotItem {
                pid: d_pid,
                start_time: d_gen,
                cpu_usage: 0.0,
                name: "agy".into(),
                exe: Some(PathBuf::from("/usr/local/bin/agy")),
                cmd: vec![
                    "agy".into(),
                    "--server".into(),
                    "--conversation".into(),
                    "root-d".into(),
                    "--prompt-interactive=hi".into(),
                ],
                cwd: Some(home.to_path_buf()),
            },
            ProcessSnapshotItem {
                pid: a_pid,
                start_time: a_gen,
                cpu_usage: 0.0,
                name: "agy".into(),
                exe: Some(PathBuf::from("/usr/local/bin/agy")),
                cmd: vec![
                    "agy".into(),
                    "--server".into(),
                    "--conversation".into(),
                    "root-a".into(),
                ],
                cwd: Some(home.to_path_buf()),
            },
        ];
        let classified = classify_process_snapshot(&items);
        assert!(
            !classified.iter().any(|p| p.pid == d_pid),
            "D must be excluded by classify_process_snapshot"
        );
        assert!(
            classified.iter().any(|p| p.pid == a_pid),
            "normal --server --conversation resume window must remain candidate"
        );

        // 2) 按 PID 核实视图：D 落盘帧不得被 live_view 选作业务帧。
        assert!(
            crate::monitor::antigravity::statusline::live_view(&events, d_pid, d_gen).is_none(),
            "live_view must reject D argv frame on disk even without in-memory is_delivery entry"
        );
        // 普通续接窗 argv 本身不能被当作 DeliveryShape 排除（测试机未安装签名 agy 时 live_view 会因签名失败为 None）。
        assert_ne!(
            format!(
                "{:?}",
                launch::classify(&["--server".into(), "--conversation".into(), "root-a".into()])
            ),
            "DeliveryShape"
        );
        let _ = (&mut d_child, &mut a_child);

        // 3) find_sessions_with_roots：即使 D 被放进进程快照参数，也不得凭其观察帧出卡。
        let processes = vec![
            AgentProcess {
                pid: d_pid,
                cpu_usage: 0.0,
                cwd: Some(home.to_path_buf()),
                exe: None,
                form: ProcessForm::Cli,
            },
            AgentProcess {
                pid: a_pid,
                cpu_usage: 0.0,
                cwd: Some(home.to_path_buf()),
                exe: None,
                form: ProcessForm::Cli,
            },
        ];
        let mut starts = HashMap::new();
        starts.insert(d_pid, d_gen);
        starts.insert(a_pid, a_gen);
        let roster = std::sync::Mutex::new(SessionRoster::default());
        let sessions =
            find_sessions_with_roots(&processes, home, &events, &starts, now_ts, &roster);
        assert!(
            !sessions
                .iter()
                .any(|s| crate::monitor::antigravity::parse_session_id(&s.id)
                    .is_some_and(|(_, _, p, r)| p == d_pid || r == "root-d")),
            "D root card must not appear on the board: {sessions:?}"
        );
    }));
    let _ = d_child.kill();
    let _ = d_child.wait();
    let _ = a_child.kill();
    let _ = a_child.wait();
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

#[test]
fn agy_r4_t05_fix1_production_cli_args_with_flag_like_body_still_delivery_shape() {
    for body in [
        "--server",
        "--prompt-interactive=x",
        "普通测试 --server 文本",
        "换行\n第二行 --conversation Y",
    ] {
        let args = crate::services::antigravity_control::transport::cli_args("root-a", body)
            .expect("valid delivery cli_args");
        assert_eq!(
            launch::classify(&args),
            launch::Launch::DeliveryShape,
            "production cli_args must always be DeliveryShape regardless of body content"
        );
    }
}
