//! OpenCode 旧终端交互退役后的策略契约（跨平台）。
//!
//! 背景：OpenCode 旧终端交互在全部平台退役后，`remote.opencode_interaction_policy`
//! 的历史值 `legacy_compatible` 不再具备授权语义；显式写回 `LegacyCompatible`
//! 必须被拒绝；其它 CLI 的旧交互许可与控制流**保持不变**（不受 OpenCode 退役
//! 与远端开关影响）。
//!
//! 本文件只走公开 API（`DeviceStore` + `opencode_native::policy`），全部内存库，
//! 零接触真实 `~/.tuvis`，零进程、零配置落盘。按 TDD 纪律：退役生产保护落地前，
//! 本组用例在非 macOS 平台应为 RED（当前 `legacy_retired()` 仅 macOS 为真），
//! 落地后全平台 GREEN。

use multi_agents_manager_lib::remote::pairing::DeviceStore;
use multi_agents_manager_lib::services::opencode_native::policy::{
    self, OpenCodeInteractionPolicy, LEGACY_DISABLED,
};
use multi_agents_manager_lib::session::AgentType;

/// 直接落库历史策略值（模拟旧版本留下的设置行；不经过 `write_policy`）。
fn seed_persisted_policy(store: &DeviceStore, value: &str) {
    store.with(|c| {
        c.execute(
            "INSERT OR REPLACE INTO settings (key,value) VALUES (?1,?2)",
            [policy::POLICY_KEY, value],
        )
        .unwrap();
    });
}

/// 直接读库的持久化策略值（只用于断言「拒绝路径不改写历史设置」）。
fn persisted_policy(store: &DeviceStore) -> Option<String> {
    store.with(|c| {
        c.query_row(
            "SELECT value FROM settings WHERE key=?1",
            [policy::POLICY_KEY],
            |row| row.get::<_, String>(0),
        )
        .ok()
    })
}

/// 退役后：库中残留的 `legacy_compatible` 不得再产生授权语义——读取归一为
/// `NativeOnly`，OpenCode 旧交互判定为不允许。跨平台同规格（含 Windows）。
#[test]
fn persisted_legacy_compatibility_is_ignored_after_retirement() {
    let store = DeviceStore::memory();
    seed_persisted_policy(&store, "legacy_compatible");

    assert_eq!(
        policy::read_policy(&store),
        OpenCodeInteractionPolicy::NativeOnly,
        "退役后历史 legacy_compatible 必须被忽略"
    );
    assert!(
        !policy::legacy_interaction_allowed(&store, AgentType::OpenCode),
        "退役后 OpenCode 旧交互必须不允许"
    );
}

/// 退役后：显式写回 `LegacyCompatible` 必须被拒绝（`OC_LEGACY_DISABLED`），
/// 且拒绝路径不得改写库中历史设置（保持只读审计面）。
#[test]
fn explicit_legacy_compatibility_write_is_rejected_after_retirement() {
    let store = DeviceStore::memory();
    seed_persisted_policy(&store, "legacy_compatible");

    let err = policy::write_policy(&store, OpenCodeInteractionPolicy::LegacyCompatible)
        .expect_err("退役后显式 LegacyCompatible 必须被拒绝");
    assert_eq!(err.code, LEGACY_DISABLED);
    assert_eq!(
        persisted_policy(&store).as_deref(),
        Some("legacy_compatible"),
        "拒绝路径不得改写历史设置行"
    );
    assert_eq!(
        policy::read_policy(&store),
        OpenCodeInteractionPolicy::NativeOnly,
        "拒绝后读取仍必须是 NativeOnly"
    );
}

/// 退役后：写 `NativeOnly` 仍被接受（幂等/正常路径），读取维持 `NativeOnly`；
/// 随后再写 `LegacyCompatible` 依然被拒绝（不存在「先写 NativeOnly 再回切」的缝）。
#[test]
fn native_only_write_stays_accepted_and_does_not_reenable_legacy() {
    let store = DeviceStore::memory();
    seed_persisted_policy(&store, "legacy_compatible");

    policy::write_policy(&store, OpenCodeInteractionPolicy::NativeOnly)
        .expect("NativeOnly 写入必须保持可用");
    assert_eq!(
        policy::read_policy(&store),
        OpenCodeInteractionPolicy::NativeOnly
    );

    let err = policy::write_policy(&store, OpenCodeInteractionPolicy::LegacyCompatible)
        .expect_err("回切 LegacyCompatible 必须被拒绝");
    assert_eq!(err.code, LEGACY_DISABLED);
}

/// 退役后：OpenCode 旧交互许可签发必须结构化拒绝（`OC_LEGACY_DISABLED`），
/// 即便库中残留 legacy_compatible 历史值。
#[test]
fn opencode_legacy_permit_is_rejected_after_retirement() {
    let store = DeviceStore::memory();
    seed_persisted_policy(&store, "legacy_compatible");

    match policy::acquire_legacy(&store, AgentType::OpenCode) {
        Err(err) => assert_eq!(err.code, LEGACY_DISABLED),
        Ok(_) => panic!("退役后不得准入 OpenCode 旧交互"),
    }
}

/// 其它 CLI 不受影响：退役后（含历史 legacy 值、远端开关显式关闭）其它工具
/// 的旧交互判定仍为允许，且许可签发仍走「无需许可」的 `Ok(None)`。
#[test]
fn other_cli_legacy_permit_is_unaffected_by_opencode_retirement() {
    let store = DeviceStore::memory();
    seed_persisted_policy(&store, "legacy_compatible");
    // 远端开关显式关闭（生产常量私有，此处按库键字面落库）：OpenCode 退役的新
    // 远端门不得波及其它 CLI 的许可路径。
    store.with(|c| {
        c.execute(
            "INSERT OR REPLACE INTO settings (key,value) VALUES ('remote.opencode_enabled','false')",
            [],
        )
        .unwrap();
    });

    let others = [
        AgentType::Claude,
        AgentType::Codex,
        AgentType::Kimi,
        AgentType::OpenClaw,
        AgentType::WorkBuddy,
        AgentType::ZCode,
        AgentType::Dsh,
    ];
    for agent in others {
        assert!(
            policy::legacy_interaction_allowed(&store, agent.clone()),
            "退役不得波及其它 CLI：{agent:?}"
        );
        assert!(
            policy::acquire_legacy(&store, agent)
                .expect("其它 CLI 许可签发必须保持 Ok")
                .is_none(),
            "其它 CLI 不得要求旧交互许可"
        );
    }
}
