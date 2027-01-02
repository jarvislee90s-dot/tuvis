//! OpenCode TUI 观察插件安装契约；所有路径均位于独立临时目录。
//!
//! 待实现接口：opencode_tui_observer_install::{install_at, status_at,
//! uninstall_at, InstallStatus}。`config_root` 是 OpenCode 配置目录本身
//! （v2.4.1：`$OPENCODE_CONFIG_DIR` / `$XDG_CONFIG_HOME/opencode` / `~/.config/opencode`）；
//! install/status 接受待分发字节，以便测试跨版本升级，不读取真实用户目录。
//! 使用测试编译专属同步停点确定性复现中断和外部替换。

#[path = "../src/monitor/opencode_tui_observer_install.rs"]
mod installer;
use installer::{install_at, status_at, uninstall_at, InstallStatus};
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

const CURRENT: &[u8] = include_bytes!("../src/monitor/opencode_tui_route.mjs");
const OLD: &[u8] = b"// earlier Tuvis TUI observer version\n";
const FOREIGN: &[u8] = b"// a different user's plugin\n";

fn plugin(root: &Path) -> PathBuf {
    root.join("plugins/tuvis-route-observer/tui.mjs")
}

fn write_file(path: &Path, content: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

/// 两种实际分发形态都以文件内容的 marker 识别旧版。Windows 的 loadedId
/// 是模板摘要，不等于最终安装文件摘要，旧 ID 不能被当作新资产。
#[test]
fn r3_terminal_presence_upgrade_managed_observer_with_and_without_loaded_id() {
    use sha2::{Digest, Sha256};
    let previous_id = "fd0a669c217945c3b7b0c99335b3832928d899875d4b71e87a3691fd6a7ad2dd";
    let current_id: String = Sha256::digest(CURRENT)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    assert_ne!(previous_id, current_id);
    let template = std::str::from_utf8(CURRENT).unwrap();
    let bundled = template.replace("__TUVIS_OBSERVER_LOADED_ID__", &current_id);
    let previous = format!("const loadedId = \"{previous_id}\";\n");
    for (old_asset, new_asset) in [(OLD, CURRENT), (previous.as_bytes(), bundled.as_bytes())] {
        let root = TempDir::new().unwrap();
        install_at(root.path(), old_asset).unwrap();
        assert_eq!(
            status_at(root.path(), new_asset).unwrap(),
            InstallStatus::Outdated
        );
        assert_eq!(
            install_at(root.path(), new_asset).unwrap(),
            InstallStatus::Current
        );
        assert_eq!(fs::read(plugin(root.path())).unwrap(), new_asset);
        assert_eq!(uninstall_at(root.path()).unwrap(), InstallStatus::Absent);
    }
}

#[cfg(any(windows, target_os = "macos"))]
#[test]
fn r3_diagnostics_legacy_template_requires_explicit_upgrade_and_embeds_asset_identity() {
    let root = TempDir::new().unwrap();
    install_at(root.path(), CURRENT).unwrap();
    assert_eq!(
        installer::status_with_id_at(root.path()).unwrap(),
        (InstallStatus::Outdated, None)
    );
    assert_eq!(fs::read(plugin(root.path())).unwrap(), CURRENT);
    let (id, script) = installer::plugin_asset();
    install_at(root.path(), script.as_bytes()).unwrap();
    assert_eq!(
        installer::status_with_id_at(root.path()).unwrap(),
        (InstallStatus::Current, Some(id.clone()))
    );
    assert!(!script.contains("__TUVIS_OBSERVER_LOADED_ID__"));
}

#[test]
fn fresh_install_writes_bundled_observer_to_autodiscovery_directory() {
    let root = TempDir::new().unwrap();
    install_at(root.path(), CURRENT).unwrap();
    assert_eq!(fs::read(plugin(root.path())).unwrap(), CURRENT);
}

#[test]
fn status_distinguishes_absent_and_current_installations() {
    let root = TempDir::new().unwrap();
    assert_eq!(
        status_at(root.path(), CURRENT).unwrap(),
        InstallStatus::Absent
    );
    install_at(root.path(), CURRENT).unwrap();
    assert_eq!(
        status_at(root.path(), CURRENT).unwrap(),
        InstallStatus::Current
    );
}

#[cfg(unix)]
#[test]
fn upgrade_replaces_hardlinked_marker_without_changing_external_digest() {
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::MetadataExt;
    let root = TempDir::new().unwrap();
    let outside = TempDir::new().unwrap();
    install_at(root.path(), OLD).unwrap();
    let marker = plugin(root.path())
        .parent()
        .unwrap()
        .join(".tuvis-observer-sha256");
    let external = outside.path().join("digest");
    fs::hard_link(&marker, &external).unwrap();
    let old_digest = fs::read(&external).unwrap();
    assert_eq!(fs::metadata(&marker).unwrap().nlink(), 2);
    install_at(root.path(), CURRENT).unwrap();
    assert_eq!(fs::read(&external).unwrap(), old_digest);
    let new_digest: String = Sha256::digest(CURRENT)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    assert_eq!(fs::read(&marker).unwrap(), new_digest.as_bytes());
}

#[cfg(unix)]
#[test]
fn uninstall_preserves_external_hardlinked_marker_contents() {
    let root = TempDir::new().unwrap();
    let outside = TempDir::new().unwrap();
    install_at(root.path(), OLD).unwrap();
    let marker = plugin(root.path())
        .parent()
        .unwrap()
        .join(".tuvis-observer-sha256");
    let external = outside.path().join("digest");
    fs::hard_link(&marker, &external).unwrap();
    let old_digest = fs::read(&external).unwrap();
    uninstall_at(root.path()).unwrap();
    assert_eq!(fs::read(&external).unwrap(), old_digest);
    assert!(!marker.exists());
}

#[test]
fn install_rejects_marker_created_after_plugin_write() {
    let root = TempDir::new().unwrap();
    let marker = plugin(root.path())
        .parent()
        .unwrap()
        .join(".tuvis-observer-sha256");
    let target = marker.clone();
    installer::TEST_HOOK.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move |point| {
            if point == "install_plugin_written" {
                fs::write(&target, FOREIGN).unwrap();
            }
            Ok(())
        }));
    });
    let result = install_at(root.path(), CURRENT);
    clear_hook();
    assert!(
        result.is_err(),
        "concurrent marker creation must be a conflict"
    );
    assert_eq!(fs::read(marker).unwrap(), FOREIGN);
}

