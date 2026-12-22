//! Windows Codex Native Dev · profile 解析、三态分流与运行策略纯逻辑测试。
//!
//! `src-tauri/src/remote/mod.rs` 的模块声明由编排代理统一添加；在声明就位之前，本
//! 测试以**路径级挂载**（`#[path]`）编译同一源文件，取得真实的 RED/GREEN 证据，不
//! 依赖模块注册进度（设计 §6 步骤 0 明确允许「路径级 test harness 挂载」）。
//!
//! 本测试只覆盖纯逻辑，不启动监听、不读写真实 `%LOCALAPPDATA%`、不建库、不发送。
#![cfg(windows)]

#[allow(dead_code)]
#[path = "../src/remote/windows_codex_dev_runtime.rs"]
mod dev_runtime;

use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};

use dev_runtime as d;

const THREAD_ID: &str = "3f1c2a9b-8d4e-4c5f-9a6b-1e2d3c4b5a60";
const TEST_BASE: &str = r"C:\Users\dev\AppData\Local";

// ============================================================
// 测试夹具
// ============================================================

fn profile_json(enabled: bool, listen_ip: &str) -> Vec<u8> {
    format!(
        r#"{{"version":1,"enabled":{enabled},"listenIp":"{listen_ip}","threadId":"{THREAD_ID}"}}"#
    )
    .into_bytes()
}

struct BytesSource(d::ProfileRead);

impl d::ProfileSource for BytesSource {
    fn read(&self) -> d::ProfileRead {
        self.0.clone()
    }
}

fn bytes_source(bytes: Vec<u8>) -> BytesSource {
    BytesSource(d::ProfileRead::Bytes(bytes))
}

struct MissingSource;

impl d::ProfileSource for MissingSource {
    fn read(&self) -> d::ProfileRead {
        d::ProfileRead::Missing
    }
}

struct UnreadableSource;

impl d::ProfileSource for UnreadableSource {
    fn read(&self) -> d::ProfileRead {
        d::ProfileRead::Unreadable
    }
}

fn fixed_ownership(raw: &[&str]) -> d::FixedLocalIpv4Ownership {
    d::FixedLocalIpv4Ownership {
        addresses: raw
            .iter()
            .map(|item| item.parse::<Ipv4Addr>().expect("测试 IP 必须合法"))
            .collect(),
    }
}

fn declared_profile() -> d::Profile {
    d::Profile {
        version: 1,
        enabled: true,
        listen_ip: "127.0.0.1".parse().expect("回环 IP"),
        thread_id: THREAD_ID.to_string(),
    }
}

/// 与 `policy_for` 同源的 permit：绑定事实按策略会派生的路径与 profile 生成，
/// 因此「一致即通过」。任何一项改坏必须被 `ScopedDevPolicy::new` 拒绝。
fn native_dev_permit_for(profile: &d::Profile) -> d::ScopedDevStartupPermit {
    d::ScopedDevStartupPermit::test_binding_permit(
        d::BuildAssembly::NativeDev,
        Path::new(TEST_BASE),
        profile,
    )
}

fn policy_for(profile: d::Profile) -> d::ScopedDevPolicy {
    let permit = native_dev_permit_for(&profile);
    d::ScopedDevPolicy::new(permit, Path::new(TEST_BASE), profile)
        .expect("固定端口/根、完整装配与自洽绑定事实应可构造策略")
}

// ============================================================
// 1. profile v1 解析：字段白名单 / 类型 / 版本 / listenIp / threadId
// ============================================================

#[test]
fn valid_v1_profile_parses_with_exact_fields() {
    let parsed = d::parse_profile(&profile_json(true, "127.0.0.1")).expect("合法 v1 应解析成功");
    assert_eq!(
        parsed,
        d::Profile {
            version: 1,
            enabled: true,
            listen_ip: Ipv4Addr::new(127, 0, 0, 1),
            thread_id: THREAD_ID.to_string(),
        }
    );

    // 私有 LAN 在解析层合法；「本机是否拥有该地址」是状态层核验，不在这里拒绝。
    let lan = d::parse_profile(&profile_json(true, "192.168.1.20")).expect("私有 LAN 应可解析");
    assert_eq!(lan.listen_ip, Ipv4Addr::new(192, 168, 1, 20));

    // enabled:false 也必须通过结构解析（三态分流靠调用方判定）。
    let disabled = d::parse_profile(&profile_json(false, "127.0.0.1")).expect("合法关闭应可解析");
    assert!(!disabled.enabled);
}

#[test]
fn version_must_be_exactly_integer_one() {
    for raw in [
        r#"{"version":0,"enabled":true,"listenIp":"127.0.0.1","threadId":"3f1c2a9b-8d4e-4c5f-9a6b-1e2d3c4b5a60"}"#,
        r#"{"version":2,"enabled":true,"listenIp":"127.0.0.1","threadId":"3f1c2a9b-8d4e-4c5f-9a6b-1e2d3c4b5a60"}"#,
        r#"{"version":1.0,"enabled":true,"listenIp":"127.0.0.1","threadId":"3f1c2a9b-8d4e-4c5f-9a6b-1e2d3c4b5a60"}"#,
        r#"{"version":"1","enabled":true,"listenIp":"127.0.0.1","threadId":"3f1c2a9b-8d4e-4c5f-9a6b-1e2d3c4b5a60"}"#,
        r#"{"version":-1,"enabled":true,"listenIp":"127.0.0.1","threadId":"3f1c2a9b-8d4e-4c5f-9a6b-1e2d3c4b5a60"}"#,
    ] {
        assert_eq!(
            d::parse_profile(raw.as_bytes()).unwrap_err(),
            d::ProfileError::UnsupportedVersion,
            "版本必须逐字为整数 1：{raw}"
        );
    }
}

