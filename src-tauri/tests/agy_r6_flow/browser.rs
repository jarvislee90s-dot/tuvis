//! 只启动本次测试程序的副本。服务进程和应用进程由父测试独占回收。
use super::*;
#[path = "whole.rs"]
mod whole;

pub(super) fn readiness() {
    run("b14-read");
}

#[test]
#[ignore = "隔离浏览器，服务在场但 A 窗未连接"]
fn agy_r6_t14_00_without_peer() {
    run("g1-offline");
}

#[test]
#[ignore = "隔离浏览器，独立窗带实际 Magpie 参数"]
fn agy_r6_t14_00_magpie() {
    run("g1-magpie");
}

// 第一条连接属于始终在场的 B。A 两次接入都由同一个监听进程实际 accept，
// 首次仅在收到 A 的半关闭后释放服务端连接，再接受第二次接入。
pub(super) fn peer_cycle(listener: TcpListener, mut b: std::net::TcpStream) {
    use std::io::Write;
    for generation in [1, 2] {
        let (mut a, addr) = listener.accept().unwrap();
        assert!(addr.ip().is_loopback());
        a.write_all(&[generation]).unwrap();
        if generation == 1 {
            a.set_read_timeout(Some(Duration::from_secs(150))).unwrap();
            assert_eq!(a.read(&mut [0]).unwrap(), 0);
        } else {
            b.set_read_timeout(Some(Duration::from_secs(150))).unwrap();
            assert_eq!(b.read(&mut [0]).unwrap(), 0);
        }
    }
}

fn run(mode: &str) {
    let outer = std::path::PathBuf::from(std::env::var_os("TUVIS_P4_ROOT").unwrap());
    let home = outer.join("home");
    for key in ["HOME", "TUVIS_HOME", "CFFIXED_USER_HOME", "USERPROFILE"] {
        assert_eq!(std::env::var_os(key).unwrap(), home.as_os_str());
    }
    assert_eq!(
        std::env::temp_dir().canonicalize().unwrap(),
        outer.join("tmp").canonicalize().unwrap()
    );
    let root = tempfile::Builder::new()
        .prefix("agy-r6-")
        .tempdir()
        .unwrap();
    let root = root.path().canonicalize().unwrap();
    let home = root.join("home");
    let bin = home.join(".local/bin");
    fs::create_dir_all(&bin).unwrap();
    let exe = bin.join("agy");
    let parent = std::env::current_exe().unwrap();
    fs::copy(&parent, &exe).unwrap();
    let helper = if parent.file_name().unwrap() == "agy_r6_flow" {
        let helper = parent.with_file_name("tuvis-hook-listener");
        assert_eq!(helper.canonicalize().unwrap(), helper);
        helper
    } else {
        env!("CARGO_BIN_EXE_tuvis-hook-listener").into()
    };
    fs::copy(helper, bin.join("tuvis-hook-listener")).unwrap();
    let project = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap();
    // debug rust-embed 可能从工作目录按 ../dist-mobile 读取。
    let dist = project.join("dist-mobile");
    assert!(dist.join("mobile.html").is_file());
    std::os::unix::fs::symlink(dist, root.join("dist-mobile")).unwrap();
    let cmd = |test: &str, role: &str| {
        let mut cmd = Command::new(&exe);
        cmd.env_clear()
            .current_dir(&home)
            .args([
                "--exact",
                test,
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("TMPDIR", std::env::temp_dir())
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("TUVIS_HOME", &home)
            .env("CFFIXED_USER_HOME", &home)
            .env("GEMINI_HOME", home.join(".gemini"))
            .env("ANTIGRAVITY_GEMINI_DIR", home.join(".gemini"))
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_CACHE_HOME", home.join(".cache"))
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env("XDG_STATE_HOME", home.join(".local/state"))
            .env("R6_CHILD", role)
            .env("R6_WINDOWS", "2")
            .env("R6_CLIENT_CASE", mode)
            .env(
                "R6_BROWSER",
                if mode == "b14-whole" {
                    "whole"
                } else {
                    "read-only"
                },
            )
            .stdin(Stdio::null())
            .stdout(Stdio::piped());
        cmd
    };
    let mut service = Owned(
        cmd("shadow_service", "service")
            .env("R6_TWINS", "1")
            .spawn()
            .unwrap(),
    );
    let addr: SocketAddr = lines(&mut service.0)
        .recv_timeout(Duration::from_secs(15))
        .unwrap()
        .parse()
        .unwrap();
    assert!(addr.ip().is_loopback() && addr.port() != 0);
    let mut app = Owned(
        cmd("shadow_case", "two_roots")
            .env("R6_PEER", addr.to_string())
            .env("R6_SERVICE", service.0.id().to_string())
            .env("PW", std::env::var_os("PW").unwrap())
            .env("B14_OUTPUT", std::env::var_os("B14_OUTPUT").unwrap())
            .spawn()
            .unwrap(),
    );
    let rx = lines(&mut app.0);
    let due = Instant::now() + Duration::from_secs(150);
    let mut closed = false;
    while Instant::now() < due {
        match rx.recv_timeout(due.saturating_duration_since(Instant::now())) {
            Ok(line) if line.starts_with("b14.") => {
                println!("{line}");
                closed |= line == "b14.closed";
            }
            Ok(_) => (),
            Err(_) => break,
        }
    }
    assert!(Instant::now() < due && app.0.wait().unwrap().success() && closed);
    drop(service);
    assert!(std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(250)).is_err());
}
