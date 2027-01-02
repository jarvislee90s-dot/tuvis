//! OpenCode Windows 凭据绑定的密钥化比较值。
//! 本模块只计算摘要；密钥来源与冻结绑定尚须经独立持久化及代际校验。

use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;

/// RFC 2104 HMAC-SHA256；调用方负责保护密钥和输入。
#[cfg(test)]
pub(super) fn hmac_sha256(key: &[u8], input: &[u8]) -> [u8; 32] {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC supports arbitrary key lengths");
    mac.update(input);
    mac.finalize().into_bytes().into()
}

/// 域隔离且长度分帧的比较值，不能证明同值凭据的独立签发代际。
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(super) fn credential_fingerprint(key: &[u8; 32], endpoint: &str, password: &str) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC supports arbitrary key lengths");
    mac.update(b"tuvis-opencode-windows-credential-v2\0");
    for field in [endpoint.as_bytes(), password.as_bytes()] {
        mac.update(&(field.len() as u64).to_le_bytes());
        mac.update(field);
    }
    let digest = mac.finalize().into_bytes();
    let mut result = String::from("v2:");
    use std::fmt::Write;
    for byte in digest {
        let _ = write!(result, "{byte:02x}");
    }
    result
}