#[test]
fn upgrade_replaces_a_previously_installed_version() {
    let root = TempDir::new().unwrap();
    install_at(root.path(), OLD).unwrap();
    assert_eq!(
        status_at(root.path(), CURRENT).unwrap(),
        InstallStatus::Outdated
    );
    install_at(root.path(), CURRENT).unwrap();
    assert_eq!(fs::read(plugin(root.path())).unwrap(), CURRENT);
    assert_eq!(
        status_at(root.path(), CURRENT).unwrap(),
        InstallStatus::Current
    );
}

#[test]
fn uninstall_removes_owned_file_but_preserves_neighbouring_files() {
    let root = TempDir::new().unwrap();
    let neighbour = plugin(root.path()).parent().unwrap().join("user-notes.txt");
    let other_plugin = root.path().join("plugins/other/tui.mjs");
    let config = root.path().join("opencode.json");
    write_file(&neighbour, b"keep these notes");
    write_file(&other_plugin, FOREIGN);
    write_file(&config, b"{\"user\":true}\n");
    install_at(root.path(), CURRENT).unwrap();

    uninstall_at(root.path()).unwrap();
    assert!(!plugin(root.path()).exists());
    assert_eq!(fs::read(neighbour).unwrap(), b"keep these notes");
    assert_eq!(fs::read(other_plugin).unwrap(), FOREIGN);
    assert_eq!(fs::read(config).unwrap(), b"{\"user\":true}\n");
    assert_eq!(
        status_at(root.path(), CURRENT).unwrap(),
        InstallStatus::Absent
    );
}

#[test]
fn install_rejects_foreign_file_at_observer_path() {
    let root = TempDir::new().unwrap();
    let target = plugin(root.path());
    write_file(&target, FOREIGN);
    assert_eq!(
        status_at(root.path(), CURRENT).unwrap(),
        InstallStatus::Conflict
    );
    assert!(install_at(root.path(), CURRENT).is_err());
    assert_eq!(fs::read(target).unwrap(), FOREIGN);
}

#[test]
fn upgrade_rejects_file_modified_after_installation() {
    let root = TempDir::new().unwrap();
    install_at(root.path(), OLD).unwrap();
    fs::write(plugin(root.path()), FOREIGN).unwrap();
    assert_eq!(
        status_at(root.path(), CURRENT).unwrap(),
        InstallStatus::Conflict
    );
    assert!(install_at(root.path(), CURRENT).is_err());
    assert_eq!(fs::read(plugin(root.path())).unwrap(), FOREIGN);
}

#[test]
fn uninstall_preserves_file_modified_after_installation() {
    let root = TempDir::new().unwrap();
    install_at(root.path(), CURRENT).unwrap();
    fs::write(plugin(root.path()), FOREIGN).unwrap();
    assert!(uninstall_at(root.path()).is_err());
    assert_eq!(fs::read(plugin(root.path())).unwrap(), FOREIGN);
}

