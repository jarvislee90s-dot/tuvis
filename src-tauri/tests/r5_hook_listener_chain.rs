//! R5 Task 05：实际构建的 tuvis-hook-listener 二进制进程链测试（合成父进程）。
//!
//! 写入配置 → 实际调用监听器 → 识别调用来源 → 发布按窗状态文件 → 桌面读侧读取并核对身份/代际。
//! 真实 CLI 宿主调用由 G1 现场验收单独记录，本测试使用合成父进程（可执行文件名为 agy）。
#![cfg(feature = "hook-listener")]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use multi_agents_manager_lib::monitor::hook_listener::{
    install_record, parse_statusline_stdin, view,
};

fn listener_bin() -> Option<PathBuf> {
    option_env!("CARGO_BIN_EXE_tuvis-hook-listener").map(PathBuf::from)
}

/// 编译测试专用合成父进程（可执行文件名 agy）：fork/exec 真实监听器并等待其退出。
#[cfg(unix)]
fn synthetic_agy(dir: &Path) -> PathBuf {
    let src = dir.join("synthetic_agy.c");
    let out = dir.join("agy");
    std::fs::write(
        &src,
        r#"#include <fcntl.h>
#include <sys/wait.h>
#include <unistd.h>
int main(int argc, char **argv) {
    if (argc < 3) return 2;
    pid_t pid = fork();
    if (pid == 0) {
        int fd = open(argv[2], O_RDONLY);
        if (fd < 0) _exit(126);
        dup2(fd, 0);
        close(fd);
        execl(argv[1], argv[1], (char *)0);
        _exit(127);
    }
    if (pid < 0) return 3;
    int st = 0;
    if (waitpid(pid, &st, 0) < 0) return 4;
    return WIFEXITED(st) ? WEXITSTATUS(st) : 1;
}
"#,
    )
    .unwrap();
    let status = Command::new("/usr/bin/cc")
        .arg("-o")
        .arg(&out)
        .arg(&src)
        .status()
        .expect("compile synthetic agy parent");
    assert!(status.success(), "cc must build synthetic parent");
    out
}

#[cfg(unix)]
#[test]
fn agy_r5_t05_actual_listener_process_chain() {
    let Some(listener) = listener_bin() else {
        panic!("run with --features hook-listener so CARGO_BIN_EXE_tuvis-hook-listener is set");
    };
    assert!(
        listener.is_file(),
        "listener binary must exist: {listener:?}"
    );
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let events = home.join(".tuvis").join("events");
    let helper = home.join(".tuvis").join("bin").join("tuvis-hook-listener");
    std::fs::create_dir_all(helper.parent().unwrap()).unwrap();
    std::fs::copy(&listener, &helper).unwrap();
    let id = install_record::statusline_identity(&helper);
    let rec = install_record::ensure(&events, &helper, &id).unwrap();

    let agy = synthetic_agy(home);
    let payload = r#"{"conversation_id":"root-r5-chain","agent_state":"idle","task_count":0}"#;
    assert!(parse_statusline_stdin(payload).is_some());
    let payload_file = home.join("statusline.json");
    std::fs::write(&payload_file, payload).unwrap();

    // 合成父进程 agy（sh 副本）派生真实监听器子进程，直至子进程退出后 shell 再退出。
    let child = Command::new(&agy)
        .arg(&listener)
        .arg(&payload_file)
        .env("TUVIS_HOME", home)
        .env("HOME", home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn synthetic agy + real listener");
    let agy_pid = child.id();

    // 等待按窗槽文件出现（监听器运行期间父进程仍存活）。
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut slot: Option<(u32, u64, serde_json::Value)> = None;
    while Instant::now() < deadline {
        if let Ok(entries) = std::fs::read_dir(&events) {
            for e in entries.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if let Some(stem) = name
                    .strip_prefix("ag-view-")
                    .and_then(|s| s.strip_suffix(".json"))
                {
                    let mut parts = stem.split('-');
                    if let (Some(pid), Some(born)) = (
                        parts.next().and_then(|p| p.parse::<u32>().ok()),
                        parts.next().and_then(|b| b.parse::<u64>().ok()),
                    ) {
                        if let Some(v) = view::read(&e.path()) {
                            if v["frame"].is_object() {
                                slot = Some((pid, born, v));
                                break;
                            }
                        }
                    }
                }
            }
        }
        if slot.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "listener must exit 0");
    assert!(output.stdout.is_empty(), "listener stdout must be empty");
    assert!(output.stderr.is_empty(), "listener stderr must be empty");

    let (pid, born, v) =
        slot.expect("listener must publish per-window frame for synthetic agy parent");
    assert_eq!(
        pid, agy_pid,
        "window identity must be the verified origin agy pid"
    );
    assert!(born > 0);
    assert_eq!(v["frame"]["conversationId"].as_str(), Some("root-r5-chain"));
    assert_eq!(v["frame"]["generationTs"].is_i64(), true);

    // 跨进程配置代际：监听器写入的窗口阶段代际与桌面读取的安装记录一致。
    let epoch = view::window_stage_generation(&events, pid, born)
        .expect("window stage with shared config epoch must be written");
    assert_eq!(epoch, rec.epoch);
    assert_eq!(
        view::read_window_stage(&events, pid, born).as_deref(),
        Some("published")
    );

    // 桌面读侧按同一槽文件与代际核对窗口身份。
    let frames =
        multi_agents_manager_lib::monitor::antigravity::statusline::read_view_frames(&events);
    let decoded = frames
        .iter()
        .find(|f| f.pid == pid && f.born == born)
        .expect("desktop view decoder must read published frame");
    assert_eq!(decoded.frame.conversation_id, "root-r5-chain");
    assert_eq!(
        decoded.frame.generation_ts,
        Some(view::seconds(born) as i64)
    );

    // 空会话 ID 由真实监听器调用时零身份发布（不产生错窗口帧）。
    let bad_payload = home.join("statusline-empty.json");
    std::fs::write(
        &bad_payload,
        r#"{"conversation_id":"","agent_state":"idle"}"#,
    )
    .unwrap();
    let out = Command::new(&agy)
        .arg(&listener)
        .arg(&bad_payload)
        .env("TUVIS_HOME", home)
        .env("HOME", home)
        .output()
        .unwrap();
    assert!(out.status.success());
    let entries: Vec<_> = std::fs::read_dir(&events)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    assert!(
        !entries.iter().any(|n| n == "ag-statusline-.json"),
        "empty conversation id must not publish a statusline identity"
    );
    assert_eq!(
        entries
            .iter()
            .filter(|n| n.starts_with("ag-statusline-") && n.ends_with(".json"))
            .count(),
        1,
        "empty conversation id must not add a statusline record"
    );
    for name in entries
        .iter()
        .filter(|n| n.starts_with("ag-view-") && n.ends_with(".json"))
    {
        if let Some(v) = view::read(&events.join(name)) {
            if v["frame"].is_object() {
                let conv = v["frame"]["conversationId"].as_str().unwrap_or("");
                assert!(
                    !conv.is_empty(),
                    "published frame must carry a valid conversation id"
                );
            }
        }
    }
}
