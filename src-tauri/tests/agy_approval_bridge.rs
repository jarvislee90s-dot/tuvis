//! 仅替代桌面入口和原宿主。被测程序不接受测试参数、地址或身份覆盖。
#![cfg(all(debug_assertions, any(target_os = "macos", windows)))]
#[path = "../src/services/antigravity_control/approval_bridge.rs"]
mod bridge;
use std::{
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

fn sibling(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX))
}
fn payload(dir: &Path, case: &str) -> String {
    let id = "ec33ebf9-0cba-4100-8142-c61503f6c587";
    let artifacts = dir.join(".gemini/antigravity-cli/brain").join(id);
    let mut body = serde_json::json!({
        "hookEventName":"PreToolUse","conversationId":id,"rootConversationId":id,
        "workspacePaths":[dir],"cwd":dir,"modelName":"synthetic","lastUserInput":"private",
        "artifactDirectoryPath":artifacts,"transcriptPath":artifacts.join(".system_generated/logs/transcript.jsonl"),
        "toolCall":{"name":"read_file","id":"toolu_01","args":{"Path":dir.join("sample.txt"),"StartLine":1,"EndLine":2}},
        "stepIdx":19
    });
    match case {
        "sensitive" => body["toolCall"]["args"]["Path"] = serde_json::json!(dir.join(".env")),
        "range" => body["toolCall"]["args"]["StartLine"] = 3.into(),
        "float" => body["toolCall"]["args"]["StartLine"] = 1.1.into(),
        "rewrite" => body["overwrite"] = true.into(),
        "workspace" => body["workspacePaths"] = serde_json::json!([dir, dir]),
        "wrongapp" => {
            body["artifactDirectoryPath"] =
                serde_json::json!(dir.join(".gemini/antigravity/brain").join(id))
        }
        "unknown" => body["toolCall"]["args"]["Override"] = true.into(),
        "subagent" => body["rootConversationId"] = "subagent".into(),
        "negative" => body["stepIdx"] = (-1).into(),
        "null" => body["toolCall"]["args"]["ByteOffset"] = serde_json::Value::Null,
        "outside" => {
            body["toolCall"]["args"]["Path"] = serde_json::json!(dir.join("../sample.txt"))
        }
        "duplicate" => {
            return body
                .to_string()
                .replace("\"StartLine\":1", "\"StartLine\":1,\"StartLine\":1")
        }
        _ => (),
    }
    body.to_string()
}

