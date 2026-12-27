use super::*;
use serde_json::json;

#[test]
fn agy_r6_ap03_default_silent_explicit_isolated_and_owned_cleanup() {
    let d = tempfile::tempdir().unwrap();
    let path = antigravity_hooks_config_path(d.path());
    let listener = d.path().join("tuvis-hook-listener");
    let events = crate::adapter::antigravity::ANTIGRAVITY_DEFAULT_HOOK_EVENTS;
    register_antigravity_hooks_in_file(&path, events, &listener).unwrap();
    let original = read_hooks_snapshot(&path).unwrap().value;
    assert!(!original.to_string().contains("PreToolUse"));
    assert!(register_antigravity_hooks_in_file(&path, &["PreToolUse"], &listener).is_err());
    let command = "'/shadow/tuvis-agy-approval'";
    let owner = install(&path, &listener, command).expect("independent opt-in");
    let mut installed = read_hooks_snapshot(&path).unwrap().value;
    assert_eq!(installed["hooks"], original["hooks"]);
    assert_eq!(
        installed[GROUP],
        json!({"PreToolUse":[{"matcher":"^read_file$","hooks":[{"type":"command","command":command,"timeout":90}]}]})
    );
    assert!(install(&path, &listener, command).is_err());
    assert!(verify(&path, &listener, &owner).is_ok());
    installed["custom"] = json!({"Stop":[{"command":"keep"}]});
    fs::write(&path, installed.to_string()).unwrap();
    assert!(verify(&path, &listener, &owner).is_err());
    remove(&path, &owner).unwrap();
    let after = read_hooks_snapshot(&path).unwrap().value;
    assert_eq!(after["custom"], installed["custom"]);
    assert_eq!(after["hooks"], original["hooks"]);
    assert!(after.get(GROUP).is_none());
}

#[test]
fn agy_r6_ap03_conflicting_extra_and_duplicate_entries_never_overwritten() {
    let d = tempfile::tempdir().unwrap();
    let path = antigravity_hooks_config_path(d.path());
    let listener = d.path().join("tuvis-hook-listener");
    let events = crate::adapter::antigravity::ANTIGRAVITY_DEFAULT_HOOK_EVENTS;
    register_antigravity_hooks_in_file(&path, events, &listener).unwrap();
    let original = fs::read_to_string(&path).unwrap();
    for prefix in [
        "\"hooks\":{},",
        "\"other\":{},",
        "\"tuvis-agy-approval\":{},",
    ] {
        let raw = original.replacen('{', &format!("{{{prefix}"), 1);
        fs::write(&path, &raw).unwrap();
        assert!(install(&path, &listener, "candidate").is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), raw);
    }
    fs::write(&path, &original).unwrap();
    let owner = install(&path, &listener, "candidate").expect("explicit setup");
    let changed = fs::read_to_string(&path)
        .unwrap()
        .replace("candidate", "user-customized");
    fs::write(&path, &changed).unwrap();
    assert!(remove(&path, &owner).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), changed);
}

#[test]
fn agy_r6_ap03_replaced_or_hardlinked_file_is_not_owned() {
    let d = tempfile::tempdir().unwrap();
    let path = antigravity_hooks_config_path(d.path());
    let listener = d.path().join("tuvis-hook-listener");
    let events = crate::adapter::antigravity::ANTIGRAVITY_DEFAULT_HOOK_EVENTS;
    register_antigravity_hooks_in_file(&path, events, &listener).unwrap();
    let owner = install(&path, &listener, "candidate").unwrap();
    let bytes = fs::read(&path).unwrap();
    fs::hard_link(&path, path.with_extension("second")).unwrap();
    assert!(remove(&path, &owner).is_err());
    assert_eq!(fs::read(&path).unwrap(), bytes);
    fs::remove_file(path.with_extension("second")).unwrap();
    fs::rename(&path, path.with_extension("old")).unwrap();
    fs::write(&path, &bytes).unwrap();
    assert!(verify(&path, &listener, &owner).is_err());
    assert!(remove(&path, &owner).is_err());
    assert_eq!(fs::read(&path).unwrap(), bytes);
    fs::remove_file(&path).unwrap();
    register_antigravity_hooks_in_file(&path, events, &listener).unwrap();
    fs::hard_link(&path, path.with_extension("link")).unwrap();
    assert!(install(&path, &listener, "candidate").is_err());
}

#[test]
fn agy_r6_ap03_does_not_claim_same_bytes_replaced_before_install_readback() {
    let d = tempfile::tempdir().unwrap();
    let path = antigravity_hooks_config_path(d.path());
    let listener = d.path().join("tuvis-hook-listener");
    let events = crate::adapter::antigravity::ANTIGRAVITY_DEFAULT_HOOK_EVENTS;
    register_antigravity_hooks_in_file(&path, events, &listener).unwrap();
    AFTER_RENAME.set(Some(|p| {
        let other = p.with_extension("other");
        fs::copy(p, &other).unwrap();
        fs::rename(other, p).unwrap();
    }));
    assert!(install(&path, &listener, "candidate").is_err());
    assert!(fs::read_to_string(path).unwrap().contains("PreToolUse"));
}

#[test]
fn agy_r6_ap03_windows_rejects_multiple_links_at_open() {
    assert_eq!(windows_hooks_identity(true, (1, 2), 1), Some((1, 2)));
    assert_eq!(windows_hooks_identity(true, (1, 2), 2), None);
    assert_eq!(windows_hooks_identity(false, (1, 2), 1), None);
}

#[cfg(unix)]
#[test]
fn agy_r6_ap03_swapped_stage_link_is_never_published_or_deleted() {
    let d = tempfile::tempdir().unwrap();
    let path = d.path().join("hooks.json");
    fs::write(&path, "{}").unwrap();
    let before = read_hooks_snapshot(&path).unwrap();
    let stage = stage_hooks(&path, "{\"edited\":true}", 23).unwrap();
    let tmp = stage.tmp.clone();
    let moved = d.path().join("moved");
    fs::rename(&tmp, &moved).unwrap();
    std::os::unix::fs::symlink(&moved, &tmp).unwrap();
    assert!(stage
        .publish(&path, &before.value, before.identity, &before.raw)
        .is_err());
    drop(stage);
    assert!(tmp.symlink_metadata().unwrap().is_symlink());
    assert_eq!(fs::read_to_string(path).unwrap(), "{}");
}
