//! 安装级绑定密钥的隔离契约测试。
//!
//! 待生产模块提供 `binding_key::{hmac_sha256, credential_fingerprint}` 后，
//! 由 `opencode_native` 模块以 `#[cfg(test)] mod binding_key_contract_tests;`
//! 接入。测试只使用固定内存数据，不访问系统凭据存储或用户目录。

use super::binding_key::{credential_fingerprint, hmac_sha256};

#[test]
fn hmac_sha256_matches_rfc_4231_case_1() {
    let key = [0x0b; 20];
    let expected = [
        0xb0, 0x34, 0x4c, 0x61, 0xd8, 0xdb, 0x38, 0x53, 0x5c, 0xa8, 0xaf, 0xce, 0xaf, 0x0b, 0xf1,
        0x2b, 0x88, 0x1d, 0xc2, 0x00, 0xc9, 0x83, 0x3d, 0xa7, 0x26, 0xe9, 0x37, 0x6c, 0x2e, 0x32,
        0xcf, 0xf7,
    ];
    assert_eq!(hmac_sha256(&key, b"Hi There"), expected);
}

#[test]
fn fingerprint_has_versioned_full_length_lowercase_digest() {
    let fingerprint = credential_fingerprint(&[7; 32], "http://127.0.0.1:4096", "secret");
    let digest = fingerprint
        .strip_prefix("v2:")
        .expect("keyed fingerprint must identify its version");
    assert_eq!(digest.len(), 64);
    assert!(digest
        .bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
}

#[test]
fn fingerprint_changes_when_endpoint_changes() {
    let key = [7; 32];
    assert_ne!(
        credential_fingerprint(&key, "http://127.0.0.1:4096", "secret"),
        credential_fingerprint(&key, "http://127.0.0.1:4097", "secret")
    );
}

#[test]
fn fingerprint_changes_when_password_changes() {
    let key = [7; 32];
    assert_ne!(
        credential_fingerprint(&key, "http://127.0.0.1:4096", "secret"),
        credential_fingerprint(&key, "http://127.0.0.1:4096", "other")
    );
}

#[test]
fn fingerprint_changes_when_installation_key_changes() {
    assert_ne!(
        credential_fingerprint(&[7; 32], "http://127.0.0.1:4096", "secret"),
        credential_fingerprint(&[8; 32], "http://127.0.0.1:4096", "secret")
    );
}

#[test]
fn fingerprint_encodes_field_boundaries_without_ambiguity() {
    let key = [7; 32];
    assert_ne!(
        credential_fingerprint(&key, "endpoint\0other", "password"),
        credential_fingerprint(&key, "endpoint", "other\0password")
    );
}

#[test]
fn fingerprint_is_deterministic_for_the_same_inputs() {
    let key = [7; 32];
    assert_eq!(
        credential_fingerprint(&key, "http://127.0.0.1:4096", "secret"),
        credential_fingerprint(&key, "http://127.0.0.1:4096", "secret")
    );
}