#[test]
fn simulated_process() {
    let Ok(case) = std::env::var("BRIDGE_CASE") else {
        return;
    };
    let exe = std::env::current_exe().unwrap();
    let dir = exe.parent().unwrap();
    match exe.file_stem().unwrap().to_str().unwrap() {
        "tuvis" => desktop(dir, &case),
        #[cfg(target_os = "macos")]
        "counterfeit" => fake_desktop(dir),
        "agy" | "fake" => {
            let mut command = Command::new(sibling(dir, "tuvis-agy-approval"));
            #[cfg(target_os = "macos")]
            if matches!(case.as_str(), "shell" | "injected") {
                let exact = bridge::helper_command(&sibling(dir, "tuvis-agy-approval")).unwrap();
                command = Command::new("/bin/sh");
                command.arg("-c").arg(if case == "shell" {
                    exact
                } else {
                    format!("{exact}; :")
                });
            }
            if case == "extra" {
                command.arg("--approve");
            }
            let mut child = command
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            let _ = child
                .stdin
                .take()
                .unwrap()
                .write_all(payload(dir, &case).as_bytes());
            let output = child.wait_with_output().unwrap();
            assert!(output.status.success() && output.stderr.is_empty());
            match case.as_str() {
                "approve" | "shell" => assert!(output.stdout == br#"{"decision":"auto_approve"}"#),
                "reject" => assert!(output.stdout == br#"{"decision":"deny"}"#),
                _ => assert!(output.stdout.is_empty()),
            }
        }
        _ => panic!("wrong shadow image"),
    }
}
fn fixture(dir: &Path, name: &str, case: &str) -> Command {
    let mut cmd = Command::new(sibling(dir, name));
    cmd.args(["--exact", "simulated_process", "--nocapture"])
        .env("BRIDGE_CASE", case);
    cmd
}
fn desktop(dir: &Path, case: &str) {
    use bridge::{Decision, Delivery, Listener, Proof};
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let mut listener = Listener::bind().unwrap();
        assert!(Listener::bind().is_none());
        #[cfg(target_os = "macos")]
        if case == "rogue" {
            let mut fake = tokio::net::UnixStream::connect(address(dir)).await.unwrap();
            let Err(reason) = listener.accept().await else {
                panic!("untrusted helper accepted")
            };
            assert_eq!(reason, "approval_source_unknown");
            let mut byte = [0; 1];
            assert_eq!(
                tokio::io::AsyncReadExt::read(&mut fake, &mut byte)
                    .await
                    .unwrap(),
                0
            );
            return;
        }
        let mut child = fixture(dir, if case == "fake" { "fake" } else { "agy" }, case)
            .spawn()
            .unwrap();
        let mut status = None;
        let waiting = tokio::select! {
            pending=listener.accept()=>Some(pending.expect("physical handshake")),
            done=async{
                loop{if let Some(status)=child.try_wait().unwrap(){break status;}
                    tokio::time::sleep(Duration::from_millis(20)).await;}
            }=>{status=Some(done);None}
        };
        if matches!(
            case,
            "approve" | "reject" | "stale" | "disconnect" | "timeout" | "shell" | "replaced"
        ) {
            let waiting = waiting.expect("missing physical helper");
            if case == "disconnect" {
                drop(waiting);
            } else if case == "timeout" {
                let expires = waiting.expires_at();
                assert!(child.wait().unwrap().success());
                assert!(std::time::Instant::now() >= expires && !waiting.connected());
                assert_eq!(expires, waiting.expires_at());
            } else {
                let file = dir.join("sample.txt");
                let data = dir.join(".gemini/antigravity-cli");
                let args =
                    serde_json::to_vec(&serde_json::json!({"EndLine":2,"Path":file,"StartLine":1}))
                        .unwrap();
                let host = sibling(dir, "agy").canonicalize().unwrap();
                let mut proof = Proof {
                    pid: child.id(),
                    born: waiting.source().born,
                    image: &host,
                    workspace: dir,
                    data_dir: &data,
                    file: &file,
                    root: "ec33ebf9-0cba-4100-8142-c61503f6c587",
                    step: 19,
                    id: "toolu_01",
                    name: "read_file",
                    arguments: &args,
                };
                assert!(waiting.verify(&proof));
                assert_eq!(waiting.request().revision().len(), 64);
                let end = waiting.expires_at();
                let start = waiting.opened_at();
                assert_eq!(end - start, Duration::from_secs(65));
                assert_ne!(waiting.connection(), 0);
                proof.pid += 1;
                assert!(!waiting.verify(&proof));
                proof.pid -= 1;
                proof.image = dir;
                assert!(!waiting.verify(&proof));
                proof.image = &host;
                proof.workspace = &data;
                assert!(!waiting.verify(&proof));
                proof.workspace = dir;
                proof.file = dir;
                assert!(!waiting.verify(&proof));
                proof.file = &file;
                let native = proof.born;
                proof.born += 1;
                assert!(!waiting.verify(&proof));
                proof.born = native;
                proof.step += 1;
                assert!(!waiting.verify(&proof));
                proof.step -= 1;
                proof.root = "other";
                assert!(!waiting.verify(&proof));
                proof.root = "ec33ebf9-0cba-4100-8142-c61503f6c587";
                proof.id = "other";
                assert!(!waiting.verify(&proof));
                proof.id = "toolu_01";
                proof.arguments = b"{}";
                assert!(!waiting.verify(&proof));
                if case != "stale" {
                    proof.arguments = &args;
                }
                #[cfg(target_os = "macos")]
                if case == "replaced" {
                    let helper = sibling(dir, "tuvis-agy-approval");
                    std::fs::rename(&helper, dir.join("old-helper")).unwrap();
                    std::fs::copy(env!("CARGO_BIN_EXE_tuvis-agy-approval"), &helper).unwrap();
                    assert!(!waiting.connected());
                }
                let choice = if case == "reject" {
                    Decision::RejectOnce
                } else {
                    Decision::ApproveOnce
                };
                assert_eq!(waiting.expires_at(), end);
                assert_eq!(
                    waiting.deliver(&proof, choice).await,
                    if matches!(case, "stale" | "replaced") {
                        Delivery::NotSent
                    } else {
                        Delivery::Forwarded
                    }
                );
            }
        } else {
            assert!(waiting.is_none());
        }
        assert!(status.unwrap_or_else(|| child.wait().unwrap()).success());
    })
}
fn run(case: &str) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    for name in ["tuvis", "agy", "fake"] {
        std::fs::copy(std::env::current_exe().unwrap(), sibling(&dir, name)).unwrap();
    }
    std::fs::copy(
        env!("CARGO_BIN_EXE_tuvis-agy-approval"),
        sibling(&dir, "tuvis-agy-approval"),
    )
    .unwrap();
    std::fs::write(dir.join("sample.txt"), "example\nfile\n").unwrap();
    let executable = if case == "counterfeit" {
        std::fs::copy(
            std::env::current_exe().unwrap(),
            sibling(&dir, "counterfeit"),
        )
        .unwrap();
        "counterfeit"
    } else {
        "tuvis"
    };
    let mut desktop = fixture(&dir, executable, case).spawn().unwrap();
    let end =
        std::time::Instant::now() + Duration::from_secs(if case == "timeout" { 80 } else { 12 });
    loop {
        if let Some(status) = desktop.try_wait().unwrap() {
            assert!(status.success(), "scenario {case}");
            return;
        }
        if std::time::Instant::now() > end {
            let _ = desktop.kill();
            let _ = desktop.wait();
            panic!("deadline: {case}")
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}
#[test]
fn agy_r6_ap04_approve() {
    run("approve")
}
#[test]
fn agy_r6_ap04_reject() {
    run("reject")
}
#[test]
fn agy_r6_ap04_rejects_untrusted_invocations() {
    for c in [
        "stale",
        "disconnect",
        "sensitive",
        "workspace",
        "wrongapp",
        "float",
        "rewrite",
        "range",
        "unknown",
        "subagent",
        "negative",
        "null",
        "outside",
        "duplicate",
        "extra",
        "fake",
    ] {
        run(c)
    }
}

#[test]
fn agy_r6_ap04_real_deadline() {
    run("timeout")
}
#[test]
#[cfg(target_os = "macos")]
fn agy_r6_ap04_shell_command() {
    run("shell");
    run("injected")
}

#[cfg(target_os = "macos")]
fn address(dir: &Path) -> PathBuf {
    use sha2::{Digest, Sha256};
    let helper = sibling(dir, "tuvis-agy-approval");
    let digest = Sha256::digest(helper.to_str().unwrap().as_bytes());
    let suffix: String = digest[..12].iter().map(|b| format!("{b:02x}")).collect();
    PathBuf::from(format!("/private/tmp/tuvis-ag-{}-{suffix}/ipc", unsafe {
        libc::geteuid()
    }))
}
#[cfg(target_os = "macos")]
fn fake_desktop(dir: &Path) {
    use std::io::Read;
    use std::os::unix::{fs::DirBuilderExt, net::UnixListener};
    let path = address(dir);
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(path.parent().unwrap())
        .unwrap();
    let server = UnixListener::bind(&path).unwrap();
    let mut origin = fixture(dir, "agy", "counterfeit").spawn().unwrap();
    let (mut stream, _) = server.accept().unwrap();
    // 伪造桌面试图发起握手。对方不应送来任何业务字段。
    let _ = stream.write_all(&[1; 24]);
    let mut first = [0; 1];
    match stream.read(&mut first) {
        Ok(0) => (),
        Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => (),
        _ => panic!("payload disclosed to counterfeit desktop"),
    }
    assert!(origin.wait().unwrap().success());
    std::fs::remove_file(&path).unwrap();
    std::fs::remove_dir(path.parent().unwrap()).unwrap();
}
#[test]
#[cfg(target_os = "macos")]
fn agy_r6_ap04_kernel_peer_and_image_replacement() {
    run("counterfeit");
    run("rogue");
    run("replaced");
}
#[test]
fn agy_r6_ap04_command_contract() {
    let base = if cfg!(windows) {
        Path::new(r"C:\Dev Projects")
    } else {
        Path::new("/Dev Projects")
    };
    let helper = sibling(base, "tuvis-agy-approval");
    let quote = if cfg!(windows) { '"' } else { '\'' };
    assert_eq!(
        bridge::helper_command(&helper),
        Some(format!("{quote}{}{quote}", helper.display()))
    );
    for bad in ["..", "dir;run", "$cmd", "foo'", "dir\n", "a%cmd%"] {
        assert!(bridge::helper_command(&sibling(&base.join(bad), "tuvis-agy-approval")).is_none());
    }
}