#[test]
fn every_field_is_required() {
    let cases = [
        (
            "version",
            r#"{"enabled":true,"listenIp":"127.0.0.1","threadId":"3f1c2a9b-8d4e-4c5f-9a6b-1e2d3c4b5a60"}"#,
        ),
        (
            "enabled",
            r#"{"version":1,"listenIp":"127.0.0.1","threadId":"3f1c2a9b-8d4e-4c5f-9a6b-1e2d3c4b5a60"}"#,
        ),
        (
            "listenIp",
            r#"{"version":1,"enabled":true,"threadId":"3f1c2a9b-8d4e-4c5f-9a6b-1e2d3c4b5a60"}"#,
        ),
        (
            "threadId",
            r#"{"version":1,"enabled":true,"listenIp":"127.0.0.1"}"#,
        ),
    ];
    for (field, raw) in cases {
        assert_eq!(
            d::parse_profile(raw.as_bytes()).unwrap_err(),
            d::ProfileError::MissingField(field),
            "缺字段必须拒绝：{field}"
        );
    }
}

#[test]
fn unknown_extra_field_is_rejected_by_whitelist() {
    let raw = r#"{"version":1,"enabled":true,"listenIp":"127.0.0.1","threadId":"3f1c2a9b-8d4e-4c5f-9a6b-1e2d3c4b5a60","approval":"x"}"#;
    assert_eq!(
        d::parse_profile(raw.as_bytes()).unwrap_err(),
        d::ProfileError::UnknownField("approval".to_string())
    );
}

#[test]
fn duplicate_field_is_rejected() {
    let raw = r#"{"version":1,"version":1,"enabled":true,"listenIp":"127.0.0.1","threadId":"3f1c2a9b-8d4e-4c5f-9a6b-1e2d3c4b5a60"}"#;
    assert_eq!(
        d::parse_profile(raw.as_bytes()).unwrap_err(),
        d::ProfileError::DuplicateField
    );
}

#[test]
fn field_types_are_strict() {
    let cases = [
        (
            "enabled",
            r#"{"version":1,"enabled":"true","listenIp":"127.0.0.1","threadId":"3f1c2a9b-8d4e-4c5f-9a6b-1e2d3c4b5a60"}"#,
        ),
        (
            "listenIp",
            r#"{"version":1,"enabled":true,"listenIp":16777343,"threadId":"3f1c2a9b-8d4e-4c5f-9a6b-1e2d3c4b5a60"}"#,
        ),
        (
            "threadId",
            r#"{"version":1,"enabled":true,"listenIp":"127.0.0.1","threadId":true}"#,
        ),
    ];
    for (field, raw) in cases {
        assert_eq!(
            d::parse_profile(raw.as_bytes()).unwrap_err(),
            d::ProfileError::WrongFieldType(field),
            "字段类型必须严格：{field}"
        );
    }
}

