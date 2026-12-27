//! 隔离拷贝本测试程序作为父进程，真实 helper 与另一桌面进程分别写、读同一代际。
#![cfg(all(
    debug_assertions,
    feature = "agy-r6-harness",
    feature = "hook-listener",
    any(target_os = "macos", windows)
))]

use multi_agents_manager_lib::{
    monitor::{
        antigravity::statusline,
        hook_listener::{self, install_record, view},
    },
    r6_install as desktop,
};
use std::{
    env, fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

fn image(name: &str) -> String {
    format!("{}{}", name, env::consts::EXE_SUFFIX)
}
fn child(home: &Path, role: &str, name: &str) -> Command {
    let mut c = Command::new(home.join("test app").join(image(name)));
    c.current_dir(home)
        .args([
            "install_child",
            "--ignored",
            "--exact",
            "--nocapture",
            "--test-threads=1",
        ])
        .env("R6_INSTALL_ROLE", role);
    for key in ["HOME", "USERPROFILE", "TUVIS_HOME", "CFFIXED_USER_HOME"] {
        c.env(key, home);
    }
    for (key, sub) in [
        ("XDG_CONFIG_HOME", ".config"),
        ("XDG_CACHE_HOME", ".cache"),
        ("XDG_STATE_HOME", ".local/state"),
        ("XDG_DATA_HOME", ".local/share"),
        ("GEMINI_HOME", ".gemini"),
        ("ANTIGRAVITY_GEMINI_DIR", ".gemini"),
        ("APPDATA", "AppData/Roaming"),
        ("LOCALAPPDATA", "AppData/Local"),
    ] {
        c.env(key, home.join(sub));
    }
    c
}
fn run(cmd: &mut Command) {
    let mut p = cmd.spawn().unwrap();
    let until = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(status) = p.try_wait().unwrap() {
            assert!(status.success(), "isolated process failed");
            return;
        }
        if Instant::now() > until {
            let _ = p.kill();
            let _ = p.wait();
            panic!("isolated process timeout");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}
fn case(role: &str) {
    let dir = tempfile::Builder::new()
        .prefix("agy-r6-install-")
        .tempdir()
        .unwrap();
    let home = dir.path().join("home");
    let app = home.join("test app");
    fs::create_dir_all(&app).unwrap();
    let parent = app.join(image("agy"));
    fs::copy(env::current_exe().unwrap(), &parent).unwrap();
    fs::copy(&parent, app.join(image("desktop"))).unwrap();
    fs::copy(
        env!("CARGO_BIN_EXE_tuvis-hook-listener"),
        app.join(image("tuvis-hook-listener")),
    )
    .unwrap();
    run(&mut child(&home, role, "agy"));
}
fn start_listener(helper: &Path) -> std::process::Child {
    Command::new(helper)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}
fn listener(helper: &Path) {
    finish_listener(start_listener(helper));
}
fn finish_listener(mut p: std::process::Child) {
    p.stdin
        .take()
        .unwrap()
        .write_all(br#"{"conversation_id":"root-r6-install","agent_state":"idle","task_count":0}"#)
        .unwrap();
    let output = p.wait_with_output().unwrap();
    assert!(output.status.success() && output.stdout.is_empty() && output.stderr.is_empty());
}
fn config(home: &Path) -> PathBuf {
    home.join(".gemini/antigravity-cli/settings.json")
}
fn statusline_variant(
    base: &serde_json::Value,
    edit: impl FnOnce(&mut serde_json::Map<String, serde_json::Value>),
) -> Vec<u8> {
    let mut doc = base.clone();
    edit(doc["statusLine"].as_object_mut().unwrap());
    serde_json::to_vec_pretty(&doc).unwrap()
}
fn snapshot_value(key: &str) -> Option<String> {
    let db = multi_agents_manager_lib::database::connection::DB
        .lock()
        .unwrap();
    db.query_row("SELECT value FROM settings WHERE key=?1", [key], |row| {
        row.get(0)
    })
    .ok()
}

#[test]
#[ignore = "仅由本目标的隔离父进程调用"]
fn install_child() {
    let home = env::current_dir().unwrap();
    let role = env::var("R6_INSTALL_ROLE").unwrap();
    if role == "wrong_root" {
        assert!(!desktop::checked_root(&home));
        desktop::wrong_root(&home);
        println!("root_mismatch");
        return;
    }
    assert!(desktop::checked_root(&home), "root_mismatch");
    let events = hook_listener::default_events_dir();
    let installed = home.join(".tuvis/bin").join(image("tuvis-hook-listener"));
    let packaged = home.join("test app").join(image("tuvis-hook-listener"));
    if role == "reader" {
        desktop::startup(&home);
        let pid = env::var("R6_INSTALL_PID").unwrap().parse().unwrap();
        let p = view::process(pid).unwrap();
        let sid = format!("agy:cli:{}:{pid}:root-r6-install", view::seconds(p.born));
        let expected = env::var("R6_INSTALL_EXPECTED").unwrap();
        assert_eq!(
            desktop::stage(&sid).as_deref(),
            (expected == "yes").then_some("published")
        );
        if expected == "yes" {
            let rec = install_record::load(&events).unwrap();
            assert_ne!(rec.epoch, 0);
            assert!(desktop::stage(&sid.replace("root-r6-install", "root-r6-other")).is_none());
            assert!(desktop::stage(&sid.replace(":cli:", ":app:")).is_none());
            let slot = view::read(&events.join(view::view_slot(pid, p.born).unwrap())).unwrap();
            assert_eq!(slot["configEpoch"].as_u64(), Some(rec.epoch));
            assert_eq!(
                view::window_stage_generation(&events, pid, p.born),
                Some(rec.epoch)
            );
            assert!(statusline::read_view_frames(&events)
                .iter()
                .any(|f| f.pid == pid
                    && f.born == p.born
                    && f.frame.conversation_id == "root-r6-install"));
        }
        return;
    }
    if role == "untrusted" {
        let me = view::process(std::process::id()).unwrap();
        listener(&installed);
        assert!(!view::window_stage_file(&events, me.pid, me.born).exists());
        return;
    }
    let me = view::process(std::process::id()).unwrap();
    assert_eq!(me.exe.file_name().unwrap(), image("agy").as_str());
    assert!(me.exe.parent().unwrap().ends_with("test app"));
    #[cfg(windows)]
    assert!(me.born > 116444736000000000 && view::born_unix_ms(me.born) > 0);
    let stage = view::window_stage_file(&events, me.pid, me.born);
    let check = |expected: &str| {
        run(child(&home, "reader", "desktop")
            .env("R6_INSTALL_PID", me.pid.to_string())
            .env("R6_INSTALL_EXPECTED", expected))
    };
    run(child(&home, "wrong_root", "desktop").env("TUVIS_HOME", home.join("split")));
    assert!(!home.join(".tuvis").exists());
    fs::create_dir_all(installed.parent().unwrap()).unwrap();
    fs::copy(&packaged, &installed).unwrap();
    let cfg = config(&home);
    fs::create_dir_all(cfg.parent().unwrap()).unwrap();
    fs::write(&cfg, br#"{"sharedServer":"attach","theme":"dark"}"#).unwrap();
    if role == "snapshot_failure" {
        let conn = &multi_agents_manager_lib::database::connection::DB;
        conn.lock().unwrap().execute_batch("CREATE TEMP TRIGGER fail_snapshot BEFORE INSERT ON settings WHEN NEW.key LIKE 'antigravity.statusline.snapshot.v1:%' BEGIN SELECT RAISE(FAIL, 'reject snapshot'); END;").unwrap();
        for _ in 0..2 {
            assert!(!desktop::try_configure(&home));
            let value: serde_json::Value =
                serde_json::from_slice(&fs::read(&cfg).unwrap()).unwrap();
            assert!(
                value.get("statusLine").is_none(),
                "unowned statusLine left after snapshot failure"
            );
            assert_eq!(value["theme"], "dark");
            assert!(install_record::load(&events).is_none());
        }
        assert_eq!(desktop::try_repair(&home, false), (false, false));
        let value: serde_json::Value = serde_json::from_slice(&fs::read(&cfg).unwrap()).unwrap();
        assert!(value.get("statusLine").is_none());
        assert_eq!(desktop::try_repair(&home, true), (false, false));
        let value: serde_json::Value = serde_json::from_slice(&fs::read(&cfg).unwrap()).unwrap();
        assert_eq!(value["statusLine"]["command"], "user");
        return;
    }
    if role == "record_error" || role == "repair_error" {
        let record = view::install_record_file(&events);
        fs::create_dir_all(record.parent().unwrap()).unwrap();
        let lock = record.with_extension("lock");
        fs::create_dir(&lock).unwrap();
        if role == "record_error" {
            assert!(
                !desktop::try_configure(&home),
                "intent committed without installation"
            );
        } else {
            assert_eq!(
                desktop::try_repair(&home, false),
                (false, false),
                "repair reported success without installation"
            );
        }
        assert!(install_record::load(&events).is_none());
        fs::remove_dir(&lock).unwrap();
        fs::write(&record, b"{").unwrap();
        assert!(!desktop::try_configure(&home));
        assert_eq!(fs::read(&record).unwrap(), b"{");
        assert_eq!(desktop::try_repair(&home, false).0, true);
        assert!(install_record::load(&events).is_some());
        return;
    }
    desktop::configure(&home);
    let first = install_record::load(&events).unwrap();
    let original = fs::read(&cfg).unwrap();
    let fingerprint = install_record::file_fingerprint(&cfg).unwrap();
    match role.as_str() {
        "helper_swap" | "snapshot_removed" => {
            listener(&installed);
            check("yes");
            #[cfg(target_os = "macos")]
            assert_eq!(desktop::facts_epoch(&home), Some(first.epoch));
            if role == "helper_swap" {
                fs::copy(env::current_exe().unwrap(), &installed).unwrap();
            } else {
                let key = format!(
                    "antigravity.statusline.snapshot.v1:{}",
                    installed.to_string_lossy()
                );
                multi_agents_manager_lib::database::connection::DB
                    .lock()
                    .unwrap()
                    .execute("DELETE FROM settings WHERE key=?1", [key])
                    .unwrap();
            }
            #[cfg(target_os = "macos")]
            assert!(desktop::facts_epoch(&home).is_none(), "stale trusted epoch");
            check("no");
            assert_eq!(install_record::load(&events).unwrap(), first);
            assert_eq!(fs::read(&cfg).unwrap(), original);
            assert_eq!(statusline::read_view_frames(&events).len(), 1);
            let root = "root-r6-install";
            let transcript = home
                .join(".gemini/antigravity-cli/brain")
                .join(root)
                .join(".system_generated/logs/transcript.jsonl");
            fs::create_dir_all(transcript.parent().unwrap()).unwrap();
            fs::write(transcript,br#"{"type":"USER_INPUT","source":"USER_EXPLICIT","status":"DONE","step_index":1,"content":"test"}
{"type":"PLANNER_RESPONSE","status":"DONE","step_index":2,"content":"reply"}
"#).unwrap();
            for born in [first.installed_at_ms - 1, first.installed_at_ms + 1] {
                assert_eq!(
                    desktop::missing_window(&home, root, born),
                    "Unknown",
                    "invalid ownership must not classify a window"
                );
            }
        }
        "restore_race" => {
            desktop::restore(&home, true);
            assert_eq!(
                install_record::load(&events)
                    .map(|v| v.install_id)
                    .as_deref(),
                Some("replacement")
            );
        }
        "restore_lock" => {
            listener(&installed);
            check("yes");
            let lock = view::install_record_file(&events).with_extension("lock");
            let file = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(lock)
                .unwrap();
            fs2::FileExt::lock_exclusive(&file).unwrap();
            assert!(
                !desktop::restore(&home, false),
                "restore failure must surface"
            );
            assert!(
                !desktop::try_configure(&home),
                "reconfiguration under same lock must fail"
            );
            #[cfg(target_os = "macos")]
            assert_eq!(
                desktop::facts_epoch(&home),
                None,
                "old installation must not match replacement snapshot"
            );
            check("no");
            drop(file);
            check("no");
            let rebound = install_record::load(&events).unwrap();
            assert_ne!(rebound.epoch, first.epoch);
            assert!(desktop::try_configure(&home));
            assert!(desktop::try_repair(&home, false).0);
            assert_eq!(install_record::load(&events).unwrap(), rebound);
            check("no");
            listener(&installed);
            check("yes");
        }
        "turn" => {
            let root = "root-r6-install";
            let file = home
                .join(".gemini/antigravity-cli/brain")
                .join(root)
                .join(".system_generated/logs/transcript.jsonl");
            let check = |expected: &str| {
                assert_eq!(
                    desktop::missing_window(&home, root, first.installed_at_ms + 1),
                    expected
                )
            };
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            let user = r#"{"type":"USER_INPUT","source":"USER_EXPLICIT","status":"DONE","step_index":1,"content":"test"}"#;
            let answer =
                r#"{"type":"PLANNER_RESPONSE","status":"DONE","step_index":2,"content":"reply"}"#;
            fs::write(&file, format!("{user}\n")).unwrap();
            check("Connecting");
            fs::write(&file, format!("{user}\n{answer}\n")).unwrap();
            check("ObserverMissing");
            for txt in [
                format!("{user}\n{{"),
                format!("{}\n{answer}\n", user.replace("test", "")),
                format!("{user}\n{}\n", answer.replace("reply", "")),
                format!("{user}\n{}", answer),
                "{bad}\n".into(),
            ] {
                fs::write(&file, txt).unwrap();
                check("Unknown");
            }
            fs::remove_file(&file).unwrap();
            check("Unknown");
            assert_eq!(
                desktop::missing_window(&home, root, first.installed_at_ms - 1),
                "OldWindow"
            );
        }
        "migrate" => {
            // 同一套真实 R5 格式记录和快照，升级补绑定时保留可证的生效时间和原代际。
            let key = format!(
                "antigravity.statusline.snapshot.v1:{}",
                installed.to_string_lossy()
            );
            {
                let db = multi_agents_manager_lib::database::connection::DB
                    .lock()
                    .unwrap();
                let raw: String = db
                    .query_row("SELECT value FROM settings WHERE key=?1", [&key], |row| {
                        row.get(0)
                    })
                    .unwrap();
                let mut old: serde_json::Value = serde_json::from_str(&raw).unwrap();
                assert_eq!(
                    old.as_object_mut().unwrap().remove("requiresBinding"),
                    Some(true.into())
                );
                db.execute(
                    "UPDATE settings SET value=?1 WHERE key=?2",
                    [old.to_string(), key],
                )
                .unwrap();
            }
            let mut legacy = first.clone();
            legacy.snapshot_id = None;
            install_record::save(&events, &legacy).unwrap();
            desktop::startup(&home);
            assert_eq!(install_record::load(&events).unwrap(), first);
            install_record::remove(&events);
            assert!(install_record::load(&events).is_none());
            assert_eq!(desktop::window(&home, Some(1), false), "Unknown");
            assert!(
                install_record::load(&events).is_none(),
                "read must not backfill"
            );
            run(child(&home, "wrong_root", "desktop").env("TUVIS_HOME", home.join("split")));
            assert!(install_record::load(&events).is_none());
            let slow = start_listener(&installed);
            let before = view::process(slow.id()).unwrap();
            while chrono::Utc::now().timestamp_millis() <= view::born_unix_ms(before.born) {
                std::thread::sleep(Duration::from_millis(2));
            }
            desktop::startup(&home);
            listener(&installed);
            let current = fs::read(&stage).unwrap();
            let slot = events.join(view::view_slot(me.pid, me.born).unwrap());
            let published = fs::read(&slot).unwrap();
            finish_listener(slow);
            assert_eq!(
                fs::read(&stage).unwrap(),
                current,
                "late helper must not overwrite stage"
            );
            assert_eq!(
                fs::read(&slot).unwrap(),
                published,
                "late helper must not overwrite frame"
            );
            assert_eq!(
                view::read_window_stage(&events, me.pid, me.born).as_deref(),
                Some("published")
            );
            let migrated =
                install_record::load(&events).expect("upgrade must migrate owned R5 settings");
            assert_eq!(
                migrated.installed_at_ms, 0,
                "unknown original effective time"
            );
            let observed = migrated.migrated_at_ms.unwrap();
            assert_eq!(desktop::window(&home, Some(1), false), "Unknown");
            assert_eq!(
                desktop::window(&home, Some(observed + 1), true),
                "ObserverMissing"
            );
            assert_eq!(
                desktop::window(&home, Some(observed + 1), false),
                "Connecting"
            );
            assert_eq!(fs::read(&cfg).unwrap(), original);
            assert_eq!(install_record::file_fingerprint(&cfg).unwrap(), fingerprint);
            check("yes");
            desktop::startup(&home);
            assert_eq!(install_record::load(&events).unwrap(), migrated);
            run(&mut child(&home, "untrusted", "desktop"));
        }
        "empty_type" => {
            let base: serde_json::Value = serde_json::from_slice(&original).unwrap();
            assert_eq!(base["statusLine"]["stack_with_default"], true);
            assert!(base["statusLine"].get("type").is_none());
            #[cfg(target_os = "macos")]
            assert_eq!(desktop::facts_epoch(&home), Some(first.epoch));

            let empty_type = statusline_variant(&base, |sl| {
                sl.insert("type".into(), "".into());
            });
            assert_ne!(empty_type, original, "fixture must add empty type");
            let snapshot_key = format!(
                "antigravity.statusline.snapshot.v1:{}",
                installed.to_string_lossy()
            );
            fs::write(&cfg, &empty_type).unwrap();

            // 正例：已知等效空 type 不改写配置、不换代，helper 帧仍被认领。
            listener(&installed);
            check("yes");
            #[cfg(target_os = "macos")]
            assert_eq!(desktop::facts_epoch(&home), Some(first.epoch));
            assert_eq!(fs::read(&cfg).unwrap(), empty_type);
            assert_eq!(install_record::load(&events).unwrap(), first);

            // 安装幂等：带已知等效空 type 时不得重写配置。
            assert_eq!(
                statusline::install_statusline_in_file(&cfg, &installed, cfg!(windows)).unwrap(),
                statusline::StatusLineInstallOutcome::AlreadyManaged { updated: false }
            );
            assert_eq!(fs::read(&cfg).unwrap(), empty_type);
            assert_eq!(install_record::load(&events).unwrap(), first);

            // 有效快照修复：已有合法快照 + 空 type 的显式修复必须成功且不写配置/快照/记录。
            let snapshot_before: String =
                snapshot_value(&snapshot_key).expect("snapshot before repair");
            assert!(
                desktop::try_repair(&home, false).0,
                "repair must succeed when valid snapshot and empty type coexist"
            );
            assert_eq!(fs::read(&cfg).unwrap(), empty_type);
            assert_eq!(install_record::load(&events).unwrap(), first);
            assert_eq!(
                snapshot_value(&snapshot_key).as_deref(),
                Some(snapshot_before.as_str()),
                "repair must leave valid snapshot unchanged"
            );
            #[cfg(target_os = "macos")]
            assert_eq!(desktop::facts_epoch(&home), Some(first.epoch));

            // 无关根级重复键：theme 重复不得影响 statusLine 认领与健康状态。
            {
                let text = String::from_utf8(empty_type.clone()).unwrap();
                let theme_needle = "\"theme\": \"dark\"";
                assert_eq!(text.matches(theme_needle).count(), 1);
                let duplicate_theme = text
                    .replacen(
                        theme_needle,
                        "\"theme\": \"dark\",\n  \"theme\": \"light\"",
                        1,
                    )
                    .into_bytes();
                fs::write(&cfg, &duplicate_theme).unwrap();
                check("yes");
                #[cfg(target_os = "macos")]
                assert_eq!(desktop::facts_epoch(&home), Some(first.epoch));
                assert_eq!(fs::read(&cfg).unwrap(), duplicate_theme);
                assert_eq!(install_record::load(&events).unwrap(), first);
                assert_eq!(
                    statusline::statusline_config_state_in_file(&cfg, &installed),
                    statusline::StatusLineConfigState::Managed,
                    "unrelated duplicate root key must keep statusLine managed"
                );
                let snapshot_before_dup: String =
                    snapshot_value(&snapshot_key).expect("snapshot before duplicate theme restore");
                assert!(
                    !desktop::restore(&home, false),
                    "restore must reject config with unrelated duplicate root key"
                );
                assert_eq!(
                    fs::read(&cfg).unwrap(),
                    duplicate_theme,
                    "rejected restore must preserve duplicate root key config bytes"
                );
                assert_eq!(
                    snapshot_value(&snapshot_key).as_deref(),
                    Some(snapshot_before_dup.as_str()),
                    "rejected restore must leave snapshot unchanged after duplicate root key"
                );
                assert_eq!(install_record::load(&events).unwrap(), first);
                fs::write(&cfg, &empty_type).unwrap();
            }

            // 根级重复 statusLine 键仍必须拒绝，防回归。
            {
                let command_json =
                    serde_json::to_string(base["statusLine"]["command"].as_str().unwrap()).unwrap();
                let duplicate_root = format!(
                    "{{\"sharedServer\":\"attach\",\"statusLine\":{{\"command\":{command_json},\"stack_with_default\":true,\"type\":\"\"}},\"statusLine\":{{\"command\":{command_json},\"stack_with_default\":true}},\"theme\":\"dark\"}}"
                )
                .into_bytes();
                fs::write(&cfg, &duplicate_root).unwrap();
                check("no");
                #[cfg(target_os = "macos")]
                assert_eq!(
                    desktop::facts_epoch(&home),
                    None,
                    "duplicate root statusLine key must not be claimed"
                );
                assert_eq!(fs::read(&cfg).unwrap(), duplicate_root);
                assert_eq!(install_record::load(&events).unwrap(), first);
                assert!(
                    !desktop::restore(&home, false),
                    "restore must reject duplicate root statusLine key"
                );
                assert_eq!(fs::read(&cfg).unwrap(), duplicate_root);
                fs::write(&cfg, &empty_type).unwrap();
            }

            // 通用写入器拒绝根级重复键：不得覆盖并折叠无关重复键配置。
            {
                let duplicate_theme_no_statusline =
                    br#"{"sharedServer":"attach","theme":"dark","theme":"light"}"#.to_vec();
                fs::write(&cfg, &duplicate_theme_no_statusline).unwrap();
                let outcome =
                    statusline::install_statusline_in_file(&cfg, &installed, cfg!(windows));
                assert!(
                    outcome.is_err(),
                    "install must reject duplicate root keys instead of rewriting"
                );
                assert_eq!(
                    fs::read(&cfg).unwrap(),
                    duplicate_theme_no_statusline,
                    "rejected install must preserve duplicate-key config bytes"
                );
                fs::write(&cfg, &empty_type).unwrap();
            }

            // 重复 JSON 键：先 "type":"x" 再 "type":"" 不得因解析折叠被当成已知等效。
            let empty_text = String::from_utf8(empty_type.clone()).unwrap();
            let needle = "\"type\": \"\"";
            assert_eq!(empty_text.matches(needle).count(), 1);
            let duplicate_type = empty_text
                .replacen(needle, "\"type\": \"x\",\n    \"type\": \"\"", 1)
                .into_bytes();
            fs::write(&cfg, &duplicate_type).unwrap();
            check("no");
            #[cfg(target_os = "macos")]
            assert_eq!(
                desktop::facts_epoch(&home),
                None,
                "duplicate type key must not be claimed as a trusted install"
            );
            assert_eq!(
                fs::read(&cfg).unwrap(),
                duplicate_type,
                "duplicate type key must leave config bytes untouched"
            );
            assert_eq!(
                install_record::load(&events).unwrap(),
                first,
                "duplicate type key must leave install record untouched"
            );
            assert!(
                !desktop::restore(&home, false),
                "restore must reject duplicate type key"
            );
            assert_eq!(
                fs::read(&cfg).unwrap(),
                duplicate_type,
                "rejected restore must leave duplicate type config bytes untouched"
            );

            // 负例：任何不在核准窄等效范围内的变体都不得被认领或改写。
            let statusline_non_object = {
                let mut doc = base.clone();
                doc["statusLine"] = serde_json::json!("not-an-object");
                serde_json::to_vec_pretty(&doc).unwrap()
            };
            let negatives: Vec<(&str, Vec<u8>)> = vec![
                (
                    "different_command",
                    statusline_variant(&base, |sl| {
                        sl.insert("command".into(), "/other/statusline".into());
                    }),
                ),
                (
                    "command_other_with_empty_type",
                    statusline_variant(&base, |sl| {
                        sl.insert("command".into(), "/other/statusline".into());
                        sl.insert("type".into(), "".into());
                    }),
                ),
                (
                    "stack_with_default_false",
                    statusline_variant(&base, |sl| {
                        sl.insert("stack_with_default".into(), false.into());
                    }),
                ),
                (
                    "stack_false_with_empty_type",
                    statusline_variant(&base, |sl| {
                        sl.insert("stack_with_default".into(), false.into());
                        sl.insert("type".into(), "".into());
                    }),
                ),
                (
                    "empty_type_missing_stack",
                    statusline_variant(&base, |sl| {
                        sl.remove("stack_with_default");
                        sl.insert("type".into(), "".into());
                    }),
                ),
                (
                    "type_nonempty",
                    statusline_variant(&base, |sl| {
                        sl.insert("type".into(), "x".into());
                    }),
                ),
                (
                    "type_null",
                    statusline_variant(&base, |sl| {
                        sl.insert("type".into(), serde_json::Value::Null);
                    }),
                ),
                (
                    "type_number",
                    statusline_variant(&base, |sl| {
                        sl.insert("type".into(), 42.into());
                    }),
                ),
                (
                    "extra_key",
                    statusline_variant(&base, |sl| {
                        sl.insert("extra".into(), true.into());
                    }),
                ),
                (
                    "empty_type_extra_key",
                    statusline_variant(&base, |sl| {
                        sl.insert("type".into(), "".into());
                        sl.insert("extra".into(), true.into());
                    }),
                ),
                ("statusline_non_object", statusline_non_object),
            ];
            for (name, bytes) in &negatives {
                fs::write(&cfg, bytes).unwrap();
                check("no");
                #[cfg(target_os = "macos")]
                assert_eq!(
                    desktop::facts_epoch(&home),
                    None,
                    "{name} must not be claimed as a trusted install"
                );
                assert_eq!(
                    fs::read(&cfg).unwrap(),
                    *bytes,
                    "{name} must leave config bytes untouched"
                );
                assert_eq!(
                    install_record::load(&events).unwrap(),
                    first,
                    "{name} must leave install record untouched"
                );
            }

            // 恢复快照绑定：快照命令被篡改或安装记录快照代际不匹配时必须拒绝恢复。
            let original_snapshot: String = {
                let db = multi_agents_manager_lib::database::connection::DB
                    .lock()
                    .unwrap();
                db.query_row(
                    "SELECT value FROM settings WHERE key=?1",
                    [snapshot_key.as_str()],
                    |row| row.get(0),
                )
                .unwrap()
            };
            let mut tampered_snapshot: serde_json::Value =
                serde_json::from_str(&original_snapshot).unwrap();
            tampered_snapshot["written"]["command"] = "/other/helper".into();
            let tampered_raw = tampered_snapshot.to_string();
            {
                let db = multi_agents_manager_lib::database::connection::DB
                    .lock()
                    .unwrap();
                db.execute(
                    "UPDATE settings SET value=?1 WHERE key=?2",
                    [tampered_raw.as_str(), snapshot_key.as_str()],
                )
                .unwrap();
            }
            let mut tampered_cfg = base.clone();
            let mut tampered_line = tampered_snapshot["written"].as_object().unwrap().clone();
            tampered_line.insert("type".into(), "".into());
            tampered_cfg["statusLine"] = serde_json::Value::Object(tampered_line);
            let tampered_cfg_bytes = serde_json::to_vec_pretty(&tampered_cfg).unwrap();
            fs::write(&cfg, &tampered_cfg_bytes).unwrap();
            assert!(
                !desktop::restore(&home, false),
                "restore must reject snapshot with altered command"
            );
            assert_eq!(
                fs::read(&cfg).unwrap(),
                tampered_cfg_bytes,
                "rejected restore must leave tampered snapshot config bytes untouched"
            );
            assert_eq!(install_record::load(&events).unwrap(), first);
            {
                let db = multi_agents_manager_lib::database::connection::DB
                    .lock()
                    .unwrap();
                db.execute(
                    "UPDATE settings SET value=?1 WHERE key=?2",
                    [original_snapshot.as_str(), snapshot_key.as_str()],
                )
                .unwrap();
            }
            fs::write(&cfg, &empty_type).unwrap();

            let mut tampered_record = first.clone();
            tampered_record.snapshot_id =
                first.snapshot_id.as_ref().map(|id| format!("{id}-other"));
            assert_ne!(tampered_record.snapshot_id, first.snapshot_id);
            install_record::save(&events, &tampered_record).unwrap();
            assert!(
                !desktop::restore(&home, false),
                "restore must reject install record with mismatched snapshot binding"
            );
            assert_eq!(
                fs::read(&cfg).unwrap(),
                empty_type,
                "rejected restore must leave config bytes untouched after record mismatch"
            );
            install_record::save(&events, &first).unwrap();
            assert_eq!(install_record::load(&events).unwrap(), first);

            // 新版 requiresBinding 快照无安装记录时不得恢复。
            install_record::remove(&events);
            assert!(install_record::load(&events).is_none());
            fs::write(&cfg, &empty_type).unwrap();
            let snapshot_before_no_record: String =
                snapshot_value(&snapshot_key).expect("snapshot before record removal");
            let snapshot_doc: serde_json::Value =
                serde_json::from_str(&snapshot_before_no_record).unwrap();
            assert_eq!(snapshot_doc["requiresBinding"], true);
            assert!(
                !desktop::restore(&home, false),
                "restore must reject requiresBinding snapshot without install record"
            );
            assert_eq!(
                fs::read(&cfg).unwrap(),
                empty_type,
                "recordless restore must leave config bytes untouched"
            );
            assert_eq!(
                snapshot_value(&snapshot_key).as_deref(),
                Some(snapshot_before_no_record.as_str()),
                "recordless restore must leave snapshot untouched"
            );
            install_record::save(&events, &first).unwrap();
            assert_eq!(install_record::load(&events).unwrap(), first);

            // 损坏安装记录：恢复必须拒绝且不得删除状态行/快照。
            let record_file = view::install_record_file(&events);
            let record_bytes = fs::read(&record_file).unwrap();
            fs::write(&record_file, b"{").unwrap();
            assert!(install_record::load(&events).is_none());
            fs::write(&cfg, &empty_type).unwrap();
            let snapshot_before_corrupt: String =
                snapshot_value(&snapshot_key).expect("snapshot before corrupt record");
            assert!(
                !desktop::restore(&home, false),
                "restore must reject corrupt install record"
            );
            assert_eq!(
                fs::read(&cfg).unwrap(),
                empty_type,
                "corrupt install record restore must leave config bytes untouched"
            );
            assert_eq!(
                snapshot_value(&snapshot_key).as_deref(),
                Some(snapshot_before_corrupt.as_str()),
                "corrupt install record restore must leave snapshot untouched"
            );
            fs::write(&record_file, &record_bytes).unwrap();
            assert_eq!(install_record::load(&events).unwrap(), first);

            // helper 指纹失配：恢复必须拒绝且不得写配置/快照/记录。
            let packaged_helper_bytes = fs::read(&packaged).unwrap();
            assert_eq!(fs::read(&installed).unwrap(), packaged_helper_bytes);
            fs::write(&cfg, &empty_type).unwrap();
            let snapshot_before_helper: String =
                snapshot_value(&snapshot_key).expect("snapshot before helper swap");
            fs::copy(env::current_exe().unwrap(), &installed).unwrap();
            assert_ne!(
                install_record::file_fingerprint(&installed),
                install_record::file_fingerprint(&packaged),
                "helper swap fixture must change fingerprint"
            );
            assert!(
                !desktop::restore(&home, false),
                "restore must reject mismatched helper fingerprint"
            );
            assert_eq!(
                fs::read(&cfg).unwrap(),
                empty_type,
                "helper mismatch restore must leave config bytes untouched"
            );
            assert_eq!(
                snapshot_value(&snapshot_key).as_deref(),
                Some(snapshot_before_helper.as_str()),
                "helper mismatch restore must leave snapshot untouched"
            );
            assert_eq!(install_record::load(&events).unwrap(), first);
            fs::write(&installed, &packaged_helper_bytes).unwrap();
            assert_eq!(fs::read(&installed).unwrap(), packaged_helper_bytes);

            // 恢复保护：用户修改形态拒绝恢复且不改字节；已知等效空 type 可恢复。
            let user_modified = statusline_variant(&base, |sl| {
                sl.insert("type".into(), "x".into());
            });
            fs::write(&cfg, &user_modified).unwrap();
            assert!(
                !desktop::restore(&home, false),
                "restore must refuse user-modified statusLine"
            );
            assert_eq!(fs::read(&cfg).unwrap(), user_modified);
            assert_eq!(install_record::load(&events).unwrap(), first);

            fs::write(&cfg, &empty_type).unwrap();
            assert!(
                desktop::restore(&home, false),
                "restore must accept known-equivalent empty type"
            );
            let restored: serde_json::Value =
                serde_json::from_slice(&fs::read(&cfg).unwrap()).unwrap();
            assert!(
                restored.get("statusLine").is_none(),
                "statusLine must restore to pre-install snapshot"
            );
            assert_eq!(restored["sharedServer"], "attach");
            assert_eq!(restored["theme"], "dark");
            assert!(
                install_record::load(&events).is_none(),
                "restore must reconcile away install record"
            );

            // 缺快照修复不得替已知等效空 type 伪造快照或改写原值。
            fs::write(&cfg, &empty_type).unwrap();
            assert_eq!(
                desktop::try_repair(&home, false),
                (false, false),
                "repair without snapshot must not claim known-equivalent empty type"
            );
            assert_eq!(
                fs::read(&cfg).unwrap(),
                empty_type,
                "repair without snapshot must preserve original config bytes"
            );
            let snapshot_rows: i64 = {
                let db = multi_agents_manager_lib::database::connection::DB
                    .lock()
                    .unwrap();
                db.query_row(
                    "SELECT COUNT(*) FROM settings WHERE key=?1",
                    [snapshot_key.as_str()],
                    |row| row.get(0),
                )
                .unwrap()
            };
            assert_eq!(
                snapshot_rows, 0,
                "repair without snapshot must not fabricate snapshot row"
            );
        }
        "custom" => {
            desktop::configure(&home);
            assert_eq!(install_record::load(&events).unwrap(), first);
            listener(&installed);
            // 用另一份构建出的程序模拟升级后的随包身份，不运行替身。
            let current = fs::read(&packaged).unwrap();
            fs::copy(env::current_exe().unwrap(), &packaged).unwrap();
            desktop::startup(&home);
            assert_eq!(
                install_record::load(&events).unwrap(),
                first,
                "installed/bundled mismatch"
            );
            fs::copy(&packaged, &installed).unwrap();
            desktop::startup(&home);
            assert_ne!(
                install_record::load(&events).unwrap().epoch,
                first.epoch,
                "trusted helper changed"
            );
            check("no");
            fs::write(&packaged, &current).unwrap();
            fs::copy(&packaged, &installed).unwrap();
            desktop::startup(&home);
            let restored = install_record::load(&events).unwrap();
            assert_ne!(restored.epoch, first.epoch);
            let mut unrelated: serde_json::Value = serde_json::from_slice(&original).unwrap();
            unrelated["theme"] = "light".into();
            fs::write(&cfg, serde_json::to_vec(&unrelated).unwrap()).unwrap();
            desktop::startup(&home);
            assert_eq!(install_record::load(&events).unwrap(), restored);
            let custom = br#"{ "statusLine": {"command": "custom"}, "theme":"blue" }"#;
            fs::write(&cfg, custom).unwrap();
            install_record::remove(&events);
            desktop::startup(&home);
            assert_eq!(fs::read(&cfg).unwrap(), custom);
            assert!(install_record::load(&events).is_none());
            fs::write(&cfg, &original).unwrap();
            let db = &multi_agents_manager_lib::database::connection::DB;
            let key = format!(
                "antigravity.statusline.snapshot.v1:{}",
                installed.to_string_lossy()
            );
            let snapshot: String = db
                .lock()
                .unwrap()
                .query_row("SELECT value FROM settings WHERE key=?1", [&key], |row| {
                    row.get(0)
                })
                .unwrap();
            db.lock()
                .unwrap()
                .execute("DELETE FROM settings WHERE key=?1", [&key])
                .unwrap();
            desktop::startup(&home);
            assert!(
                install_record::load(&events).is_none(),
                "no ownership snapshot"
            );
            let mut conflict: serde_json::Value = serde_json::from_str(&snapshot).unwrap();
            conflict["written"]["stack_with_default"] = false.into();
            db.lock()
                .unwrap()
                .execute(
                    "INSERT INTO settings(key,value) VALUES (?1, ?2)",
                    [key, conflict.to_string()],
                )
                .unwrap();
            desktop::startup(&home);
            assert!(
                install_record::load(&events).is_none(),
                "snapshot/config mismatch"
            );
            assert_eq!(fs::read(&cfg).unwrap(), original);
        }
        "old_window" => {
            assert_eq!(
                desktop::window(&home, Some(first.installed_at_ms - 1), true),
                "OldWindow"
            );
            assert_eq!(
                desktop::window(&home, Some(first.installed_at_ms + 1), true),
                "ObserverMissing"
            );
            assert_eq!(
                desktop::window(&home, Some(first.installed_at_ms + 1), false),
                "Connecting"
            );

            listener(&installed);
            check("yes");
            assert_eq!(desktop::window(&home, None, false), "Unknown");
            let original = fs::read(&stage).unwrap();
            for (key, val) in [
                ("configEpoch", 0),
                ("ts", 1),
                ("pid", 1),
                ("born", 1),
                ("order", me.born),
                ("sourceOrder", me.born),
            ] {
                let mut doc: serde_json::Value = serde_json::from_slice(&original).unwrap();
                doc[key] = val.into();
                fs::write(&stage, serde_json::to_vec(&doc).unwrap()).unwrap();
                check("no");
            }
            fs::write(&stage, [original.clone(), vec![b' '; 4097]].concat()).unwrap();
            check("no");
            fs::write(&stage, b"{").unwrap();
            check("no");
            let other = stage.with_extension("outside");
            fs::write(&other, &original).unwrap();
            fs::remove_file(&stage).unwrap();
            #[cfg(unix)]
            std::os::unix::fs::symlink(&other, &stage).unwrap();
            #[cfg(windows)]
            std::os::windows::fs::symlink_file(&other, &stage).unwrap();
            check("no");
            let record = view::install_record_file(&events);
            let real = record.with_extension("real");
            fs::rename(&record, &real).unwrap();
            #[cfg(unix)]
            std::os::unix::fs::symlink(&real, &record).unwrap();
            #[cfg(windows)]
            std::os::windows::fs::symlink_file(&real, &record).unwrap();
            assert!(install_record::load(&events).is_none());
            desktop::startup(&home);
            assert!(
                record.symlink_metadata().unwrap().is_symlink(),
                "unsafe record never replaced"
            );
            fs::remove_file(&record).unwrap();
            fs::rename(&real, &record).unwrap();
            let managed = record.parent().unwrap();
            let outside = managed.with_file_name("outside");
            fs::rename(managed, &outside).unwrap();
            #[cfg(unix)]
            std::os::unix::fs::symlink(&outside, managed).unwrap();
            #[cfg(windows)]
            std::os::windows::fs::symlink_dir(&outside, managed).unwrap();
            assert!(install_record::load(&events).is_none());
            desktop::startup(&home);
            assert!(install_record::load(&events).is_none());
        }
        _ => unreachable!(),
    }
}

#[test]
fn agy_r6_t04_01_migrate() {
    case("migrate");
}
#[test]
fn agy_r6_t04_02_custom() {
    case("custom");
}
#[test]
fn agy_r6_t04_03_old_window() {
    case("old_window");
}
#[cfg(windows)]
#[test]
fn agy_r6_t04_04_windows_parent() {
    case("migrate");
    case("old_window");
}

#[test]
fn agy_r6_t04_fix1_snapshot_failure() {
    case("snapshot_failure");
}

#[test]
fn agy_r6_t04_fix1_record_error() {
    case("record_error");
}

#[test]
fn agy_r6_t04_fix1_repair_error() {
    case("repair_error");
}

#[test]
fn agy_r6_t04_fix1_helper_swap() {
    case("helper_swap");
}

#[test]
fn agy_r6_t04_fix1_snapshot_removed() {
    case("snapshot_removed");
}

#[test]
fn agy_r6_t04_fix1_restore_race() {
    case("restore_race");
}

#[test]
fn agy_r6_t04_fix1_restore_lock() {
    case("restore_lock");
}

#[test]
fn agy_r6_t04_fix1_turn() {
    case("turn");
}

#[test]
fn agy_r6_t04_05_empty_type_roundtrip() {
    case("empty_type");
}
