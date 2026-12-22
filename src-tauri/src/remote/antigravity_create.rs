//! D21 只启动全新的 agy 交互窗口。首句是启动参数，不经过通用终端注入、续接或代理发送。
//! 回执要求本次启动的进程代际、CLI 观察器标记、新根和首条正式用户消息共同吻合。
use super::{
    create_audit_summary, endpoint_audit, fail_create_task, host_id_from_payload,
    load_create_request, persist_create_request, tool_enabled, CreatePersistPolicy,
    CreateRequestRead, CreateRun, CreateWriteProof, RemoteState,
};
use crate::{
    inject::create_path::CreateDirectory,
    monitor::{antigravity::transcript, hook_listener},
    services::antigravity_quota,
    session::ProcessForm,
};
use serde_json::Value;
use std::{
    collections::HashSet,
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
    time::{Duration, Instant},
};

const TOOL: &str = "antigravity";
const ATTRIBUTION: &str = "agy_cli_launch_and_transcript";
const WAIT: Duration = Duration::from_secs(30);
const MAX_FIRST_BYTES: u64 = 512 * 1024;

#[derive(serde::Serialize, serde::Deserialize)]
struct Job {
    entry: PathBuf,
    stamp: antigravity_quota::ProgramStamp,
    directory: CreateDirectory,
    first: String,
    marker: String,
}

/// 原生 argv 不经过按键事件，正文可保留换行。移动端签名仍使用统一开关。
pub(super) fn compose_first(device: &str, text: &str, signature: bool) -> String {
    let mut body: String = text
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\t' | '\n'))
        .collect();
    if signature && !crate::inject::normalize::is_slash_message(&body) {
        body.push_str(&format!(
            " [mobile {}]",
            crate::inject::normalize::normalize_newlines(device)
        ));
    }
    body
}

fn command(job: &Job) -> Command {
    let mut child = Command::new(&job.entry);
    // 一个固定选项，整个正文是该选项的值。换行、引号和形似选项的前缀均为数据。
    child
        .arg(format!("--prompt-interactive={}", job.first))
        .current_dir(&job.directory.path)
        .env("TUVIS_AGY_LAUNCH_ID", &job.marker);
    for (key, _) in std::env::vars_os() {
        if crate::inject::resume::CREATE_ENV_RM_PREFIXES
            .iter()
            .any(|p| key.to_string_lossy().starts_with(p))
        {
            child.env_remove(key);
        }
    }
    child
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Failure {
    Invalid,
    NoLaunch,
    Unconfirmed,
}

#[cfg(windows)]
fn launch(job: &Job, permit: impl Fn() -> bool) -> Result<u32, Failure> {
    use crate::window::detached::{spawn_detached, ConsoleMode};
    use std::os::windows::process::CommandExt;
    let mut cmd = command(job);
    cmd.creation_flags(0x00000010)
        .env("NoDefaultCurrentDirectoryInExePath", "1");
    let _lease = job.directory.acquire_lease().ok_or(Failure::Invalid)?;
    if !permit() {
        return Err(Failure::Invalid);
    }
    // 直起有独立控制台的签名 exe，绝不经过 PATH、cmd /k、PowerShell 或命令模板。
    let child = spawn_detached(&mut cmd, ConsoleMode::OwnConsole).map_err(|_| Failure::NoLaunch)?;
    Ok(child.id())
}

#[cfg(target_os = "macos")]
#[path = "antigravity_terminal.rs"]
mod terminal;
#[cfg(target_os = "macos")]
use terminal::launch;
#[cfg(target_os = "macos")]
pub use terminal::run_terminal_child;

#[cfg(not(any(windows, target_os = "macos")))]
fn launch(_: &Job, _: impl Fn() -> bool) -> Result<u32, Failure> {
    Err(Failure::NoLaunch)
}

/// 只核对本次直接创建的 PID，不会按目录或进程名改选另一个窗口。
fn generation(pid: u32, entry: &Path) -> Option<u64> {
    let id = sysinfo::Pid::from_u32(pid);
    let mut system = sysinfo::System::new();
    system.refresh_processes_specifics(
        sysinfo::ProcessesToUpdate::Some(&[id]),
        true,
        sysinfo::ProcessRefreshKind::nothing().with_exe(sysinfo::UpdateKind::Always),
    );
    let p = system.process(id)?;
    let start = p.start_time();
    (start > 0 && p.exe()?.canonicalize().ok()? == entry).then_some(start)
}

fn baseline(home: &Path) -> io::Result<HashSet<String>> {
    let brain = home.join(".gemini/antigravity-cli/brain");
    let entries = match fs::read_dir(&brain) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(HashSet::new()),
        rest => rest?,
    };
    entries
        .map(|e| Ok(e?.file_name().to_string_lossy().into_owned()))
        .collect()
}

