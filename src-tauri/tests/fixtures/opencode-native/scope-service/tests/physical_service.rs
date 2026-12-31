//! 独立验证合成服务搬迁后仍由真实小进程持有桥连接、HTTP 端点与原协议。
//! 仅对本测试临时目录及本测试创建的回环 socket 操作。
#![cfg(any(target_os = "macos", target_os = "linux"))]

use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

#[path = "../src/artifact.rs"]
mod artifact;
#[path = "../src/data.rs"]
mod data;
#[path = "../src/modes.rs"]
mod modes;

struct OwnedChild(Child);
impl Drop for OwnedChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn wait_for<T>(mut f: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(start.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn full_sha(path: &Path) -> [u8; 32] {
    let mut file = fs::File::open(path).unwrap();
    let mut hash = Sha256::new();
    let mut chunk = [0; 64 * 1024];
    loop {
        let n = file.read(&mut chunk).unwrap();
        if n == 0 {
            return hash.finalize().into();
        }
        hash.update(&chunk[..n]);
    }
}

fn process_path(pid: u32) -> PathBuf {
    let pid = sysinfo::Pid::from_u32(pid);
    let mut system = sysinfo::System::new();
    system.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[pid]), true);
    system
        .process(pid)
        .unwrap()
        .exe()
        .unwrap()
        .canonicalize()
        .unwrap()
}

#[cfg(target_os = "linux")]
fn bridge_peer_pid(stream: &UnixStream) -> u32 {
    let mut credentials: libc::ucred = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of_val(&credentials) as libc::socklen_t;
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut credentials as *mut libc::ucred).cast(),
            &mut len,
        )
    };
    assert_eq!(rc, 0);
    assert_eq!(len as usize, std::mem::size_of_val(&credentials));
    assert!(credentials.pid > 0);
    credentials.pid as u32
}

#[cfg(target_os = "macos")]
fn bridge_peer_pid(stream: &UnixStream) -> u32 {
    let mut pid: libc::pid_t = 0;
    let mut len = std::mem::size_of_val(&pid) as libc::socklen_t;
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_LOCAL,
            0x002, // LOCAL_PEERPID
            (&mut pid as *mut libc::pid_t).cast(),
            &mut len,
        )
    };
    assert_eq!(rc, 0);
    assert_eq!(len as usize, std::mem::size_of_val(&pid));
    assert!(pid > 0);
    pid as u32
}

fn next_line(stream: &mut BufReader<UnixStream>) -> Value {
    let mut line = String::new();
    assert!(stream.read_line(&mut line).unwrap() > 0);
    serde_json::from_str(&line).unwrap()
}

fn request(addr: SocketAddr, path: &str, data: Option<&Value>) -> Value {
    let mut tcp = TcpStream::connect(addr).unwrap();
    tcp.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let payload = data.map(Value::to_string).unwrap_or_default();
    let method = if data.is_some() { "POST" } else { "GET" };
    write!(tcp, "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{payload}", payload.len()).unwrap();
    tcp.flush().unwrap();
    let mut response = String::new();
    tcp.read_to_string(&mut response).unwrap();
    let (header, body) = response.split_once("\r\n\r\n").unwrap();
    assert!(header.starts_with("HTTP/1.1 200 "), "{header}");
    serde_json::from_str(body).unwrap()
}

#[test]
fn fixture_rejects_ordinary_cli_modes_before_opening_sockets() {
    let temp = tempfile::tempdir().unwrap();
    let binary = Path::new(env!("CARGO_BIN_EXE_tuvis-opencode-scope-fixture"));
    for mode in ["serve", "replace"] {
        let output = Command::new(binary)
            .arg(mode)
            .current_dir(temp.path())
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("unsupported fixture mode"));
        assert!(!temp.path().join("service.json").exists());
    }
}

#[test]
fn small_fixture_copy_preserves_full_image_digest() {
    let temp = tempfile::tempdir().unwrap();
    let source = Path::new(env!("CARGO_BIN_EXE_tuvis-opencode-scope-fixture"));
    let copied_image = temp.path().join("opencode");
    let length = fs::copy(source, &copied_image).unwrap();
    assert!(length > 0 && length <= artifact::MAX_SCOPE_FIXTURE_BYTES);
    let start = Instant::now();
    let expected = full_sha(source);
    assert_eq!(full_sha(&copied_image), expected);
    assert_eq!(full_sha(&copied_image), expected);
    println!(
        "small fixture bytes={length} three_full_hashes_ms={}",
        start.elapsed().as_millis()
    );
}