#[cfg(unix)]
#[test]
fn install_rejects_symlinked_observer_directory_without_touching_target() {
    use std::os::unix::fs::symlink;

    let root = TempDir::new().unwrap();
    let outside = TempDir::new().unwrap();
    let target = outside.path().join("tui.mjs");
    let sentinel = outside.path().join("user-notes.txt");
    write_file(&sentinel, FOREIGN);
    let observer_dir = plugin(root.path()).parent().unwrap().to_path_buf();
    fs::create_dir_all(observer_dir.parent().unwrap()).unwrap();
    symlink(outside.path(), &observer_dir).unwrap();

    assert!(install_at(root.path(), CURRENT).is_err());
    assert!(!target.exists());
    assert_eq!(fs::read(sentinel).unwrap(), FOREIGN);
    assert!(fs::symlink_metadata(observer_dir)
        .unwrap()
        .file_type()
        .is_symlink());
}

#[cfg(unix)]
#[test]
fn uninstall_rejects_symlinked_observer_directory_without_touching_target() {
    use std::os::unix::fs::symlink;

    let root = TempDir::new().unwrap();
    let outside = TempDir::new().unwrap();
    install_at(root.path(), CURRENT).unwrap();
    let observer_dir = plugin(root.path()).parent().unwrap().to_path_buf();
    let moved = root.path().join("original-observer");
    fs::rename(&observer_dir, &moved).unwrap();
    let target = outside.path().join("tui.mjs");
    write_file(&target, CURRENT);
    fs::copy(
        moved.join(".tuvis-observer-sha256"),
        outside.path().join(".tuvis-observer-sha256"),
    )
    .unwrap();
    symlink(outside.path(), &observer_dir).unwrap();

    assert!(uninstall_at(root.path()).is_err());
    assert_eq!(fs::read(target).unwrap(), CURRENT);
    assert_eq!(
        fs::read(outside.path().join(".tuvis-observer-sha256")).unwrap(),
        fs::read(moved.join(".tuvis-observer-sha256")).unwrap()
    );
    assert_eq!(fs::read(moved.join("tui.mjs")).unwrap(), CURRENT);
    assert!(fs::symlink_metadata(observer_dir)
        .unwrap()
        .file_type()
        .is_symlink());
}

#[test]
fn repeated_install_preserves_ownership_for_uninstall() {
    let root = TempDir::new().unwrap();
    install_at(root.path(), CURRENT).unwrap();
    install_at(root.path(), CURRENT).unwrap();
    uninstall_at(root.path()).unwrap();
    assert!(!plugin(root.path()).exists());
    assert_eq!(
        status_at(root.path(), CURRENT).unwrap(),
        InstallStatus::Absent
    );
}

#[test]
fn repeated_uninstall_succeeds_without_removing_other_files() {
    let root = TempDir::new().unwrap();
    let neighbour = plugin(root.path()).parent().unwrap().join("notes.txt");
    write_file(&neighbour, FOREIGN);
    install_at(root.path(), CURRENT).unwrap();
    uninstall_at(root.path()).unwrap();
    uninstall_at(root.path()).unwrap();
    assert_eq!(fs::read(neighbour).unwrap(), FOREIGN);
    assert_eq!(
        status_at(root.path(), CURRENT).unwrap(),
        InstallStatus::Absent
    );
}

#[test]
fn matching_plugin_without_ownership_record_can_finish_installation() {
    let root = TempDir::new().unwrap();
    // 裁定：同内容外来文件与首次安装中断无法区分，安装按未完成的自有提交续写 marker。
    write_file(&plugin(root.path()), CURRENT);
    assert_eq!(
        status_at(root.path(), CURRENT).unwrap(),
        InstallStatus::Conflict
    );
    assert!(uninstall_at(root.path()).is_err());
    assert_eq!(fs::read(plugin(root.path())).unwrap(), CURRENT);
    assert_eq!(
        install_at(root.path(), CURRENT).unwrap(),
        InstallStatus::Current
    );
    assert_eq!(
        status_at(root.path(), CURRENT).unwrap(),
        InstallStatus::Current
    );
    assert_eq!(uninstall_at(root.path()).unwrap(), InstallStatus::Absent);
    assert!(!plugin(root.path()).exists());
}