fn first_user_matches(home: &Path, id: &str, first: &str) -> bool {
    let Ok(Some(path)) = transcript::file(&home.join(".gemini/antigravity-cli"), id) else {
        return false;
    };
    let Ok(file) = crate::monitor::jsonl::open_nofollow_under(home, &path) else {
        return false;
    };
    let mut data = Vec::new();
    if file.take(MAX_FIRST_BYTES).read_to_end(&mut data).is_err() {
        return false;
    }
    for line in data.split_inclusive(|b| *b == b'\n') {
        if !line.ends_with(b"\n") {
            break;
        }
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let Ok(row) = serde_json::from_slice::<Value>(line) else {
            return false;
        };
        if !transcript::matches_root(&row, id, ProcessForm::Cli) {
            return false;
        }
        if matches!(transcript::step_type(&row), "USER_INPUT" | "USER_MESSAGE")
            || (transcript::step_type(&row) == "MESSAGE" && row["role"] == "user")
        {
            if !transcript::completed(&row) {
                return false;
            }
            let content = match &row["content"] {
                Value::String(s) => s.clone(),
                Value::Array(parts) => {
                    let Some(items) = parts
                        .iter()
                        .map(|part| {
                            if !matches!(
                                part.get("type").and_then(Value::as_str),
                                Some("text") | None
                            ) {
                                return None;
                            }
                            part.get("text")?.as_str()
                        })
                        .collect::<Option<Vec<_>>>()
                    else {
                        return false;
                    };
                    items.join("\n")
                }
                _ => return false,
            };
            return content.replace("\r\n", "\n") == first;
        }
    }
    false
}

fn read_receipt(
    job: &Job,
    home: &Path,
    events: &Path,
    baseline: &HashSet<String>,
    start: u64,
    now: i64,
) -> Option<(String, i64)> {
    let mut receipt = None;
    for entry in fs::read_dir(events).ok()? {
        let entry = entry.ok()?;
        let name = entry.file_name();
        let Some(id) = name
            .to_str()
            .and_then(|n| n.strip_prefix("ag-cli-"))
            .and_then(|n| n.strip_suffix(".json"))
        else {
            continue;
        };
        if !hook_listener::session_id_allowed(id)
            || baseline.contains(id)
            || !entry.file_type().ok()?.is_file()
        {
            continue;
        }
        let mut data = Vec::new();
        let Ok(file) = crate::monitor::jsonl::open_nofollow_under(events, &entry.path()) else {
            continue;
        };
        if file.take(64 * 1024).read_to_end(&mut data).is_err() {
            continue;
        }
        let Ok(ev) = serde_json::from_slice::<Value>(&data) else {
            continue;
        };
        if ev["tuvisLaunchId"] != job.marker
            || ev["conversationId"] != id
            || ev["session_id"] != id
            || !transcript::matches_root(&ev, id, ProcessForm::Cli)
        {
            continue;
        }
        let ts = ev.get("ts")?.as_i64()?;
        let cwd = ev.get("cwd")?.as_str()?;
        let expected = transcript::file(&home.join(".gemini/antigravity-cli"), id).ok()??;
        let observed = Path::new(ev.get("transcriptPath")?.as_str()?);
        if ts < start as i64
            || ts > now
            || observed.canonicalize().ok()? != expected.canonicalize().ok()?
            || crate::inject::create_path::validate_existing(cwd).ok()? != job.directory
        {
            return None;
        }
        if receipt.is_some() {
            return None;
        }
        receipt = Some((id.to_string(), ts));
    }
    let (id, ts) = receipt?;
    first_user_matches(home, &id, &job.first).then_some((id, ts))
}

pub(super) fn valid_device(st: &Arc<RemoteState>, device: &str) -> bool {
    st.store.with(|conn| {
        crate::remote::pairing::device_valid_checked(
            conn,
            device,
            chrono::Utc::now().timestamp_millis(),
        )
        .unwrap_or(false)
    })
}

fn authorized(st: &Arc<RemoteState>, device: &str, host: &str) -> bool {
    tool_enabled(st, TOOL)
        && host_id_from_payload(&(st.host_source)()).as_str() == Some(host)
        && valid_device(st, device)
}

fn permitted(st: &Arc<RemoteState>, run: &CreateRun) -> bool {
    let Some(record) = run.request.as_ref() else {
        return false;
    };
    authorized(st, &run.device_id, &record.host_id)
        && matches!(load_create_request(st,&record.request_id),CreateRequestRead::Loaded(r) if *r==*record)
}

