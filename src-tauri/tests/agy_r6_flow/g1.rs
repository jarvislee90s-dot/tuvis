use super::*;

// 使用同一受控测试程序和 PID，令系统参数快照真正包含被测启动参数。
pub(super) fn with_launch_args() {
    use std::os::unix::process::CommandExt;
    if std::env::var_os("R6_G1_ARGS").is_some() {
        return;
    }
    let flags: &[&str] = match std::env::var("R6_CLIENT_CASE").as_deref() {
        Ok("g1-model") => &["--model=synthetic"],
        Ok("g1-file" | "g1-file-alone") => &["--settings", "unused.json"],
        Ok("g1-both" | "g1-other-file") => &["--settings=unused.json", "--model", "magpie/test"],
        Ok("g1-magpie" | "g1-magpie-connected") => &[
            "--settings=synthetic/magpie-settings.json",
            "--model",
            "magpie/test",
        ],
        Ok("g1-other-model") => &["--settings=magpie-settings.json", "--model=synthetic"],
        Ok("g1-unknown") => &["--settings=a", "--settings=b"],
        _ => return,
    };
    let error = Command::new(std::env::current_exe().unwrap())
        .args(std::env::args_os().skip(1))
        .arg("--")
        .args(flags)
        .env("R6_G1_ARGS", "1")
        .exec();
    panic!("影子参数装配失败 {error}");
}

fn check(case: &str, mode: &str) {
    let stages = run_mode(
        case,
        if case == "two_roots" { 2 } else { 1 },
        mode,
        |home| {
            assert!(!home.join("delivery.started").exists());
        },
    );
    assert!(stages.iter().any(|s| s == "g1.done"));
}

#[test]
fn agy_r6_t05_10_running_without_peer() {
    check("f1_auto", "g1-offline");
    check("f1_auto", "g1-uncertain");
}
#[test]
fn agy_r6_t06_11_launch_matrix() {
    for mode in [
        "g1-model",
        "g1-ready-164",
        "g1-file",
        "g1-both",
        "g1-unknown",
        "g1-file-alone",
        "g1-other-file",
        "g1-other-model",
        "g1-magpie",
        "g1-magpie-connected",
    ] {
        check("f1_auto", mode);
    }
}
#[test]
fn agy_r6_t06_11_launch_matrix_two_roots() {
    for mode in ["g1-twin-file", "g1-twin-both", "g1-twin-model"] {
        check("two_roots", mode);
    }
}
#[test]
fn agy_r6_t07_05_requesting_device() {
    check("f1_auto", "g1-device");
    check("f1_auto", "g1-repair");
}
#[test]
fn agy_r6_t07_05_requesting_device_old_ticket() {
    check("f1_auto", "g1-old");
}
