use super::*;
use std::fs;

#[test]
fn agy_r6_ap03_frozen_sources_exclude_customizations_and_changed_objects() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().canonicalize().unwrap();
    let workspace = home.join("repo/project");
    fs::create_dir_all(&workspace).unwrap();
    fs::create_dir_all(home.join(".gemini/config")).unwrap();
    fs::create_dir_all(home.join("repo/.jj")).unwrap();
    let file = workspace.join("demo.txt");
    fs::write(&file, "sample").unwrap();
    let initial = sources::freeze(&home, &file).expect("ordinary controlled file");
    for relative in [
        "repo/.gemini/config.json",
        "repo/.agents/hooks.json",
        "repo/.agent/plugins.json",
        "repo/_agents/plugins/installed",
        "repo/project/_agent/hooks.json",
        ".gemini/config/plugins.json",
        ".gemini/config/plugins/plugin",
    ] {
        let path = home.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "{}").unwrap();
        assert!(sources::freeze(&home, &file).is_err(), "unexpected source");
        fs::remove_file(&path).unwrap();
    }
    fs::hard_link(&file, workspace.join("other.txt")).unwrap();
    assert!(sources::freeze(&home, &file).is_err());
    fs::remove_file(workspace.join("other.txt")).unwrap();
    fs::rename(&file, workspace.join("old.txt")).unwrap();
    fs::write(&file, "sample").unwrap();
    assert!(sources::freeze(&home, &file).unwrap() != initial);
    #[cfg(unix)]
    {
        let link = workspace.join(".agents");
        std::os::unix::fs::symlink(&home, &link).unwrap();
        assert!(sources::freeze(&home, &file).is_err());
    }
}

#[test]
fn agy_r6_ap03_paired_device_generation_and_takeover_are_independent_of_send() {
    let mem = crate::remote::pairing::DeviceStore::memory();
    mem.with(|conn| {
        let now = chrono::Utc::now().timestamp_millis();
        conn.execute(
            "INSERT INTO remote_devices(id,first_paired_at,last_seen_at) VALUES ('d',42,?1)",
            [now],
        )
        .unwrap();
        settings::try_set_setting_conn(conn, "remote.host_id", "host").unwrap();
        setup::write_takeover_enabled(conn, true).unwrap();
        assert!(pairing(conn, "", "host", now).is_err());
        assert!(pairing(conn, "d", "other", now).is_err());
        assert_eq!(pairing(conn, "d", "host", now), Ok(42));
        assert!(setup::read_dev_grant(conn).is_none());
        setup::write_takeover_enabled(conn, false).unwrap();
        assert!(pairing(conn, "d", "host", now).is_err());
        setup::write_takeover_enabled(conn, true).unwrap();
        let key = ledger::device_key("d");
        conn.execute(
            "INSERT INTO agy_pair_hold(device, transition) VALUES (?1,43)",
            [&key],
        )
        .unwrap();
        assert!(pairing(conn, "d", "host", now).is_err());
        conn.execute("DELETE FROM agy_pair_hold", []).unwrap();
        conn.execute(
            "INSERT INTO agy_authorizations(device,original,grant_id) VALUES (?1,42,43)",
            [&key],
        )
        .unwrap();
        assert_eq!(pairing(conn, "d", "host", now), Ok(43));
        conn.execute("UPDATE remote_devices SET revoked=1", [])
            .unwrap();
        assert!(pairing(conn, "d", "host", now).is_err());
        conn.execute("UPDATE remote_devices SET revoked=0,last_seen_at=0", [])
            .unwrap();
        assert!(pairing(conn, "d", "host", now).is_err());
    });
}

#[test]
fn agy_r6_ap03_generic_settings_cannot_overwrite_or_expose_approval() {
    assert_eq!(
        crate::commands::settings::set_setting(KEY.into(), "{}".into()),
        Err("reserved".into())
    );
    assert!(crate::commands::settings::get_setting(KEY.into()).is_none());
}