#[test]
fn thread_id_must_be_one_lowercase_uuid() {
    for bad in [
        "3F1C2A9B-8D4E-4C5F-9A6B-1E2D3C4B5A60",  // 大写
        "3f1c2a9b8d4e4c5f9a6b1e2d3c4b5a60",      // 无连字符（32 hex）
        "3f1c2a9b-8d4e-4c5f-9a6b-1e2d3c4b5a6",   // 少一位
        "3f1c2a9b-8d4e-4c5f-9a6b-1e2d3c4b5a600", // 多一位
        "{3f1c2a9b-8d4e-4c5f-9a6b-1e2d3c4b5a60}",
        "3f1c2a9b-8d4e-4c5f-9a6b-1e2d3c4b5ag0",
        " 3f1c2a9b-8d4e-4c5f-9a6b-1e2d3c4b5a60",
        "",
    ] {
        let raw =
            format!(r#"{{"version":1,"enabled":true,"listenIp":"127.0.0.1","threadId":"{bad}"}}"#);
        assert_eq!(
            d::parse_profile(raw.as_bytes()).unwrap_err(),
            d::ProfileError::ThreadIdInvalid,
            "threadId 必须逐字小写 UUID：{bad:?}"
        );
    }
}

#[test]
fn listen_ip_whitelist_rejects_unspecified_public_and_special_addresses() {
    for bad in [
        "0.0.0.0",         // 全接口：设计明确不用
        "8.8.8.8",         // 公网
        "169.254.10.1",    // 链路本地
        "100.64.0.1",      // CGNAT
        "255.255.255.255", // 广播
        "224.0.0.1",       // 组播
        "::1",             // 非 IPv4
        "127.0.0.1 ",      // 不做 trim
        "localhost",
        "",
    ] {
        assert_eq!(
            d::parse_profile(&profile_json(true, bad)).unwrap_err(),
            d::ProfileError::ListenIpNotAllowed,
            "listenIp 只接受本机回环或 RFC1918 私有 IPv4：{bad:?}"
        );
    }
}

#[test]
fn profile_size_limit_is_enforced_before_parse() {
    let mut exact = profile_json(true, "127.0.0.1");
    exact.resize(d::PROFILE_MAX_BYTES, b' ');
    assert_eq!(exact.len(), d::PROFILE_MAX_BYTES);
    assert!(
        d::parse_profile(&exact).is_ok(),
        "恰好等于上限且 JSON 合法（含尾随空白）应接受"
    );

    let mut over = exact;
    over.push(b' ');
    assert_eq!(
        d::parse_profile(&over).unwrap_err(),
        d::ProfileError::TooLarge
    );
}

#[test]
fn malformed_top_level_forms_are_distinguished() {
    for bad in [b"{".as_slice(), b"".as_slice(), b"not json".as_slice()] {
        assert_eq!(
            d::parse_profile(bad).unwrap_err(),
            d::ProfileError::MalformedJson
        );
    }
    for not_object in [
        b"[]".as_slice(),
        b"null".as_slice(),
        b"\"profile\"".as_slice(),
    ] {
        assert_eq!(
            d::parse_profile(not_object).unwrap_err(),
            d::ProfileError::NotAnObject
        );
    }
    // JSON 值后的尾随非空白内容不是合法 profile。
    let mut trailing = profile_json(true, "127.0.0.1");
    trailing.extend_from_slice(b" {}");
    assert_eq!(
        d::parse_profile(&trailing).unwrap_err(),
        d::ProfileError::MalformedJson
    );
}

// ============================================================
// 2. 三态分流：Absent / Disabled / Declared；失败绝不等于 Absent
// ============================================================

#[test]
fn missing_file_is_absent() {
    let state = d::profile_state(&MissingSource, &fixed_ownership(&[])).expect("不存在不是错误");
    assert_eq!(state, d::ProfileState::Absent);
    assert!(state.is_absent());
}

#[test]
fn valid_disabled_profile_is_disabled() {
    // 关闭的 profile 不消费 listenIp 所有权（换网络后仍可回到普通入口）。
    let state = d::profile_state(
        &bytes_source(profile_json(false, "192.168.1.20")),
        &fixed_ownership(&[]),
    )
    .expect("合法关闭应解析成功");
    match state {
        d::ProfileState::Disabled(profile) => assert!(!profile.enabled),
        other => panic!("应得到 Disabled，实际 {other:?}"),
    }
}

#[test]
fn enabled_profile_becomes_declared_only_after_ownership_check() {
    let owned = d::profile_state(
        &bytes_source(profile_json(true, "192.168.1.20")),
        &fixed_ownership(&["192.168.1.20"]),
    )
    .expect("本机拥有的私有 LAN 应声明成功");
    assert!(owned.is_declared());
    assert_eq!(
        owned.profile().map(|profile| profile.listen_ip),
        Some(Ipv4Addr::new(192, 168, 1, 20))
    );
}

#[test]
fn enabled_profile_with_foreign_lan_ip_is_rejected_not_absent() {
    let result = d::profile_state(
        &bytes_source(profile_json(true, "192.168.1.20")),
        &fixed_ownership(&["192.168.1.21"]),
    );
    assert_eq!(
        result.unwrap_err(),
        d::ProfileError::ListenIpNotLocalOwned,
        "非本机拥有的 LAN 地址必须是已声明的失败"
    );
}

#[test]
fn loopback_is_accepted_without_interface_enumeration() {
    // 回环地址恒属本机：注入的网卡表为空也必须接受。
    let state = d::profile_state(
        &bytes_source(profile_json(true, "127.0.0.1")),
        &fixed_ownership(&[]),
    )
    .expect("回环地址应接受");
    assert!(state.is_declared());
}

#[test]
fn format_error_is_a_declared_failure_never_absent() {
    for bad in [
        b"{".to_vec(),
        b"[]".to_vec(),
        br#"{"version":2,"enabled":true,"listenIp":"127.0.0.1","threadId":"3f1c2a9b-8d4e-4c5f-9a6b-1e2d3c4b5a60"}"#.to_vec(),
        br#"{"version":1,"enabled":true,"listenIp":"0.0.0.0","threadId":"3f1c2a9b-8d4e-4c5f-9a6b-1e2d3c4b5a60"}"#.to_vec(),
    ] {
        let result = d::profile_state(&bytes_source(bad), &fixed_ownership(&[]));
        assert!(
            result.is_err(),
            "格式错/字段越界必须是拒绝，不能折成 Absent"
        );
    }

    // 存在但不可读同样是已声明的失败。
    let unreadable = d::profile_state(&UnreadableSource, &fixed_ownership(&[]));
    assert_eq!(unreadable.unwrap_err(), d::ProfileError::FileUnreadable);
}

#[test]
fn disabled_profile_still_requires_valid_fields() {
    // 「合法 enabled:false」前提是结构合法；坏字段仍是拒绝而不是 Disabled。
    let result = d::profile_state(
        &bytes_source(profile_json(false, "0.0.0.0")),
        &fixed_ownership(&[]),
    );
    assert_eq!(result.unwrap_err(), d::ProfileError::ListenIpNotAllowed);
}

// ============================================================
// 3. 核验层：enabled:true 但任何核验失败都必须拒绝
// ============================================================

#[test]
fn declared_profile_with_all_checks_proven_passes() {
    d::verify_declared_profile(
        &declared_profile(),
        &fixed_ownership(&[]),
        &d::DeclaredProfileChecks::all_proven(),
    )
    .expect("全部证明成立时应通过");
}

#[test]
fn declared_profile_rejects_each_refused_check() {
    let mut checks = d::DeclaredProfileChecks::all_proven();
    checks.device_approval_bound = d::CheckOutcome::Refused;
    assert_eq!(
        d::verify_declared_profile(&declared_profile(), &fixed_ownership(&[]), &checks)
            .unwrap_err(),
        d::ProfileError::ApprovalMissing
    );

    let mut checks = d::DeclaredProfileChecks::all_proven();
    checks.runtime_root_isolated = d::CheckOutcome::Refused;
    assert_eq!(
        d::verify_declared_profile(&declared_profile(), &fixed_ownership(&[]), &checks)
            .unwrap_err(),
        d::ProfileError::RuntimeRootNotIsolated
    );

    let mut checks = d::DeclaredProfileChecks::all_proven();
    checks.listener_addr_verified = d::CheckOutcome::Refused;
    assert_eq!(
        d::verify_declared_profile(&declared_profile(), &fixed_ownership(&[]), &checks)
            .unwrap_err(),
        d::ProfileError::ListenPortUnavailable
    );

    let mut checks = d::DeclaredProfileChecks::all_proven();
    checks.reader_verified = d::CheckOutcome::Refused;
    assert_eq!(
        d::verify_declared_profile(&declared_profile(), &fixed_ownership(&[]), &checks)
            .unwrap_err(),
        d::ProfileError::ReaderNotVerified
    );

    let mut checks = d::DeclaredProfileChecks::all_proven();
    checks.build_assembled = d::CheckOutcome::Refused;
    assert_eq!(
        d::verify_declared_profile(&declared_profile(), &fixed_ownership(&[]), &checks)
            .unwrap_err(),
        d::ProfileError::BuildNotAssembled
    );
}

#[test]
fn declared_profile_revalidates_listen_ip_ownership() {
    let mut profile = declared_profile();
    profile.listen_ip = "192.168.1.20".parse().expect("LAN IP");
    let checks = d::DeclaredProfileChecks::all_proven();

    assert_eq!(
        d::verify_declared_profile(&profile, &fixed_ownership(&[]), &checks).unwrap_err(),
        d::ProfileError::ListenIpNotLocalOwned
    );
    assert!(
        d::verify_declared_profile(&profile, &fixed_ownership(&["192.168.1.20"]), &checks).is_ok()
    );
}

#[test]
fn disabled_profile_cannot_enter_dedicated_startup() {
    let mut profile = declared_profile();
    profile.enabled = false;
    assert_eq!(
        d::verify_declared_profile(
            &profile,
            &fixed_ownership(&[]),
            &d::DeclaredProfileChecks::all_proven()
        )
        .unwrap_err(),
        d::ProfileError::ProfileNotEnabled
    );
}

// ============================================================
// 4. 默认入口 / 显式入口的分流计划
// ============================================================

#[test]
fn default_entry_keeps_normal_dev_without_a_declared_profile() {
    assert_eq!(
        d::plan_default_entry(Ok(d::ProfileState::Absent)).unwrap(),
        d::DevLaunchPlan::NormalDev
    );
    let disabled = d::ProfileState::Disabled(declared_profile_with_enabled(false));
    assert_eq!(
        d::plan_default_entry(Ok(disabled)).unwrap(),
        d::DevLaunchPlan::NormalDev
    );
}

#[test]
fn default_entry_uses_dedicated_runtime_for_declared_profile() {
    let declared = d::ProfileState::Declared(declared_profile());
    assert_eq!(
        d::plan_default_entry(Ok(declared)).unwrap(),
        d::DevLaunchPlan::DedicatedDev
    );
}

#[test]
fn default_entry_propagates_declared_failures() {
    let failed = d::plan_default_entry(Err(d::ProfileError::MalformedJson));
    assert_eq!(failed.unwrap_err(), d::ProfileError::MalformedJson);
}

#[test]
fn explicit_entry_requires_a_valid_enabled_profile() {
    // 显式命令即使 profile 不存在也属于「已请求启动」：必须拒绝。
    assert_eq!(
        d::plan_explicit_entry(Ok(d::ProfileState::Absent)).unwrap_err(),
        d::ProfileError::ProfileRequestedButAbsent
    );
    let disabled = d::ProfileState::Disabled(declared_profile_with_enabled(false));
    assert_eq!(
        d::plan_explicit_entry(Ok(disabled)).unwrap_err(),
        d::ProfileError::ProfileNotEnabled
    );
    let declared = d::ProfileState::Declared(declared_profile());
    assert_eq!(
        d::plan_explicit_entry(Ok(declared)).unwrap(),
        d::DevLaunchPlan::DedicatedDev
    );
    assert_eq!(
        d::plan_explicit_entry(Err(d::ProfileError::ListenPortUnavailable)).unwrap_err(),
        d::ProfileError::ListenPortUnavailable
    );
}

fn declared_profile_with_enabled(enabled: bool) -> d::Profile {
    let mut profile = declared_profile();
    profile.enabled = enabled;
    profile
}

// ============================================================
// 5. 固定端口 / 固定运行根 / 固定 Cookie
// ============================================================

#[test]
fn listen_port_is_fixed_at_19431_and_foreign_ports_are_rejected() {
    assert_eq!(d::FIXED_LISTEN_PORT, 19431);
    assert_eq!(d::FORBIDDEN_LISTEN_PORTS, [0, 9420, 19430]);
    assert_eq!(
        d::listen_addr_for("127.0.0.1".parse().expect("回环 IP")),
        SocketAddr::from(([127, 0, 0, 1], 19431))
    );
    assert!(d::ensure_fixed_listen_port(19431).is_ok());
    for foreign in [9420u16, 19430, 0, 19432, 1] {
        assert_eq!(
            d::ensure_fixed_listen_port(foreign).unwrap_err(),
            d::ProfileError::ForeignListenPort(foreign),
            "只接受固定 19431（拒绝日用 9420 / M1 19430 / 自动端口 0）"
        );
    }
    // 策略的监听地址恒为固定端口，且不随 profile 的其它字段漂移。
    assert_eq!(
        policy_for(declared_profile()).listen_addr(),
        SocketAddr::from(([127, 0, 0, 1], 19431))
    );
}

#[test]
fn policy_paths_derive_only_from_local_app_data() {
    let policy = policy_for(declared_profile());
    let dev_root = PathBuf::from(r"C:\Users\dev\AppData\Local\Tuvis\CodexNativeDev");
    let runtime_root = dev_root.join("runtime");

    assert_eq!(
        policy.profile_path(),
        dev_root.join("profile.json").as_path()
    );
    assert_eq!(policy.runtime_root(), runtime_root.as_path());
    assert_eq!(policy.state_dir(), runtime_root.join(".tuvis").as_path());
    assert_eq!(
        policy.db_path(),
        runtime_root.join(".tuvis").join("tuvis.db").as_path()
    );
    assert_eq!(
        policy.approved_device_file(),
        runtime_root
            .join(".tuvis")
            .join("codex-native-dev-approved-device")
            .as_path()
    );
    assert_eq!(policy.approved_thread_id(), THREAD_ID);
}

#[test]
fn local_app_data_must_be_absolute_and_non_empty() {
    assert_eq!(
        d::local_app_data_from(None).unwrap_err(),
        d::ProfileError::LocalAppDataUnavailable
    );
    assert_eq!(
        d::local_app_data_from(Some(std::ffi::OsStr::new(""))).unwrap_err(),
        d::ProfileError::LocalAppDataUnavailable
    );
    assert_eq!(
        d::local_app_data_from(Some(std::ffi::OsStr::new(r"relative\AppData\Local"))).unwrap_err(),
        d::ProfileError::BasePathNotAbsolute
    );
    assert!(d::local_app_data_from(Some(std::ffi::OsStr::new(TEST_BASE))).is_ok());

    // 路径派生同样拒绝相对根，绝不跟随当前目录。
    assert_eq!(
        d::profile_path_for(Path::new(r"relative\AppData\Local")).unwrap_err(),
        d::ProfileError::BasePathNotAbsolute
    );
    assert_eq!(
        d::runtime_root_for(Path::new("")).unwrap_err(),
        d::ProfileError::BasePathNotAbsolute
    );
}

#[test]
fn device_cookie_name_is_dedicated_and_distinct() {
    assert_eq!(d::DEVICE_COOKIE_NAME, "mam_nq_dev_device");
    // 端口不隔离 Cookie 名：必须与日用/M1/UIA 凭据名互不相同。
    assert_ne!(
        d::DEVICE_COOKIE_NAME,
        multi_agents_manager_lib::remote::gate::COOKIE_NAME
    );
    // M1 原生队列家族只在 Windows debug + 相关 feature（或 lib 单测）下编入；
    // 普通构建里该模块整体不存在，故这条比较必须与家族同谓词。
    #[cfg(any(
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope"
    ))]
    assert_ne!(
        d::DEVICE_COOKIE_NAME,
        multi_agents_manager_lib::remote::codex_native_queue::DEVICE_COOKIE_NAME
    );
    assert_ne!(d::DEVICE_COOKIE_NAME, "mam_uia_candidate_device");
    assert_eq!(
        policy_for(declared_profile()).device_cookie_name(),
        d::DEVICE_COOKIE_NAME
    );
}

