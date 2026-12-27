//! 独立开发构建。复制本目标及两个同版辅助程序，不接触真实服务或账号。
#[cfg(all(debug_assertions, target_os = "macos"))]
fn main() {
    use multi_agents_manager_lib::r6_harness::pretool;
    use std::{env, fs, process::Command};
    let exe = env::current_exe().unwrap();
    if exe.ends_with("tuvis") || exe.ends_with("agy") {
        return pretool::child();
    }
    let filters = env::args()
        .skip(1)
        .filter(|v| !v.starts_with("--"))
        .collect::<Vec<_>>();
    let mut ran = 0;
    for case in [
        "pc_browser_approve",
        "pc_browser_reject",
        "pc_default",
        "pc_approve",
        "pc_reject",
        "pc_race",
        "pc_http_loss",
        "pc_new_object",
        "pc_revoke",
        "pc_completed",
        "pc_expire",
        "approve",
        "reject",
        "wrong_step",
        "wrong_args",
        "wrong_id",
        "missing_step",
        "old_service",
        "missing_plan",
        "change_file",
        "service",
        "completed",
        "second_input",
        "duplicate",
        "revoke",
        "close",
        "disconnect",
        "plugins",
        "plugin_error",
        "plugin_timeout",
        "mutated_input",
        "wrong_kind",
        "during_revoke",
        "during_hidden",
        "during_service_change",
        "after_consumption",
        "post_before_close",
        "post_disconnect",
        "post_ack_loss",
        "post_http_loss",
        "post_restart",
        "post_new_object",
        "timeout",
    ] {
        // 浏览器须点名单例，整组与模糊过滤均不打开监听。
        if case.starts_with("pc_browser_") && !filters.iter().any(|v| v == case) {
            continue;
        }
        if !filters.is_empty()
            && !filters
                .iter()
                .any(|v| v == case || format!("agy_r6_ap05_{case}").starts_with(v))
        {
            continue;
        }
        ran += 1;
        let temp = tempfile::Builder::new()
            .prefix("agy-r6-pretool-")
            .tempdir()
            .unwrap();
        let home = temp.path().canonicalize().unwrap().join("home");
        let bin = home.join(".local/bin");
        fs::create_dir_all(&bin).unwrap();
        for name in ["tuvis", "agy"] {
            fs::copy(&exe, bin.join(name)).unwrap();
        }
        for (name, built) in [
            (
                "tuvis-hook-listener",
                env!("CARGO_BIN_EXE_tuvis-hook-listener"),
            ),
            (
                "tuvis-agy-approval",
                env!("CARGO_BIN_EXE_tuvis-agy-approval"),
            ),
        ] {
            let sibling = exe.with_file_name(name);
            fs::copy(
                if sibling.is_file() {
                    sibling
                } else {
                    built.into()
                },
                bin.join(name),
            )
            .unwrap();
        }
        let mut cmd = Command::new(bin.join("tuvis"));
        cmd.current_dir(&home)
            .env("PB_CASE", case)
            .env_remove("ANTIGRAVITY_APP_DATA_DIR");
        for name in ["HOME", "TUVIS_HOME", "CFFIXED_USER_HOME", "USERPROFILE"] {
            cmd.env(name, &home);
        }
        for name in ["GEMINI_HOME", "ANTIGRAVITY_GEMINI_DIR"] {
            cmd.env(name, home.join(".gemini"));
        }
        if case == "post_restart" {
            assert_eq!(cmd.status().unwrap().code(), Some(73));
            cmd.env("PB_CASE", "recover");
        }
        assert!(cmd.status().unwrap().success(), "AP05 {case}");
        println!("agy_r6_ap05_{case} passed");
    }
    assert!(ran > 0, "no AP05 case matched");
}
#[cfg(not(all(debug_assertions, target_os = "macos")))]
fn main() {}