// 单独运行，测试二进制与两个真实 helper 同级；不得使用开发者日常配置。
#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires isolated temp HOME and both dev helper binaries"]
fn agy_r6_ap03_shadow_install_rollback_revoke_and_recovery() {
    let home = dirs::home_dir().unwrap();
    let dir = home.parent().unwrap();
    assert!(dir
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .starts_with("agy-r6-approval-"));
    assert_eq!(
        dir.parent(),
        Some(std::env::temp_dir().canonicalize().unwrap().as_path())
    );
    assert_eq!(home, dir.join("home"));
    assert_eq!(home.canonicalize().unwrap(), home);
    assert_eq!(crate::database::connection::app_data_home(), home);
    for key in ["HOME", "TUVIS_HOME", "USERPROFILE", "CFFIXED_USER_HOME"] {
        assert_eq!(std::env::var_os(key).as_deref(), Some(home.as_os_str()));
    }
    let case = std::env::var("PB_CASE").unwrap_or_default();
    let config = hooks::antigravity_hooks_config_path(&home);
    if case == "lock" {
        let lock = view::open_regular(&config.with_extension("json.tuvis-cas.lock"), true).unwrap();
        fs2::FileExt::lock_exclusive(&lock).unwrap();
        fs::write(home.join("locked"), "ok").unwrap();
        std::thread::sleep(Duration::from_millis(1800));
        return;
    }
    if case == "recover" {
        let state = read().unwrap();
        assert_eq!(state.stage, "inactive", "orphaned hook after crash");
        assert!(subscribe().borrow().is_none());
        assert_eq!(clear(&state.revision.unwrap()).unwrap().stage, "off");
        assert_eq!(
            fs::read(&config).unwrap(),
            fs::read(home.join("original")).unwrap()
        );
        return;
    }
    assert!(!home.join(".tuvis").exists());
    assert!(ledger::start_global(&DB).unwrap());
    let listener = hooks::install_hook_listener_helper().unwrap();
    assert!(listener.starts_with(home.join(".tuvis/bin")));
    let settings_path = crate::monitor::antigravity::statusline::statusline_config_path(&home);
    fs::create_dir_all(settings_path.parent().unwrap()).unwrap();
    fs::write(&settings_path, r#"{"sharedServer":"auto-start"}"#).unwrap();
    let configured = setup::configure_in_with_intent(
        &home,
        &listener,
        false,
        |_, _| Err("unexpected"),
        |on| setup::write_takeover_enabled(&DB.lock().unwrap(), on).map_err(|_| "storage".into()),
    )
    .unwrap();
    assert_eq!(configured.statusline, "managed");
    let hooks_path = hooks::antigravity_hooks_config_path(&home);
    let original = fs::read(&hooks_path).unwrap();
    let folder = home.join("project");
    fs::create_dir_all(folder.join(".git")).unwrap();
    let file = folder.join("demo.txt");
    fs::write(&file, "sample").unwrap();
    let inventory = home.join("shadow-cli");
    fs::write(&inventory, "external boundary").unwrap();
    // 本测试止于签名查询之后的设置事务，绝不对真实 CLI 取证或产生派发。
    let stamp = quota::program_stamp(&File::open(&inventory).unwrap()).unwrap();
    let enter = || {
        Candidate::collect("paired".into(), file.clone())
            .unwrap()
            .install(stamp)
    };
    {
        let c = DB.lock().unwrap();
        crate::database::dao::agent_tool::set_tool_enabled_conn(&c, "antigravity", true);
        c.execute(
            "INSERT INTO remote_devices(id,first_paired_at,last_seen_at) VALUES('paired',42,?1)",
            [now()],
        )
        .unwrap();
        c.execute_batch("CREATE TRIGGER abort_approval BEFORE INSERT ON settings WHEN NEW.key='antigravity.approval.v1' BEGIN SELECT RAISE(ABORT,'blocked'); END;").unwrap();
    }
    assert_eq!(enter().err(), Some(STORAGE));
    assert_eq!(fs::read(&hooks_path).unwrap(), original);
    assert_eq!(read().unwrap().stage, "off");
    DB.lock()
        .unwrap()
        .execute_batch("DROP TRIGGER abort_approval")
        .unwrap();
    match case.as_str() {
        "crash" => {
            fs::write(home.join("original"), &original).unwrap();
            hook::AFTER_RENAME.set(Some(|_| std::process::exit(71)));
            let _ = enter();
            panic!("expected crash");
        }
        "restore" => {
            let grant = enter().unwrap();
            let before = fs::read(&hooks_path).unwrap();
            let record = serde_json::to_string(&grant.record).unwrap();
            settings::try_set_setting_conn(&DB.lock().unwrap(), KEY, "corrupt").unwrap();
            assert!(crate::commands::antigravity::restore_antigravity_cli_config_inner().is_err());
            assert_eq!(fs::read(&hooks_path).unwrap(), before);
            settings::try_set_setting_conn(&DB.lock().unwrap(), KEY, &record).unwrap();
            let lock = exclusive(&home).unwrap();
            let result = crate::commands::antigravity::restore_antigravity_cli_config_inner();
            assert!(
                result.is_err(),
                "restore succeeded while approval cleanup blocked"
            );
            assert_eq!(fs::read(&hooks_path).unwrap(), before);
            assert_eq!(read().unwrap().stage, "inactive");
            drop(lock);
            let mut custom: serde_json::Value = serde_json::from_slice(&before).unwrap();
            custom["my-configuration"] = serde_json::json!({"Stop":[{"command":"kept"}]});
            fs::write(&hooks_path, custom.to_string()).unwrap();
            crate::commands::antigravity::restore_antigravity_cli_config_inner().unwrap();
            let current: serde_json::Value =
                serde_json::from_slice(&fs::read(&hooks_path).unwrap()).unwrap();
            assert_eq!(current["my-configuration"], custom["my-configuration"]);
            assert_eq!(read().unwrap().stage, "off");
            assert!(!fs::read_to_string(&hooks_path)
                .unwrap()
                .contains("PreToolUse"));
            return;
        }
        "restore_bind_fail" => {
            let _grant = enter().unwrap();
            let before = fs::read(&hooks_path).unwrap();
            let settings_before = fs::read(&settings_path).unwrap();
            let events = crate::monitor::hook_listener::default_events_dir();
            let record = crate::monitor::hook_listener::install_record::load(&events)
                .expect("installed record must exist after approval grant");
            crate::monitor::hook_listener::install_record::remove(&events);
            assert!(crate::monitor::hook_listener::install_record::load(&events).is_none());
            let res = crate::commands::antigravity::restore_antigravity_cli_config_inner()
                .expect("preflight failure must return a failed restore result");
            assert_eq!(res.statusline_outcome, "failed");
            assert!(!res.statusline_removed);
            assert_eq!(res.hook_removed, 0);
            assert_eq!(fs::read(&hooks_path).unwrap(), before);
            assert_eq!(fs::read(&settings_path).unwrap(), settings_before);
            assert_eq!(read().unwrap().stage, "inactive");

            crate::monitor::hook_listener::install_record::save(&events, &record).unwrap();
            assert_eq!(
                crate::monitor::hook_listener::install_record::load(&events).unwrap(),
                record
            );
            let retry = crate::commands::antigravity::restore_antigravity_cli_config_inner()
                .expect("restore retry must succeed after install record restored");
            assert_eq!(retry.statusline_outcome, "removed");
            assert!(retry.statusline_removed);
            assert!(!fs::read_to_string(&hooks_path)
                .unwrap()
                .contains("PreToolUse"));
            assert_eq!(read().unwrap().stage, "off");
            return;
        }
        "lifecycle" => {
            use std::os::unix::fs::PermissionsExt;
            fs::write(
                &inventory,
                r#"#!/bin/sh
[ "$#" -eq 3 ] && [ "$*" = "plugin list --json" ] || exit 9
[ "$PWD" = "$HOME/project" ] && [ "$GEMINI_HOME" = "$HOME/.gemini" ] || exit 8
echo called >> "$HOME/plugin-inventory-calls"
if [ -f "$HOME/extra" ]; then echo '[{}]'; else echo '[]'; fi
"#,
            )
            .unwrap();
            fs::set_permissions(&inventory, fs::Permissions::from_mode(0o700)).unwrap();
            let mut rx = subscribe();
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(
                    quota::TEST_APPROVAL_PROGRAM.scope(inventory.clone(), async {
                        fs::write(home.join("extra"), "test").unwrap();
                        assert_eq!(
                            enable("paired".into(), file.clone()).await.err(),
                            Some("approval_plugins")
                        );
                        assert_eq!(fs::read(&hooks_path).unwrap(), original);
                        fs::remove_file(home.join("extra")).unwrap();
                        let grant = enable("paired".into(), file.clone()).await.unwrap();
                        assert_eq!(grant.stage, "pending");
                        assert!(rx.borrow().is_none());
                        let revision = grant.revision.unwrap();
                        assert_eq!(confirm(revision.clone()).await.unwrap().stage, "confirmed");
                        assert_eq!(
                            fs::read_to_string(home.join("plugin-inventory-calls"))
                                .unwrap()
                                .lines()
                                .count(),
                            3
                        );
                        let live = rx.borrow_and_update().clone().unwrap();
                        assert!(live.authorized(&DB.lock().unwrap()));
                        DB.lock()
                            .unwrap()
                            .execute("UPDATE remote_devices SET revoked=1 WHERE id='paired'", [])
                            .unwrap();
                        tokio::time::timeout(Duration::from_secs(4), rx.changed())
                            .await
                            .unwrap()
                            .unwrap();
                        assert!(rx.borrow().is_none());
                        assert!(!live.valid());
                        assert_eq!(read().unwrap().stage, "inactive");
                        clear(&revision).unwrap();
                        assert_eq!(fs::read(&hooks_path).unwrap(), original);
                        DB.lock()
                            .unwrap()
                            .execute("UPDATE remote_devices SET revoked=0 WHERE id='paired'", [])
                            .unwrap();
                        let next = enable("paired".into(), file.clone())
                            .await
                            .unwrap()
                            .revision
                            .unwrap();
                        assert_ne!(next, revision);
                        assert!(confirm(revision).await.is_err());
                        confirm(next).await.unwrap();
                        let current = rx.borrow_and_update().clone().unwrap();
                        fs::write(&file, "changed").unwrap();
                        tokio::time::timeout(Duration::from_secs(4), rx.changed())
                            .await
                            .unwrap()
                            .unwrap();
                        assert!(!current.valid());
                        assert!(rx.borrow().is_none());
                        crate::commands::antigravity::restore_antigravity_cli_config_inner()
                            .unwrap();
                        assert_eq!(read().unwrap().stage, "off");
                    }),
                );
            return;
        }
        "compensation" => {
            hook::AFTER_RENAME.set(Some(|path| {
                // 模拟外部编辑和无法立即回滚。保留已发布的原始文件对象供用户重试。
                fs::rename(path, path.with_extension("retained")).unwrap();
                fs::write(path, "not-json").unwrap();
            }));
            assert!(enter().is_err());
            assert_eq!(fs::read_to_string(&hooks_path).unwrap(), "not-json");
            let recovery = read().unwrap();
            assert_eq!(recovery.stage, "inactive");
            assert!(subscribe().borrow().is_none());
            fs::rename(hooks_path.with_extension("retained"), &hooks_path).unwrap();
            clear(&recovery.revision.unwrap()).unwrap();
            assert_eq!(fs::read(&hooks_path).unwrap(), original);
            return;
        }
        "busy" => {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--ignored",
                    "agy_r6_ap03_shadow_install",
                    "--test-threads=1",
                ])
                .env("PB_CASE", "lock")
                .spawn()
                .unwrap();
            let deadline = std::time::Instant::now() + Duration::from_secs(8);
            while !home.join("locked").exists() {
                assert!(std::time::Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(10));
            }
            let start = std::time::Instant::now();
            let first = enter();
            let elapsed = start.elapsed();
            assert!(child.wait().unwrap().success());
            assert!(
                first.is_err(),
                "a busy setup wrote hooks after lock release"
            );
            assert!(elapsed < Duration::from_secs(1));
            assert_eq!(fs::read(&hooks_path).unwrap(), original);
            assert_eq!(read().unwrap().stage, "off");
            return;
        }
        _ => (),
    }
    let rx = subscribe();
    let old = enter().unwrap();
    assert_eq!(read().unwrap().stage, "pending");
    assert!(rx.borrow().is_none());
    assert!(!old.authorized(&DB.lock().unwrap()));
    assert!(old.check().is_ok());
    assert!(clear("wrong-revision").is_err());
    assert_eq!(read().unwrap().stage, "pending");
    assert_eq!(publish(old.clone()).unwrap().stage, "confirmed");
    assert!(publish(old.clone()).is_err());
    assert!(old.authorized(&DB.lock().unwrap()));
    assert!(rx
        .borrow()
        .as_ref()
        .is_some_and(|g| g.revision == old.revision));
    let id = old.revision.clone();
    assert_eq!(clear(&id).unwrap().stage, "off");
    assert!(old.check().is_err());
    assert!(rx.borrow().is_none());
    assert!(!old.valid());
    assert!(publish(old.clone()).is_err());
    assert_eq!(fs::read(&hooks_path).unwrap(), original);
    let next = enter().unwrap();
    assert_ne!(next.revision, id);
    assert!(clear(&id).is_err());
    // 工具关闭再开启不能让同一旧审批复活。
    {
        let c = DB.lock().unwrap();
        crate::database::dao::agent_tool::set_tool_enabled_conn(&c, "antigravity", false);
        crate::database::dao::agent_tool::set_tool_enabled_conn(&c, "antigravity", true);
    }
    assert_eq!(read().unwrap().stage, "inactive");
    assert_eq!(clear(&next.revision).unwrap().stage, "off");
    let pending = enter().unwrap();
    LOCAL.lock().unwrap().take();
    assert_eq!(read().unwrap().stage, "inactive");
    assert!(rx.borrow().is_none());
    assert_eq!(clear(&pending.revision).unwrap().stage, "off");
    assert_eq!(fs::read(&hooks_path).unwrap(), original);
}