// ============================================================
// 6. ScopedDevPolicy 的构造约束与「不翻转全局」
// ============================================================

#[test]
fn policy_requires_full_native_dev_assembly() {
    let profile = declared_profile();
    let permit = d::ScopedDevStartupPermit::test_binding_permit(
        d::BuildAssembly::ScopedWithoutNativeSender,
        Path::new(TEST_BASE),
        &profile,
    );
    assert_eq!(
        d::ScopedDevPolicy::new(permit, Path::new(TEST_BASE), profile).unwrap_err(),
        d::ProfileError::BuildNotAssembled
    );
}

#[test]
fn policy_requires_enabled_profile() {
    let profile = declared_profile_with_enabled(false);
    let permit = native_dev_permit_for(&profile);
    assert_eq!(
        d::ScopedDevPolicy::new(permit, Path::new(TEST_BASE), profile).unwrap_err(),
        d::ProfileError::ProfileNotEnabled
    );
}

#[test]
fn policy_rejects_hand_built_unspecified_ip() {
    // 纵深防御：即使调用方绕过 profile 解析手拼 Profile，0.0.0.0 也不能进入监听策略。
    let mut profile = declared_profile();
    profile.listen_ip = Ipv4Addr::UNSPECIFIED;
    let permit = native_dev_permit_for(&declared_profile());
    assert_eq!(
        d::ScopedDevPolicy::new(permit, Path::new(TEST_BASE), profile).unwrap_err(),
        d::ProfileError::ListenIpNotAllowed
    );
}