#[test]
fn uninstall_after_plugin_removal_completes_and_clears_ownership_record() {
    let root = TempDir::new().unwrap();
    install_at(root.path(), CURRENT).unwrap();
    // 模拟卸载删文件成功但清理记录前中断。
    fs::remove_file(plugin(root.path())).unwrap();
    uninstall_at(root.path()).unwrap();
    assert_eq!(
        status_at(root.path(), CURRENT).unwrap(),
        InstallStatus::Absent
    );
    install_at(root.path(), CURRENT).unwrap();
    uninstall_at(root.path()).unwrap();
}

fn assert_concurrent_uninstalls_are_idempotent(root: &Path, plugin_present: bool) {
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    let marker = plugin(root)
        .parent()
        .unwrap()
        .join(".tuvis-observer-sha256");
    let (reached_tx, reached_rx) = mpsc::channel();
    let mut releases = Vec::new();
    let mut workers = Vec::new();
    for id in 0..2 {
        let path = root.to_path_buf();
        let reached_tx = reached_tx.clone();
        let (release_tx, release_rx) = mpsc::channel();
        releases.push(release_tx);
        workers.push(thread::spawn(move || {
            installer::TEST_HOOK.with(|hook| {
                *hook.borrow_mut() = Some(Box::new(move |point| {
                    if point == "uninstall_checked" {
                        reached_tx.send(id).unwrap();
                        release_rx.recv_timeout(Duration::from_secs(10)).unwrap();
                    }
                    Ok(())
                }));
            });
            uninstall_at(&path)
        }));
    }

    // 停点位于加锁之前：确认两次路径检查均已完成，再按顺序放行。
    let first_reached = reached_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    let second_reached = reached_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_ne!(first_reached, second_reached);
    assert_eq!(plugin(root).exists(), plugin_present);
    assert!(marker.exists());

    releases[0].send(()).unwrap();
    assert_eq!(
        workers.remove(0).join().unwrap().unwrap(),
        InstallStatus::Absent
    );
    assert!(!plugin(root).exists());
    assert!(!marker.exists());
    releases[1].send(()).unwrap();
    assert_eq!(
        workers.remove(0).join().unwrap().unwrap(),
        InstallStatus::Absent
    );
    assert_eq!(status_at(root, CURRENT).unwrap(), InstallStatus::Absent);
}

#[test]
fn concurrent_uninstalls_of_complete_installation_are_idempotent() {
    let root = TempDir::new().unwrap();
    install_at(root.path(), CURRENT).unwrap();
    assert_concurrent_uninstalls_are_idempotent(root.path(), true);
}

#[test]
fn concurrent_uninstalls_of_residual_marker_are_idempotent() {
    let root = TempDir::new().unwrap();
    install_at(root.path(), CURRENT).unwrap();
    fs::remove_file(plugin(root.path())).unwrap();
    assert_concurrent_uninstalls_are_idempotent(root.path(), false);
}

#[test]
#[ignore = "压力场景不能保证命中竞争窗口；稳定门禁需要校验后的同步停点"]
fn concurrent_installs_leave_one_owned_installation_that_can_be_removed() {
    use std::sync::{Arc, Barrier};
    use std::thread;

    let root = TempDir::new().unwrap();
    let barrier = Arc::new(Barrier::new(3));
    let workers: Vec<_> = (0..2)
        .map(|_| {
            let path = root.path().to_path_buf();
            let barrier = Arc::clone(&barrier);
            thread::spawn(move || {
                barrier.wait();
                install_at(&path, CURRENT).is_ok()
            })
        })
        .collect();
    barrier.wait();
    let successes = workers
        .into_iter()
        .map(|worker| worker.join().unwrap())
        .filter(|ok| *ok)
        .count();
    assert!(successes >= 1);
    assert_eq!(fs::read(plugin(root.path())).unwrap(), CURRENT);
    assert_eq!(
        status_at(root.path(), CURRENT).unwrap(),
        InstallStatus::Current
    );
    uninstall_at(root.path()).unwrap();
    assert!(!plugin(root.path()).exists());
}

// ---------------------------------------------------------------------------
// Windows：跨进程锁必须真实可用；观察插件安装/修复/卸载与外来资产保护同口径。
// 旧实现 `#[cfg(not(unix))]` 直接返回 unsupported，以下用例在 Windows 上全部失败。
// ---------------------------------------------------------------------------

#[cfg(windows)]
#[test]
fn windows_install_and_uninstall_complete_through_the_observer_lock() {
    let root = TempDir::new().unwrap();
    assert_eq!(
        install_at(root.path(), CURRENT).unwrap(),
        InstallStatus::Current
    );
    assert_eq!(
        status_at(root.path(), CURRENT).unwrap(),
        InstallStatus::Current
    );
    assert_eq!(uninstall_at(root.path()).unwrap(), InstallStatus::Absent);
    assert!(!plugin(root.path()).exists());
}

