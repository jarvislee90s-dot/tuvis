use multi_agents_manager_lib::services::opencode_native::BridgeInstall;
use std::fs;

fn integrity(installer: &BridgeInstall) -> serde_json::Value {
    serde_json::to_value(installer.status()).unwrap()["integrity"].clone()
}

#[test]
fn bridge_integrity_tracks_registration_conflict_and_manual_removal() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    let config_root = temp.path().join("config");
    let installer = BridgeInstall::production(&home, Some(&config_root));
    let config = installer.opencode_config();
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(
        config,
        "{\n  // keep user comment\n  \"plugins\": [\"other-plugin\"],\n  \"provider\": {\"keep\": true}\n}\n",
    )
    .unwrap();

    assert_eq!(integrity(&installer), "missing");
    installer.install().unwrap();
    assert_eq!(integrity(&installer), "current");
    let installed_config = fs::read_to_string(config).unwrap();
    assert!(installed_config.contains("// keep user comment"));
    assert!(installed_config.contains("other-plugin"));
    let plugin = std::path::PathBuf::from(installer.status().plugin_path);
    let owned_asset = fs::read(&plugin).unwrap();

    installer.uninstall().unwrap();
    assert_eq!(integrity(&installer), "partial");
    let without_entry = fs::read_to_string(config).unwrap();
    assert!(without_entry.contains("other-plugin"));
    assert!(without_entry.contains("// keep user comment"));
    installer.install().unwrap();
    assert_eq!(integrity(&installer), "current");

    let foreign_asset = b"foreign plugin bytes";
    fs::write(&plugin, foreign_asset).unwrap();
    let config_before_repair = fs::read(config).unwrap();
    let marker = plugin.parent().unwrap().join(".tuvis-bridge-sha256");
    let marker_before_repair = fs::read(&marker).unwrap();
    assert_eq!(integrity(&installer), "conflict");
    assert!(installer.install().is_err());
    assert_eq!(fs::read(&plugin).unwrap(), foreign_asset);
    assert_eq!(fs::read(config).unwrap(), config_before_repair);
    assert_eq!(fs::read(&marker).unwrap(), marker_before_repair);

    fs::write(&plugin, owned_asset).unwrap();
    assert_eq!(integrity(&installer), "current");
    installer.uninstall().unwrap();
    let config_before_cleanup = fs::read(config).unwrap();
    installer.remove_managed_assets().unwrap();
    assert!(!plugin.exists());
    assert!(!marker.exists());
    assert_eq!(fs::read(config).unwrap(), config_before_cleanup);
    let remaining = String::from_utf8(config_before_cleanup).unwrap();
    assert!(remaining.contains("other-plugin"));
    assert!(remaining.contains("// keep user comment"));
    assert!(remaining.contains("\"keep\": true"));
    assert_eq!(integrity(&installer), "missing");
}

#[test]
fn malformed_config_reports_unreadable() {
    let temp = tempfile::tempdir().unwrap();
    let installer = BridgeInstall::production(temp.path(), Some(&temp.path().join("config")));
    let config = installer.opencode_config();
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(config, b"{\"plugins\": [").unwrap();

    assert_eq!(integrity(&installer), "unreadable");
}