#[test]
fn policy_construction_does_not_flip_global_candidate_flag() {
    // M1 原生队列家族在普通构建里整体不编入——那种构建下不存在可被翻转的
    // 全局候选运行态，本断言的前提（`candidate_enabled()` 可读）也不成立。
    // 因此本用例只在家族同一谓词下运行；策略自身的「不写全局」性质另由
    // 结构保证（`ScopedDevPolicy` 没有任何写全局的路径）。
    #[cfg(any(
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope"
    ))]
    {
        let before = multi_agents_manager_lib::remote::codex_native_queue::candidate_enabled();
        assert!(
            !before,
            "测试进程开始时不得已有原生队列全局运行态（否则断言无意义）"
        );

        let policy = policy_for(declared_profile());
        let runtime = d::WindowsCodexDevRuntime::new(policy);
        assert_eq!(
            runtime.policy().listen_addr(),
            SocketAddr::from(([127, 0, 0, 1], 19431))
        );

        // 专用策略/运行时的存在不得翻转普通 `candidate_enabled()`（进而不得改变
        // `remote::STATE` 的普通行为）。
        assert_eq!(
            multi_agents_manager_lib::remote::codex_native_queue::candidate_enabled(),
            before,
            "ScopedDevPolicy 不得写全局候选运行态"
        );
    }
}