#[cfg(windows)]
#[test]
fn windows_repair_resumes_an_interrupted_upgrade() {
    let root = TempDir::new().unwrap();
    install_at(root.path(), OLD).unwrap();
    interrupt_at("install_plugin_written");
    assert!(install_at(root.path(), CURRENT).is_err());
    clear_hook();
    assert_eq!(
        install_at(root.path(), CURRENT).unwrap(),
        InstallStatus::Current
    );
    assert_eq!(uninstall_at(root.path()).unwrap(), InstallStatus::Absent);
}

#[cfg(windows)]
#[test]
fn windows_install_preserves_a_foreign_file_instead_of_reporting_platform_gap() {
    let root = TempDir::new().unwrap();
    let target = plugin(root.path());
    write_file(&target, FOREIGN);

    let install_error = install_at(root.path(), CURRENT).unwrap_err();
    assert!(
        !install_error.contains("unsupported"),
        "Windows lock must be available, got: {install_error}"
    );
    assert_eq!(
        status_at(root.path(), CURRENT).unwrap(),
        InstallStatus::Conflict
    );
    let uninstall_error = uninstall_at(root.path()).unwrap_err();
    assert!(
        !uninstall_error.contains("unsupported"),
        "Windows uninstall lock must be available, got: {uninstall_error}"
    );
    assert_eq!(fs::read(target).unwrap(), FOREIGN);
}

#[cfg(windows)]
#[test]
fn windows_install_blocks_a_concurrent_uninstall_until_the_critical_section_finishes() {
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    let root = TempDir::new().unwrap();

    // 安装线程停在「插件已写、marker 未写」的临界区中间。
    let install_path = root.path().to_path_buf();
    let (inside_tx, inside_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let installer_thread = thread::spawn(move || {
        installer::TEST_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move |point| {
                if point == "install_plugin_written" {
                    inside_tx.send(()).unwrap();
                    release_rx.recv_timeout(Duration::from_secs(10)).unwrap();
                }
                Ok(())
            }));
        });
        install_at(&install_path, CURRENT)
    });
    inside_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("Windows install must reach its critical section (lock unavailable?)");

    // 卸载线程已过锁前检查；真正进入临界区前必须等安装线程释放排他锁。
    let uninstall_path = root.path().to_path_buf();
    let (checked_tx, checked_rx) = mpsc::channel();
    let (result_tx, result_rx) = mpsc::channel();
    let uninstaller_thread = thread::spawn(move || {
        installer::TEST_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move |point| {
                if point == "uninstall_checked" {
                    checked_tx.send(()).unwrap();
                }
                Ok(())
            }));
        });
        result_tx.send(uninstall_at(&uninstall_path)).unwrap();
    });
    checked_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("uninstall must pass its pre-lock check");
    assert!(
        result_rx.recv_timeout(Duration::from_millis(500)).is_err(),
        "uninstall must block on the observer lock while install is mid-commit"
    );

    release_tx.send(()).unwrap();
    assert_eq!(
        installer_thread.join().unwrap().unwrap(),
        InstallStatus::Current
    );
    uninstaller_thread.join().unwrap();
    assert_eq!(
        result_rx
            .recv_timeout(Duration::from_secs(10))
            .unwrap()
            .unwrap(),
        InstallStatus::Absent
    );
    assert!(!plugin(root.path()).exists());
}

fn interrupt_at(point: &'static str) {
    installer::TEST_HOOK.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move |actual| {
            if actual == point {
                Err("simulated interruption".into())
            } else {
                Ok(())
            }
        }));
    });
}

fn clear_hook() {
    installer::TEST_HOOK.with(|hook| *hook.borrow_mut() = None);
}

fn replace_after_check(point: &'static str, target: PathBuf) {
    installer::TEST_HOOK.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move |actual| {
            if actual == point {
                let target = target.clone();
                std::thread::spawn(move || {
                    let replacement = target.with_extension("foreign");
                    fs::write(&replacement, FOREIGN).unwrap();
                    fs::rename(replacement, target).unwrap();
                })
                .join()
                .unwrap();
            }
            Ok(())
        }));
    });
}

#[test]
fn interrupted_first_install_does_not_claim_an_unmarked_external_file() {
    let root = TempDir::new().unwrap();
    interrupt_at("install_plugin_written");
    assert!(install_at(root.path(), CURRENT).is_err());
    clear_hook();
    fs::write(plugin(root.path()), FOREIGN).unwrap();
    assert!(install_at(root.path(), CURRENT).is_err());
    assert!(uninstall_at(root.path()).is_err());
    assert_eq!(fs::read(plugin(root.path())).unwrap(), FOREIGN);
}

