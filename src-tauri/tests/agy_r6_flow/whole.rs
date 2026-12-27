//! 仅显式选择的 B14 隔离诊断。按序号隔离启动、写入及退出凭证。
use super::*;
use std::io::Write;

#[test]
#[ignore = "仅经授权的独立回环合成样本两次点击"]
fn agy_r6_t14_01_whole() {
    assert_eq!(std::env::var("B14_DIAGNOSTIC").as_deref(), Ok("two"));
    super::run("b14-whole");
}

#[test]
#[ignore = "只接受本轮影子监督者的合成参数"]
fn delivery() {
    let home = std::env::current_dir().unwrap();
    assert!(home
        .parent()
        .unwrap()
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .starts_with("agy-r6-"));
    assert_eq!(
        home.parent().unwrap().parent(),
        Some(std::env::temp_dir().canonicalize().unwrap().as_path())
    );
    assert_eq!(
        std::env::current_exe().unwrap(),
        home.join(".local/bin/agy")
    );
    for k in ["HOME", "TUVIS_HOME", "CFFIXED_USER_HOME", "USERPROFILE"] {
        assert_eq!(std::env::var_os(k).unwrap(), home.as_os_str());
    }
    assert_eq!(std::env::var("R6_BROWSER").as_deref(), Ok("whole"));
    assert_eq!(std::env::var("R6_CLIENT_CASE").as_deref(), Ok("b14-whole"));
    assert_eq!(std::env::var("R6_CHILD").as_deref(), Ok("two_roots"));
    let args: Vec<_> = std::env::args().skip(7).collect();
    assert!(args.len() == 4 && args[..3] == ["--server", "--conversation", "window-a"]);
    let n = match args[3].as_str() {
        "--prompt-interactive=r6-a-1" => 1,
        "--prompt-interactive=r6-a-2" => 2,
        _ => panic!("非本次合成输入"),
    };
    let pid = std::process::id();
    let supervisor = unsafe { libc::getppid() };
    let c = resource_db(&home);
    assert!(c.query_row("SELECT EXISTS(SELECT 1 FROM agy_client_lease WHERE supervisor=?1 AND consumed=1 AND phase IN ('launching','running'))",[supervisor],|r|r.get::<_,bool>(0)).unwrap());
    drop(c);
    let mut starts = fs::File::options()
        .append(true)
        .create(true)
        .open("whole.starts")
        .unwrap();
    writeln!(starts, "{pid}").unwrap();
    let lock = fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open("whole.active")
        .unwrap();
    lock.try_lock().unwrap();
    assert_eq!(
        fs::read_to_string("whole.starts").unwrap().lines().count(),
        n
    );
    if n == 2 {
        assert!(home.join("settled-1").is_file());
    }
    let due = Instant::now() + Duration::from_secs(16);
    while !home.join(format!("release-{n}")).is_file() {
        assert!(Instant::now() < due);
        std::thread::sleep(Duration::from_millis(10));
    }
    let path =
        home.join(".gemini/antigravity-cli/brain/window-a/.system_generated/logs/transcript.jsonl");
    assert_eq!(fs::read_to_string(&path).unwrap().lines().count(), 2 * n);
    let mut output = fs::File::options().append(true).open(path).unwrap();
    for (offset, kind, body) in [
        (0, "USER_INPUT", format!("r6-a-{n}")),
        (1, "PLANNER_RESPONSE", format!("r6-answer-{n}")),
    ] {
        let mut row = serde_json::json!({"conversation_id":"window-a","step_index":2*n+offset,"type":kind,"status":"DONE","created_at":chrono::Utc::now().to_rfc3339(),"content":body});
        if offset == 0 {
            row["source"] = serde_json::json!("USER_EXPLICIT");
        }
        writeln!(output, "{row}").unwrap();
    }
    output.sync_all().unwrap();
    fs::write(format!("written-{n}"), []).unwrap();
}