#[test]
fn runtime_skeletons_are_explicitly_not_wired() {
    let runtime = std::sync::Arc::new(d::WindowsCodexDevRuntime::new(policy_for(
        declared_profile(),
    )));

    let router = d::windows_codex_native_dev_router(std::sync::Arc::clone(&runtime));
    assert_eq!(router.err(), Some(d::DevRuntimeError::NotWired));

    let tokio_runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("构建最小 tokio runtime");
    let served = tokio_runtime.block_on(d::serve_windows_codex_native_dev_listener(runtime));
    assert_eq!(served.err(), Some(d::DevRuntimeError::NotWired));
}

// ============================================================
// 7. 专用 router 的结构性关闭（路由表断言，不启动 HTTP）
// ============================================================

#[test]
fn dedicated_route_allowlist_is_exact_and_unique() {
    let mut paths: Vec<&str> = d::DEV_ALLOWED_API_ROUTES
        .iter()
        .map(|(path, _)| *path)
        .collect();
    let count = paths.len();
    paths.sort_unstable();
    paths.dedup();
    assert_eq!(count, paths.len(), "允许表不得有重复路径");

    for (path, methods) in d::DEV_ALLOWED_API_ROUTES {
        assert!(path.starts_with('/'), "允许路径必须带前导斜杠：{path}");
        assert!(
            !path.contains('*') && !path.contains('?') && !path.contains('{'),
            "允许表只接受字面路径：{path}"
        );
        assert!(!methods.is_empty(), "允许路径必须声明方法：{path}");
        for method in *methods {
            assert!(*method == "GET" || *method == "POST", "只允许 GET/POST");
        }
    }
}

#[test]
fn dedicated_request_verdict_allows_only_the_minimal_surface() {
    let allowed = [
        ("GET", "/m"),
        ("GET", "/m/"),
        ("GET", "/m/assets/mobile-FHzsLR_5.js"),
        ("GET", "/m/assets/mobile-DiskwHJB.css"),
        ("GET", "/m/assets/logo-dark-DrTKbMwc.png"),
        ("GET", "/m/manifest.json"),
        ("GET", "/m/icon-mobile.png"),
        ("POST", "/m/api/v1/pair/pin"),
        ("GET", "/m/api/v1/pair/status"),
        ("GET", "/m/api/v1/host"),
        ("GET", "/m/api/v1/channel"),
        ("GET", "/m/api/v1/ui-config"),
        ("GET", "/m/api/v1/sessions"),
        ("GET", "/m/api/v1/session-messages"),
        ("GET", "/m/api/v1/session-send-info"),
        ("POST", "/m/api/v1/session-send"),
        ("GET", "/m/api/v1/codex/thread"),
        ("GET", "/m/api/v1/codex/thread/events"),
        ("GET", "/m/api/v1/codex/action"),
    ];
    for (method, path) in allowed {
        assert_eq!(
            d::dev_request_verdict(method, path),
            d::DevRouteVerdict::Allowed,
            "应在最小允许面内：{method} {path}"
        );
    }
}