#[test]
fn interrupted_upgrade_can_be_retried_without_losing_ownership() {
    let root = TempDir::new().unwrap();
    install_at(root.path(), OLD).unwrap();
    interrupt_at("install_plugin_written");
    assert!(install_at(root.path(), CURRENT).is_err());
    clear_hook();
    assert_eq!(
        install_at(root.path(), CURRENT).unwrap(),
        InstallStatus::Current
    );
    assert_eq!(uninstall_at(root.path()).unwrap(), InstallStatus::Absent);
}

#[test]
fn interrupted_upgrade_does_not_claim_external_replacement() {
    let root = TempDir::new().unwrap();
    install_at(root.path(), OLD).unwrap();
    interrupt_at("install_plugin_written");
    assert!(install_at(root.path(), CURRENT).is_err());
    clear_hook();
    fs::write(plugin(root.path()), FOREIGN).unwrap();
    assert!(install_at(root.path(), CURRENT).is_err());
    assert!(uninstall_at(root.path()).is_err());
    assert_eq!(fs::read(plugin(root.path())).unwrap(), FOREIGN);
}

#[test]
fn interrupted_uninstall_can_finish() {
    let root = TempDir::new().unwrap();
    install_at(root.path(), CURRENT).unwrap();
    interrupt_at("uninstall_plugin_removed");
    assert!(uninstall_at(root.path()).is_err());
    clear_hook();
    assert_eq!(uninstall_at(root.path()).unwrap(), InstallStatus::Absent);
}

#[test]
fn install_does_not_overwrite_file_replaced_after_check() {
    let root = TempDir::new().unwrap();
    install_at(root.path(), OLD).unwrap();
    replace_after_check("install_checked", plugin(root.path()));
    let result = install_at(root.path(), CURRENT);
    clear_hook();
    assert!(result.is_err());
    assert_eq!(fs::read(plugin(root.path())).unwrap(), FOREIGN);
}

#[test]
fn uninstall_does_not_delete_file_replaced_after_check() {
    let root = TempDir::new().unwrap();
    install_at(root.path(), CURRENT).unwrap();
    replace_after_check("uninstall_checked", plugin(root.path()));
    let result = uninstall_at(root.path());
    clear_hook();
    assert!(result.is_err());
    assert_eq!(fs::read(plugin(root.path())).unwrap(), FOREIGN);
}

#[cfg(unix)]
#[test]
fn install_rejects_symlinked_plugins_parent() {
    use std::os::unix::fs::symlink;
    let root = TempDir::new().unwrap();
    let outside = TempDir::new().unwrap();
    symlink(outside.path(), root.path().join("plugins")).unwrap();
    assert!(install_at(root.path(), CURRENT).is_err());
    assert!(!outside.path().join("tuvis-route-observer/tui.mjs").exists());
}

#[test]
fn interrupted_first_install_can_be_retried() {
    let root = TempDir::new().unwrap();
    interrupt_at("install_plugin_written");
    assert!(install_at(root.path(), CURRENT).is_err());
    clear_hook();
    assert_eq!(
        install_at(root.path(), CURRENT).unwrap(),
        InstallStatus::Current
    );
}

#[test]
fn interrupted_uninstall_does_not_claim_a_replacement() {
    let root = TempDir::new().unwrap();
    install_at(root.path(), CURRENT).unwrap();
    interrupt_at("uninstall_plugin_removed");
    assert!(uninstall_at(root.path()).is_err());
    clear_hook();
    fs::write(plugin(root.path()), FOREIGN).unwrap();
    assert!(uninstall_at(root.path()).is_err());
    assert_eq!(fs::read(plugin(root.path())).unwrap(), FOREIGN);
}

#[cfg(unix)]
#[test]
fn uninstall_rejects_symlinked_plugins_parent() {
    use std::os::unix::fs::symlink;
    let root = TempDir::new().unwrap();
    let outside = TempDir::new().unwrap();
    install_at(outside.path(), CURRENT).unwrap();
    let parent = root.path().join("plugins");
    symlink(outside.path().join("plugins"), parent).unwrap();
    assert!(uninstall_at(root.path()).is_err());
    assert_eq!(fs::read(plugin(outside.path())).unwrap(), CURRENT);
}

#[cfg(windows)]
#[test]
fn install_rejects_junctioned_config_root_without_touching_target() {
    let parent = TempDir::new().unwrap();
    let outside = TempDir::new().unwrap();
    let link = parent.path().join("opencode-config");
    junction::create(outside.path(), &link).unwrap();

    assert!(install_at(&link, CURRENT).is_err());
    assert!(!outside.path().join("plugins/tuvis-route-observer").exists());
    assert!(!outside.path().join(".tuvis-route-observer.lock").exists());
}