#[test]
fn real_scope_fixture_keeps_identity_bridge_and_protocol() {
    assert_eq!(data::e2_item()["sessionID"], data::SID);
    assert_eq!(data::inbox_attachment_item()["sessionID"], data::SID);
    for primary in [data::SID, data::CREATED_SID] {
        let temp = tempfile::Builder::new()
            .prefix("scope-f-")
            .tempdir_in("/tmp")
            .unwrap();
        let root = temp.path().canonicalize().unwrap();
        let project = root.join("project");
        fs::create_dir(&project).unwrap();
        fs::create_dir(root.join("bridge")).unwrap();
        if primary == data::CREATED_SID {
            fs::write(
                root.join("created-session"),
                primary.strip_prefix("ses_tuvis_").unwrap(),
            )
            .unwrap();
        }
        let binary = Path::new(env!("CARGO_BIN_EXE_tuvis-opencode-scope-fixture"));
        let exe = root.join("opencode");
        let copied = fs::copy(binary, &exe).unwrap();
        assert!(
            copied > 0 && copied <= artifact::MAX_SCOPE_FIXTURE_BYTES,
            "fixture size: {copied}"
        );
        let socket = root.join("bridge.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        listener.set_nonblocking(true).unwrap();
        fs::write(
            root.join("bridge/bridge.json"),
            json!({"socket":socket,"token":"scope-only-fixture"}).to_string(),
        )
        .unwrap();
        let service = OwnedChild(
            Command::new(&exe)
                .arg(modes::SCOPE_SERVE_MODE)
                .current_dir(&root)
                .spawn()
                .unwrap(),
        );
        let pid = service.0.id();
        let (mut bridge, _) = wait_for(|| listener.accept().ok());
        bridge.set_nonblocking(false).unwrap();
        bridge
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        assert_eq!(bridge_peer_pid(&bridge), pid);
        let actual = process_path(pid);
        assert_eq!(actual, exe);
        let start = Instant::now();
        assert_eq!(full_sha(binary), full_sha(&actual));
        println!(
            "fixture_live_sha_verified bytes={copied} two_full_hashes_ms={}",
            start.elapsed().as_millis()
        );

        let mut read = BufReader::new(bridge.try_clone().unwrap());
        let hello = next_line(&mut read);
        assert_eq!(hello["type"], "hello");
        assert_eq!(hello["protocol"], 2);
        assert_eq!(hello["token"], "scope-only-fixture");
        writeln!(
            bridge,
            "{}",
            json!({"type":"prepare","nonce":"scope-nonce"})
        )
        .unwrap();
        assert_eq!(
            next_line(&mut read),
            json!({"type":"ready","nonce":"scope-nonce"})
        );
        writeln!(bridge, "{}", json!({"type":"registered"})).unwrap();
        for (sid, allowed) in [(primary, true), ("ses_wrong_fixture", false)] {
            writeln!(
                bridge,
                "{}",
                json!({"sessionID":sid,"directory":project,"requestId":"scope-check"})
            )
            .unwrap();
            let reply = next_line(&mut read);
            assert_eq!(reply["type"], "confirm_session_result");
            assert_eq!(reply["requestId"], "scope-check");
            assert_eq!(reply["ok"], allowed);
        }

        let registered: Value =
            wait_for(|| serde_json::from_slice(&fs::read(root.join("service.json")).ok()?).ok());
        assert_eq!(registered["pid"], u64::from(pid));
        let url = url::Url::parse(registered["url"].as_str().unwrap()).unwrap();
        assert_eq!(url.host_str(), Some("127.0.0.1"));
        let addr: SocketAddr = ([127, 0, 0, 1], url.port().unwrap()).into();
        let info = request(addr, "/api/info", None);
        assert_eq!(info["pid"], u64::from(pid));
        let session = request(addr, &format!("/api/session/{primary}"), None);
        if primary == data::CREATED_SID {
            assert_eq!(session["data"]["id"], primary);
            assert_eq!(
                session["data"]["metadata"]["tuvisCreateRequest"],
                primary.strip_prefix("ses_tuvis_").unwrap()
            );
        } else {
            assert_eq!(session["id"], primary);
        }
        let prompt = json!({"id":"scope-fixture-message","text":"fixture only"});
        assert_eq!(
            request(
                addr,
                &format!("/api/session/{primary}/prompt"),
                Some(&prompt)
            )["id"],
            prompt["id"]
        );
        let readback = request(addr, &format!("/api/session/{primary}/message"), None);
        assert!(readback["data"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["id"] == prompt["id"]));
        assert_eq!(
            fs::read_to_string(root.join("writes"))
                .unwrap()
                .lines()
                .count(),
            1
        );
        let alternate = wait_for(|| {
            fs::read_to_string(root.join("alternate-port"))
                .ok()?
                .parse::<u16>()
                .ok()
        });
        let _alternate_connection =
            TcpStream::connect(SocketAddr::from(([127, 0, 0, 1], alternate))).unwrap();

        let replacement = OwnedChild(
            Command::new(&exe)
                .args([modes::SCOPE_REPLACE_MODE, "different"])
                .current_dir(&root)
                .spawn()
                .unwrap(),
        );
        let replacement_pid = replacement.0.id();
        assert_ne!(replacement_pid, pid);
        let new_port = wait_for(|| {
            fs::read_to_string(root.join("new-port"))
                .ok()?
                .parse::<u16>()
                .ok()
        });
        let new_info = request(([127, 0, 0, 1], new_port).into(), "/api/info", None);
        assert_eq!(new_info["pid"], u64::from(replacement_pid));
        assert_eq!(new_info["version"], "different");
        assert_eq!(process_path(replacement_pid), exe);
        assert_eq!(request(addr, "/api/info", None)["pid"], u64::from(pid));
        assert!(!root.join("replacement-content").exists());
    }
}