#[test]
fn dedicated_request_verdict_structurally_closes_unlisted_routes() {
    // 必须结构性关闭：未挂路由一律由专用 wrapper 直接 403/404，绝不回落普通 router。
    let closed = [
        // API 裸前缀 / 未知版本 / 尾斜杠 / 未知路径
        ("GET", "/m/api/v1"),
        ("GET", "/m/api/v1/"),
        ("GET", "/m/api/v2/sessions"),
        ("GET", "/m/api/v1/nope"),
        ("GET", "/m/api/v1/sessions/"),
        ("GET", "/m/api"),
        ("GET", "/m/api/anything"),
        // 方法不符
        ("POST", "/m/api/v1/sessions"),
        ("GET", "/m/api/v1/session-send"),
        ("POST", "/m/api/v1/session-send-info"),
        // 文件 / 附件 / 任意文件静态
        ("GET", "/m/api/v1/session-files"),
        ("POST", "/m/api/v1/session-attachment"),
        ("GET", "/m/api/v1/file"),
        ("GET", "/m/p1-fixture"),
        ("GET", "/m/secret.txt"),
        ("GET", "/m/assets/../profile.json"),
        ("GET", "/m/assets/%2e%2e/profile.json"),
        ("GET", "/m/assets/"),
        ("GET", "/m/assets/mobile.js/../../x"),
        ("GET", "/"),
        // 问答 / 审批 / 计划反馈
        ("GET", "/m/api/v1/session-question"),
        ("POST", "/m/api/v1/session-question/answer"),
        ("POST", "/m/api/v1/session-approve"),
        ("POST", "/m/api/v1/session-plan-feedback"),
        ("GET", "/m/api/v1/dsh/questions"),
        ("POST", "/m/api/v1/dsh/questions/answer"),
        // 终端 / 会话控制 / 控制台 / 后台 worker
        ("GET", "/m/api/v1/terminal"),
        ("POST", "/m/api/v1/session-open"),
        ("POST", "/m/api/v1/session-create"),
        ("GET", "/console/abc/"),
        ("GET", "/m/api/v1/worker/status"),
        ("GET", "/m/api/v1/events"),
        ("GET", "/m/api/v1/zcode/connection"),
        // 静态面不能冒充 API 路径
        ("GET", "/m/session-messages"),
    ];
    for (method, path) in closed {
        assert_eq!(
            d::dev_request_verdict(method, path),
            d::DevRouteVerdict::StructurallyClosed,
            "必须结构性关闭：{method} {path}"
        );
    }
}

// ============================================================
// 8. 拒绝码稳定（脚本只报步骤与 reason，不泄漏内容）
// ============================================================

#[test]
fn rejection_codes_are_stable_and_non_sensitive() {
    assert_eq!(
        d::ProfileError::FileUnreadable.code(),
        "codex_native_dev_profile_unreadable"
    );
    assert_eq!(
        d::ProfileError::MalformedJson.code(),
        "codex_native_dev_profile_malformed"
    );
    assert_eq!(
        d::ProfileError::TooLarge.code(),
        "codex_native_dev_profile_too_large"
    );
    assert_eq!(
        d::ProfileError::ListenIpNotLocalOwned.code(),
        "codex_native_dev_profile_listen_ip_not_local"
    );
    assert_eq!(
        d::ProfileError::ApprovalMissing.code(),
        "codex_native_dev_approval_missing"
    );
    assert_eq!(
        d::ProfileError::ReaderNotVerified.code(),
        "codex_native_dev_reader_not_verified"
    );
    assert_eq!(
        d::DevRuntimeError::NotWired.code(),
        "codex_native_dev_runtime_not_wired"
    );
}

// ============================================================
// 9. 缺口 1 · 监听地址断言（profile.listenIp 生效；0.0.0.0 被拒）
// ============================================================

#[test]
fn bound_listen_addr_must_equal_profile_listen_ip_and_fixed_port() {
    let loopback = Ipv4Addr::new(127, 0, 0, 1);
    let expected = SocketAddr::from(([127, 0, 0, 1], d::FIXED_LISTEN_PORT));
    assert_eq!(
        d::ensure_bound_listen_addr(expected, loopback),
        Ok(expected)
    );

    // profile.listenIp 为私有 LAN：实际地址必须是该 LAN 地址 + 19431。
    let lan = Ipv4Addr::new(192, 168, 1, 20);
    let lan_addr = SocketAddr::from(([192, 168, 1, 20], d::FIXED_LISTEN_PORT));
    assert_eq!(d::ensure_bound_listen_addr(lan_addr, lan), Ok(lan_addr));

    // 实际绑定 0.0.0.0（全接口）而 profile 声明 LAN/回环 ⇒ 必须拒绝就绪。
    let wildcard = SocketAddr::from(([0, 0, 0, 0], d::FIXED_LISTEN_PORT));
    assert_eq!(
        d::ensure_bound_listen_addr(wildcard, loopback).unwrap_err(),
        d::ProfileError::ListenIpNotLocalOwned
    );
    assert_eq!(
        d::ensure_bound_listen_addr(wildcard, lan).unwrap_err(),
        d::ProfileError::ListenIpNotLocalOwned
    );
    // 其它本机地址、其它端口同样不匹配。
    let other_ip = SocketAddr::from(([127, 0, 0, 2], d::FIXED_LISTEN_PORT));
    assert_eq!(
        d::ensure_bound_listen_addr(other_ip, loopback).unwrap_err(),
        d::ProfileError::ListenIpNotLocalOwned
    );
    let other_port = SocketAddr::from(([127, 0, 0, 1], 9420));
    assert_eq!(
        d::ensure_bound_listen_addr(other_port, loopback).unwrap_err(),
        d::ProfileError::ListenIpNotLocalOwned
    );
}

#[test]
fn bound_listen_addr_rejects_unspecified_profile_ip() {
    // profile 侧 0.0.0.0 即便「实际地址」也是 0.0.0.0，仍必须拒绝（不许绑全接口）。
    let wildcard = Ipv4Addr::UNSPECIFIED;
    let actual = SocketAddr::from(([0, 0, 0, 0], d::FIXED_LISTEN_PORT));
    assert_eq!(
        d::ensure_bound_listen_addr(actual, wildcard).unwrap_err(),
        d::ProfileError::ListenIpNotAllowed
    );
}