#[cfg(windows)]
#[test]
fn install_rejects_junctioned_plugins_directory_without_touching_target() {
    let root = TempDir::new().unwrap();
    let outside = TempDir::new().unwrap();
    junction::create(outside.path(), root.path().join("plugins")).unwrap();

    assert!(install_at(root.path(), CURRENT).is_err());
    assert!(!outside.path().join("tuvis-route-observer").exists());
}

#[cfg(windows)]
#[test]
fn uninstall_rejects_junctioned_plugins_directory_without_touching_target() {
    let root = TempDir::new().unwrap();
    let outside = TempDir::new().unwrap();
    install_at(outside.path(), CURRENT).unwrap();
    junction::create(outside.path().join("plugins"), root.path().join("plugins")).unwrap();

    assert!(uninstall_at(root.path()).is_err());
    assert_eq!(fs::read(plugin(outside.path())).unwrap(), CURRENT);
}

// ---------------------------------------------------------------------------
// Windows：配置根锁前检查与锁内实际操作之间的重解析点替换。
// 静态 junction 已有用例；这里在「路径检查已通过、操作正等同一把根锁」的
// 窗口内把 `plugins` 换成指向 outside 的 junction，验证安装不越界写入、
// 卸载不越界删除，且操作失败。全部路径来自独立临时目录。
// ---------------------------------------------------------------------------

#[cfg(windows)]
fn lock_config_root_for_test(root: &Path) -> fs::File {
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(root.join(".tuvis-route-observer.lock"))
        .unwrap();
    lock.lock().unwrap();
    lock
}

/// 只持有本测试创建的 junction 链接；Drop 时只删链接本身，不跟随、不清理目标。
#[cfg(windows)]
struct OwnedJunction(PathBuf);

#[cfg(windows)]
impl OwnedJunction {
    fn create(target: &Path, link: &Path) -> Self {
        junction::create(target, link).unwrap();
        Self(link.to_path_buf())
    }
}

#[cfg(windows)]
impl Drop for OwnedJunction {
    fn drop(&mut self) {
        let _ = junction::delete(&self.0);
    }
}

/// 先让操作通过锁前路径检查并停在锁外，然后：
/// 1) 测试线程持有配置根锁，确认操作已阻塞在这把锁上；
/// 2) 执行 `swap` 替换已检查过的路径（返回值在操作结束后才 Drop）；
/// 3) 释放锁，让操作带着旧检查结果继续。
#[cfg(windows)]
fn run_operation_after_swap_while_lock_held<G>(
    root: &Path,
    checkpoint: &'static str,
    swap: impl FnOnce() -> G,
    operation: impl FnOnce(&Path) -> Result<InstallStatus, String> + Send + 'static,
) -> Result<InstallStatus, String> {
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    let lock = lock_config_root_for_test(root);

    let (checked_tx, checked_rx) = mpsc::channel();
    let (result_tx, result_rx) = mpsc::channel();
    let worker_root = root.to_path_buf();
    let worker = thread::spawn(move || {
        installer::TEST_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move |point| {
                if point == checkpoint {
                    checked_tx.send(()).unwrap();
                }
                Ok(())
            }));
        });
        result_tx.send(operation(&worker_root)).unwrap();
    });

    checked_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("operation must pass its pre-lock path check");
    assert!(
        result_rx.recv_timeout(Duration::from_millis(500)).is_err(),
        "operation must be waiting on the config-root lock before the swap"
    );

    let guard = swap();
    drop(lock);
    let result = result_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("operation must finish after the config-root lock is released");
    worker.join().unwrap();
    drop(guard);
    result
}

/// 锁等待窗口内把已检查过的 `plugins` 换成指向 outside 的 junction。
#[cfg(windows)]
fn run_operation_after_swapping_plugins_for_junction(
    root: &Path,
    outside_plugins: &Path,
    checkpoint: &'static str,
    operation: impl FnOnce(&Path) -> Result<InstallStatus, String> + Send + 'static,
) -> Result<InstallStatus, String> {
    run_operation_after_swap_while_lock_held(
        root,
        checkpoint,
        || {
            let plugins = root.join("plugins");
            let moved = root.join("plugins-before-swap");
            fs::rename(&plugins, &moved).expect("move the checked plugins directory aside");
            OwnedJunction::create(outside_plugins, &plugins)
        },
        operation,
    )
}