/// 既有请求账本负责互斥和重放。进入可能已启动的分支后只读核对，失败不得重投。
fn execute(st: &Arc<RemoteState>, run: &CreateRun) -> Result<(u32, u64, String, i64), Failure> {
    let home = (st.home_source)()
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or(Failure::Invalid)?;
    let prior = baseline(&home).map_err(|_| Failure::Invalid)?;
    let directory = run.agy_directory.clone().ok_or(Failure::Invalid)?;
    if !directory.still_current() {
        return Err(Failure::Invalid);
    }
    #[cfg(windows)]
    run.verified_target
        .as_ref()
        .ok_or(Failure::Invalid)?
        .verify_before_launch(&run.dir)
        .map_err(|_| Failure::Invalid)?;
    let program = run.agy_program.as_ref().ok_or(Failure::Invalid)?;
    let job = Job {
        entry: program.path.clone(),
        stamp: program.stamp,
        directory,
        first: run.composed.clone(),
        marker: format!("{:032x}", rand::random::<u128>()),
    };
    let permit = || job.directory.still_current() && permitted(st, run) && program.still_current();
    if !permit() {
        return Err(Failure::Invalid);
    }
    let pid = launch(&job, permit)?;
    let deadline = Instant::now() + WAIT;
    let mut bound = None;
    let events = hook_listener::default_events_dir();
    st.create_hub.update(run.task_id, |t| {
        t.spawned_pid = Some(pid);
        t.phase = "waiting_materialize".into();
    });
    while Instant::now() < deadline {
        if let Some(start) = generation(pid, &job.entry) {
            if bound.is_some_and(|gen| gen != start) {
                return Err(Failure::Unconfirmed);
            }
            bound = Some(start);
            if let Some((root, ts)) = read_receipt(
                &job,
                &home,
                &events,
                &prior,
                start,
                chrono::Utc::now().timestamp(),
            ) {
                if generation(pid, &job.entry) != Some(start)
                    || !job.directory.still_current()
                    || !permitted(st, run)
                {
                    return Err(Failure::Unconfirmed);
                }
                return Ok((pid, start, root, ts));
            }
        } else if bound.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    Err(Failure::Unconfirmed)
}

pub(super) fn run(st: Arc<RemoteState>, run: CreateRun) {
    let fail = |failure| {
        let (code, detail, uncertain, proof) = match failure {
            Failure::Invalid => (
                "agy_target_invalid",
                "无法核验授权、项目目录或官方 agy，未交付首句。",
                false,
                CreateWriteProof::ProvenZeroWrite,
            ),
            Failure::NoLaunch => (
                "agy_launch_failed",
                "无法启动 Antigravity CLI，请在电脑上检查安装与终端授权。",
                false,
                CreateWriteProof::ProvenZeroWrite,
            ),
            Failure::Unconfirmed => (
                "agy_unconfirmed",
                "未能核实新会话的首句。请检查电脑上的登录、目录信任和观察器状态，勿重复创建。",
                true,
                CreateWriteProof::PossiblyWritten,
            ),
        };
        fail_create_task(
            &st,
            &run,
            code,
            detail.to_owned(),
            false,
            None,
            uncertain,
            CreatePersistPolicy::Allow,
            proof,
        );
    };
    let (pid, start, root, ts) = match execute(&st, &run) {
        Ok(ok) => ok,
        Err(error) => return fail(error),
    };
    let Some(mut record) = run.request.clone() else {
        return fail(Failure::Unconfirmed);
    };
    if !crate::adapter::antigravity::remember_created_cli(pid, start, &root, ts, &run.dir) {
        return fail(Failure::Unconfirmed);
    }
    let sid = format!("agy:cli:{start}:{pid}:{root}");
    record.phase = "done".to_owned();
    record.session_id = Some(sid.clone());
    record.spawned_pid = Some(pid);
    record.launch_attribution = Some(ATTRIBUTION.to_owned());
    if persist_create_request(&st, &record).is_err() {
        return fail(Failure::Unconfirmed);
    }
    st.create_hub.update(run.task_id, |t| {
        t.phase = "done".into();
        t.session_id = Some(sid.clone());
        t.spawned_pid = Some(pid);
        t.launch_attribution = record.launch_attribution.clone();
    });
    endpoint_audit(
        &st,
        &run.device_id,
        &run.device_name,
        TOOL,
        &sid,
        &create_audit_summary(&run),
        "create",
        "ok",
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fixture(base: &Path) -> Job {
        let path = base.join("work with spaces");
        fs::create_dir_all(&path).unwrap();
        let exe = base.join("placeholder");
        fs::write(&exe, b"fixture").unwrap();
        Job {
            stamp: antigravity_quota::VerifiedCli::pin(exe).unwrap().stamp,
            entry: if cfg!(windows) {
                PathBuf::from(r"C:\Apps\agy\bin\agy.exe")
            } else {
                PathBuf::from("/test/.local/bin/agy")
            },
            directory: crate::inject::create_path::validate_existing(path.to_str().unwrap())
                .unwrap(),
            first: "--help & | \"两个词\" '正文'\n第二行 $HOME %PATH%".into(),
            marker: "0123456789abcdef0123456789abcdef".into(),
        }
    }
    fn write(home: &Path, job: &Job, id: &str, marker: &str, text: &str) -> PathBuf {
        let path = home
            .join(".gemini/antigravity-cli/brain")
            .join(id)
            .join(transcript::LOG);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path,format!("{}\n",json!({"type":"USER_INPUT","step_index":0,"status":"DONE","content":text,"conversationId":id}))).unwrap();
        let events = home.join("events");
        fs::create_dir_all(&events).unwrap();
        fs::write(events.join(format!("ag-cli-{id}.json")),json!({
            "event":"PreInvocation","ts":102,"session_id":id,"conversationId":id,"rootConversationId":id,
            "transcriptPath":path,"cwd":job.directory.path,"tuvisLaunchId":marker
        }).to_string()).unwrap();
        path
    }

    #[test]
    fn agy_d21_preserves_multiline_native_text_and_signature_policy() {
        assert_eq!(
            compose_first("phone", "one\r\ntwo", true),
            "one\ntwo [mobile phone]"
        );
        assert_eq!(compose_first("phone", "one\r\ntwo", false), "one\ntwo");
        assert_eq!(compose_first("phone", "/help", true), "/help");
    }

    #[test]
    fn agy_d21_launch_is_interactive_fixed_program_one_literal_first_argument() {
        let home = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let mut job = fixture(home.path());
        job.first = format!("--share --remote-control --resume=old {}", job.first);
        let cmd = command(&job);
        assert_eq!(cmd.get_program(), job.entry.as_os_str());
        assert_eq!(cmd.get_current_dir(), Some(Path::new(&job.directory.path)));
        assert_eq!(cmd.get_args().count(), 1);
        assert_eq!(
            cmd.get_args().next().unwrap().to_str().unwrap(),
            format!("--prompt-interactive={}", job.first)
        );
        assert!(cmd
            .get_envs()
            .any(|(k, v)| k == "TUVIS_AGY_LAUNCH_ID" && v == Some(job.marker.as_ref())));
    }

    #[test]
    fn agy_d21_first_user_needs_new_cli_root_marker_generation_directory_and_full_text() {
        let temp = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let home = temp.path();
        let job = fixture(home);
        let events = home.join("events");
        write(home, &job, "existing", &job.marker, &job.first);
        let before = baseline(home).unwrap();
        let read = || read_receipt(&job, home, &events, &before, 100, 110);
        assert_eq!(read(), None);
        write(home, &job, "other", "wrong", &job.first);
        assert_eq!(read(), None);
        write(home, &job, "new", &job.marker, "truncated");
        assert_eq!(read(), None);
        let path = write(home, &job, "new", &job.marker, &job.first);
        assert_eq!(read(), Some(("new".into(), 102)));
        assert_eq!(read_receipt(&job, home, &events, &before, 103, 110), None);
        assert_eq!(read_receipt(&job, home, &events, &before, 100, 101), None);
        let mut wrong = fixture(home);
        wrong.directory =
            crate::inject::create_path::validate_existing(home.to_str().unwrap()).unwrap();
        assert_eq!(read_receipt(&wrong, home, &events, &before, 100, 110), None);
        let mut bytes = fs::read(&path).unwrap();
        bytes.pop();
        fs::write(&path, bytes).unwrap();
        assert_eq!(read(), None, "半行不确认");
        fs::write(
            &path,
            format!(
                "{}\n{}\n",
                json!({"sessionId":"elsewhere"}),
                json!({"type":"USER_INPUT","status":"DONE","content":job.first})
            ),
        )
        .unwrap();
        assert_eq!(read(), None, "文件声明冲突");
        write(home, &job, "new", &job.marker, &job.first);
        write(home, &job, "second", &job.marker, &job.first);
        assert_eq!(read(), None, "多根不能任取一张");
    }
}