// ============================================================
// 10. 缺口 6 · permit 中根/DB/A/设备/读者事实与 policy 不一致时必须被拒
// ============================================================

struct PermitFacts {
    assembly: d::BuildAssembly,
    runtime_root: PathBuf,
    db_file_identity: Option<(u64, u64)>,
    approved_device_id: String,
    approved_thread_id: String,
    listen_addr: SocketAddr,
    reader_resolve_verified: bool,
    reader_verify_bound_verified: bool,
}

fn permit_with_mutation(
    profile: &d::Profile,
    mutate: impl FnOnce(&mut PermitFacts),
) -> d::ScopedDevStartupPermit {
    let base = d::ScopedDevStartupPermit::test_binding_permit(
        d::BuildAssembly::NativeDev,
        Path::new(TEST_BASE),
        profile,
    );
    let mut facts = PermitFacts {
        assembly: base.assembly(),
        runtime_root: base.runtime_root().to_path_buf(),
        db_file_identity: base.db_file_identity(),
        approved_device_id: base.approved_device_id().to_string(),
        approved_thread_id: base.approved_thread_id().to_string(),
        listen_addr: base.listen_addr(),
        reader_resolve_verified: base.reader_verified(),
        reader_verify_bound_verified: base.reader_verified(),
    };
    // 读者事实按「两项都成立」起步，便于单独翻坏其中一项。
    if base.reader_verified() {
        facts.reader_resolve_verified = true;
        facts.reader_verify_bound_verified = true;
    }
    mutate(&mut facts);
    d::ScopedDevStartupPermit::from_test_binding(
        facts.assembly,
        facts.runtime_root,
        facts.db_file_identity,
        facts.approved_device_id,
        facts.approved_thread_id,
        facts.listen_addr,
        facts.reader_resolve_verified,
        facts.reader_verify_bound_verified,
    )
}

#[test]
fn policy_rejects_every_inconsistent_permit_binding_fact() {
    let profile = declared_profile();
    assert!(
        d::ScopedDevPolicy::new(
            permit_with_mutation(&profile, |_| {}),
            Path::new(TEST_BASE),
            profile.clone()
        )
        .is_ok(),
        "未改动的 permit 应通过（对照组）"
    );

    // 运行根不一致（换根/别名逃逸）。
    let err = d::ScopedDevPolicy::new(
        permit_with_mutation(&profile, |facts| {
            facts.runtime_root = PathBuf::from(r"C:\Users\dev\AppData\Local\Tuvis\Other\runtime");
        }),
        Path::new(TEST_BASE),
        profile.clone(),
    )
    .unwrap_err();
    assert_eq!(err, d::ProfileError::PermitBindingMismatch);

    // 批准 A 不一致。
    let err = d::ScopedDevPolicy::new(
        permit_with_mutation(&profile, |facts| {
            facts.approved_thread_id = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".to_string();
        }),
        Path::new(TEST_BASE),
        profile.clone(),
    )
    .unwrap_err();
    assert_eq!(err, d::ProfileError::PermitBindingMismatch);

    // listener 地址不一致（端口漂移）。
    let err = d::ScopedDevPolicy::new(
        permit_with_mutation(&profile, |facts| {
            facts.listen_addr = SocketAddr::from(([127, 0, 0, 1], 9420));
        }),
        Path::new(TEST_BASE),
        profile.clone(),
    )
    .unwrap_err();
    assert_eq!(err, d::ProfileError::PermitBindingMismatch);

    // 批准设备 ID 缺失。
    let err = d::ScopedDevPolicy::new(
        permit_with_mutation(&profile, |facts| {
            facts.approved_device_id = String::new();
        }),
        Path::new(TEST_BASE),
        profile.clone(),
    )
    .unwrap_err();
    assert_eq!(err, d::ProfileError::PermitBindingMismatch);

    // 读者事实未证（Resolve 或 VerifyBoundA 任一失败）。
    for (resolve, verify) in [(false, true), (true, false), (false, false)] {
        let err = d::ScopedDevPolicy::new(
            permit_with_mutation(&profile, |facts| {
                facts.reader_resolve_verified = resolve;
                facts.reader_verify_bound_verified = verify;
            }),
            Path::new(TEST_BASE),
            profile.clone(),
        )
        .unwrap_err();
        assert_eq!(err, d::ProfileError::PermitBindingMismatch);
    }
}

#[test]
fn policy_rejects_unverified_db_file_identity() {
    let profile = declared_profile();
    // 守卫侧未取得身份（None）或零值身份都不得进入策略。
    for identity in [None, Some((0, 0)), Some((1, 0)), Some((0, 1))] {
        let err = d::ScopedDevPolicy::new(
            permit_with_mutation(&profile, |facts| {
                facts.db_file_identity = identity;
            }),
            Path::new(TEST_BASE),
            profile.clone(),
        )
        .unwrap_err();
        assert_eq!(err, d::ProfileError::PermitBindingMismatch, "{identity:?}");
    }
    // 非零身份（真实磁盘身份形态）必须通过。
    assert!(d::ScopedDevPolicy::new(
        permit_with_mutation(&profile, |facts| {
            facts.db_file_identity = Some((1234, 5678));
        }),
        Path::new(TEST_BASE),
        profile.clone()
    )
    .is_ok());
}