#[cfg(windows)]
#[test]
fn windows_install_rejects_junction_swapped_in_while_waiting_for_lock() {
    let root = TempDir::new().unwrap();
    let outside = TempDir::new().unwrap();
    let outside_plugins = outside.path().join("plugins");
    fs::create_dir_all(root.path().join("plugins")).unwrap();
    fs::create_dir_all(&outside_plugins).unwrap();
    write_file(&outside_plugins.join("user-notes.txt"), b"keep these notes");

    let result = run_operation_after_swapping_plugins_for_junction(
        root.path(),
        &outside_plugins,
        "install_checked",
        |path: &Path| install_at(path, CURRENT),
    );

    assert!(
        result.is_err(),
        "install must fail when the checked plugins directory becomes a junction \
         while the config-root lock is held"
    );
    assert!(
        !outside_plugins.join("tuvis-route-observer").exists(),
        "junction target must not receive observer files"
    );
    assert_eq!(
        fs::read(outside_plugins.join("user-notes.txt")).unwrap(),
        b"keep these notes",
        "existing files under the junction target must stay untouched"
    );
}

#[cfg(windows)]
#[test]
fn windows_uninstall_rejects_junction_swapped_in_while_waiting_for_lock() {
    let root = TempDir::new().unwrap();
    let outside = TempDir::new().unwrap();
    install_at(root.path(), CURRENT).unwrap();
    install_at(outside.path(), CURRENT).unwrap();
    let outside_plugins = outside.path().join("plugins");
    let outside_observer = outside_plugins.join("tuvis-route-observer");
    let plugin_before = fs::read(outside_observer.join("tui.mjs")).unwrap();
    let marker_before = fs::read(outside_observer.join(".tuvis-observer-sha256")).unwrap();

    let result = run_operation_after_swapping_plugins_for_junction(
        root.path(),
        &outside_plugins,
        "uninstall_checked",
        |path: &Path| uninstall_at(path),
    );

    assert!(
        result.is_err(),
        "uninstall must fail when the checked plugins directory becomes a junction \
         while the config-root lock is held"
    );
    assert_eq!(
        fs::read(outside_observer.join("tui.mjs")).unwrap(),
        plugin_before,
        "junction target plugin must not be deleted"
    );
    assert_eq!(
        fs::read(outside_observer.join(".tuvis-observer-sha256")).unwrap(),
        marker_before,
        "junction target marker must not be deleted"
    );
}

// ---------------------------------------------------------------------------
// Windows：叶目录不是 junction，而是一个**普通目录**时，锁内
// `reject_linked_parents` 不拦，`windows_directory_ids` 只比对配置根与
// `plugins` 两级——叶目录在锁等待窗口内被换成另一个普通目录不会被发现。
// 审查要求安装器在写入前拒绝这种「已检查叶目录已被替换」的场景。
// ---------------------------------------------------------------------------

#[cfg(windows)]
#[test]
fn windows_install_rejects_ordinary_leaf_directory_replaced_while_waiting_for_lock() {
    let root = TempDir::new().unwrap();
    let leaf = root.path().join("plugins/tuvis-route-observer");
    fs::create_dir_all(&leaf).unwrap();
    write_file(&leaf.join("user-notes.txt"), b"keep these notes");

    // 替换目录是普通目录（非 junction）：锁内链接检查不会命中。
    let replacement = root.path().join("replacement-observer");
    fs::create_dir(&replacement).unwrap();
    write_file(&replacement.join("sentinel.txt"), b"replacement directory");

    let moved = root.path().join("observer-before-swap");
    let result = run_operation_after_swap_while_lock_held(
        root.path(),
        "install_checked",
        || {
            fs::rename(&leaf, &moved).expect("move the checked observer leaf aside");
            fs::rename(&replacement, &leaf).expect("replace the checked observer leaf");
        },
        |path: &Path| install_at(path, CURRENT),
    );

    assert!(
        result.is_err(),
        "install must fail when the checked leaf observer directory is replaced \
         by another ordinary directory while the config-root lock is held; got {result:?}"
    );
    for artifact in [
        "tui.mjs",
        ".tuvis-observer-sha256",
        ".tuvis-tui.mjs.tmp",
        ".tuvis-observer-sha256.tmp",
    ] {
        assert!(
            !leaf.join(artifact).exists(),
            "replacement leaf must not receive observer artifact {artifact}"
        );
    }
    assert_eq!(
        fs::read(leaf.join("sentinel.txt")).unwrap(),
        b"replacement directory",
        "replacement directory contents must stay untouched"
    );
    assert_eq!(
        fs::read(moved.join("user-notes.txt")).unwrap(),
        b"keep these notes",
        "moved-aside leaf contents must stay untouched"
    );
}
