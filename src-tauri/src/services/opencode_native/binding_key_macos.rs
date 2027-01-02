//! macOS 安装级绑定密钥存储（WP-4 / B7）。
//!
//! 关键安全契约：
//! - 正式构建（`#[cfg(all(target_os = "macos", not(debug_assertions)))]`）直接调用苹果原生
//!   原子新增接口 `SecItemAdd`（复用已锁定的 `security-framework-sys` 与 `core-foundation-sys`），
//!   **严禁**使用会覆盖已有条目的 `keyring::Entry::set_secret()`，也**严禁**在 `errSecDuplicateItem`
//!   后回退调用 `SecItemUpdate` 或先删后增。
//! - 调试与测试构建（`#[cfg(any(test, debug_assertions))]`）默认使用进程内受控隔离存储
//!   [`IsolatedMacosKeyStore`]，绝不访问或弹窗真实登录钥匙串。
//! - 已发布密钥丢失时禁止静默生成替代密钥：只读失败后由上层降级只读，并经
//!   [`retry_read_binding_key`] 供用户显式重试读取钥匙串。

use zeroize::Zeroizing;

use super::binding_key_init::{BindingKeyRegistry, BindingKeyStore, KeyError, SecretMaterial};
use super::types::{codes, NativeError};

/// 与苹果 Security.framework `SecBase.h` 对应的 `OSStatus` 常量。
pub(super) const ERR_SEC_SUCCESS: i32 = 0;
pub(super) const ERR_SEC_USER_CANCELED: i32 = -128;
pub(super) const ERR_SEC_NOT_AVAILABLE: i32 = -25291;
pub(super) const ERR_SEC_AUTH_FAILED: i32 = -25293;
pub(super) const ERR_SEC_DUPLICATE_ITEM: i32 = -25299;
pub(super) const ERR_SEC_ITEM_NOT_FOUND: i32 = -25300;
pub(super) const ERR_SEC_INTERACTION_NOT_ALLOWED: i32 = -25308;

/// 安装级绑定密钥固定长度（256 位）。
pub(super) const KEY_LEN: usize = 32;

/// 正式 macOS 钥匙串条目服务名与命名空间（与 debug 隔离命名空间严格分离）。
#[cfg(all(target_os = "macos", not(debug_assertions)))]
const KEYCHAIN_SERVICE: &str = "com.tuvis.opencode.binding-key.v2";
#[cfg(all(target_os = "macos", not(debug_assertions)))]
const KEYCHAIN_NAMESPACE: &str = "macos-keychain-release-v2";

/// 调试/测试隔离命名空间（绝不与正式钥匙串承诺值混淆）。
#[cfg(any(test, debug_assertions))]
const ISOLATED_NAMESPACE: &str = "macos-debug-isolated";

/// `SecItemCopyMatching` 状态映射结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ReadStatus {
    Found,
    NotFound,
    Err(KeyError),
}

/// 纯函数：将 `SecItemAdd` 返回的 `OSStatus` 精确映射为 `BindingKeyStore::create` 契约错误。
pub(super) fn map_sec_add_status(status: i32) -> Result<(), KeyError> {
    match status {
        ERR_SEC_SUCCESS => Ok(()),
        ERR_SEC_DUPLICATE_ITEM => Err(KeyError::AlreadyExists),
        ERR_SEC_USER_CANCELED
        | ERR_SEC_AUTH_FAILED
        | ERR_SEC_INTERACTION_NOT_ALLOWED
        | ERR_SEC_NOT_AVAILABLE => Err(KeyError::Unavailable),
        // 其余未预期 OSStatus 一律保守判为 Unavailable，绝不伪装成功或触发覆盖。
        _ => Err(KeyError::Unavailable),
    }
}

/// 纯函数：将 `SecItemCopyMatching` 返回的 `OSStatus` 精确映射为三态读取结果。
pub(super) fn map_sec_read_status(status: i32) -> ReadStatus {
    match status {
        ERR_SEC_SUCCESS => ReadStatus::Found,
        ERR_SEC_ITEM_NOT_FOUND => ReadStatus::NotFound,
        ERR_SEC_USER_CANCELED
        | ERR_SEC_AUTH_FAILED
        | ERR_SEC_INTERACTION_NOT_ALLOWED
        | ERR_SEC_NOT_AVAILABLE => ReadStatus::Err(KeyError::Unavailable),
        _ => ReadStatus::Err(KeyError::Unavailable),
    }
}

/// 纯函数：校验从钥匙串读出的原始密钥字节（必须恰好 32 字节且非全零）。
pub(super) fn decode_key_bytes(bytes: &[u8]) -> Result<Zeroizing<[u8; KEY_LEN]>, KeyError> {
    if bytes.len() != KEY_LEN {
        return Err(KeyError::Corrupt);
    }
    let mut key = Zeroizing::new([0u8; KEY_LEN]);
    key.copy_from_slice(bytes);
    if key.iter().all(|byte| *byte == 0) {
        return Err(KeyError::Corrupt);
    }
    Ok(key)
}

/// 显式重试读取已发布绑定密钥（纯只读：绝不生成替代密钥或写入注册表/钥匙串）。
///
/// 供 UI 在钥匙串被锁定/拒绝/暂不可用降级为只读后，提供「重试读取钥匙串」入口。
#[cfg_attr(not(test), allow(dead_code))] // WP-6 接线桌面/移动端重试命令时消费
pub(crate) fn retry_read_binding_key<V: BindingKeyStore, R: BindingKeyRegistry>(
    vault: &V,
    registry: &R,
) -> Result<SecretMaterial, KeyError> {
    super::binding_key_init::open_existing(vault, registry)
}

fn key_error_reason(error: KeyError) -> &'static str {
    match error {
        KeyError::Missing => "missing",
        KeyError::Unavailable => "unavailable",
        KeyError::Corrupt => "corrupt",
        KeyError::Mismatch => "mismatch",
        KeyError::NotPristine => "not_pristine",
        KeyError::AlreadyExists => "already_exists",
        KeyError::CommitUnknown => "commit_unknown",
    }
}

#[cfg_attr(not(test), allow(dead_code))]
fn key_unavailable_error(error: KeyError) -> NativeError {
    NativeError::new(codes::OC_BINDING_KEY_UNAVAILABLE, key_error_reason(error))
}

/// 安装作用域：按用户主目录派生的非秘密稳定标识（只存哈希，不落路径）。
#[cfg_attr(not(test), allow(dead_code))]
fn install_scope() -> Result<String, KeyError> {
    use sha2::{Digest, Sha256};
    let home = dirs::home_dir().ok_or(KeyError::Unavailable)?;
    let mut hash = Sha256::new();
    hash.update(b"tuvis-opencode-install-scope-v1 ");
    hash.update(home.to_string_lossy().as_bytes());
    let mut scope = String::with_capacity(64);
    use std::fmt::Write;
    for byte in hash.finalize() {
        let _ = write!(scope, "{byte:02x}");
    }
    Ok(scope)
}

/// 供桌面/远控薄命令调用的只读钥匙串重试入口（debug/test 默认走进程内共享隔离存储，绝不触碰真实登录钥匙串）。
///
/// 返回 `Ok("ready")` / `Err("missing" | "unavailable" | "corrupt" | "mismatch" | "not_pristine" | ...)`；
/// 任何错误下均严禁静默生成替代密钥。
pub(crate) fn retry_read_macos_binding_key(
    store: &crate::remote::pairing::DeviceStore,
) -> Result<&'static str, &'static str> {
    let registry = super::install_key_registry::SqliteBindingKeyRegistry::new(store.clone());
    #[cfg(all(not(test), not(debug_assertions)))]
    let vault = MacosKeychainStore::new();
    #[cfg(all(not(test), not(debug_assertions)))]
    let result = retry_read_binding_key(&vault, &registry);
    #[cfg(any(test, debug_assertions))]
    let result = retry_read_binding_key(shared_isolated_key_store(), &registry);
    result.map(|_| "ready").map_err(key_error_reason)
}

/// 基于指定密钥存储加载或首次初始化安装级绑定密钥（fail-closed：已发布密钥读取失败绝不重建）。
#[cfg_attr(not(test), allow(dead_code))]
fn load_or_create_with<V: BindingKeyStore>(
    vault: &V,
    store: &crate::remote::pairing::DeviceStore,
) -> Result<std::sync::Arc<Zeroizing<[u8; KEY_LEN]>>, NativeError> {
    let scope = install_scope().map_err(key_unavailable_error)?;
    store
        .with(|conn| super::install_key_registry::ensure_registry(conn, &scope))
        .map_err(key_unavailable_error)?;
    let registry = super::install_key_registry::SqliteBindingKeyRegistry::new(store.clone());
    let state = registry.inspect().map_err(key_unavailable_error)?;
    if state.published.is_some() {
        // 已发布密钥仅允许只读打开；缺失/锁定/损坏/失配一律 fail-closed，绝不生成替代密钥。
        return super::binding_key_init::open_existing(vault, &registry)
            .map(|material| std::sync::Arc::new(material.into_key()))
            .map_err(key_unavailable_error);
    }
    if state.has_bound_rows {
        return Err(key_unavailable_error(KeyError::NotPristine));
    }
    let mut raw = Zeroizing::new([0u8; KEY_LEN]);
    rand::fill(&mut *raw);
    let prepared = super::binding_key_init::prepare_candidate(vault, &registry, *raw)
        .map_err(key_unavailable_error)?;
    match super::binding_key_init::publish_candidate(prepared) {
        Ok(material) => Ok(std::sync::Arc::new(material.into_key())),
        Err(KeyError::NotPristine) | Err(KeyError::AlreadyExists) => {
            // 并发初始化竞争失败后仅允许只读打开胜出项；仍失败则 fail-closed。
            super::binding_key_init::open_existing(vault, &registry)
                .map(|material| std::sync::Arc::new(material.into_key()))
                .map_err(key_unavailable_error)
        }
        Err(error) => Err(key_unavailable_error(error)),
    }
}

/// 打开已有安装级密钥；仅在注册表未发布且无历史绑定行时原子创建并发布一次。
///
/// 正式构建走原生 `MacosKeychainStore`（`SecItemAdd`，不可覆盖）；
/// debug/test 构建走进程内单例 `shared_isolated_key_store()`（不访问真实登录钥匙串）。
pub(crate) fn load_or_create(
    store: &crate::remote::pairing::DeviceStore,
) -> Result<std::sync::Arc<Zeroizing<[u8; KEY_LEN]>>, NativeError> {
    #[cfg(all(not(test), not(debug_assertions)))]
    {
        let vault = MacosKeychainStore::new();
        load_or_create_with(&vault, store)
    }
    #[cfg(any(test, debug_assertions))]
    {
        load_or_create_with(shared_isolated_key_store(), store)
    }
}

/// 检查 `opencode_install_key_registry` 是否已存在已发布的 `key_id` 记录。
///
/// C7 裁决：debug/test 构建据此区分「全新开发库（不写入临时 `macos-debug-isolated` 行）」
/// 与「已发布密钥库（走真实 `load_or_create` fail-closed 读取路径）」。
pub(crate) fn has_published_macos_binding_key(
    store: &crate::remote::pairing::DeviceStore,
) -> Result<bool, &'static str> {
    use rusqlite::OptionalExtension as _;
    store
        .with(|conn| -> rusqlite::Result<bool> {
            let exists: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='opencode_install_key_registry')",
                [],
                |row| row.get(0),
            )?;
            if !exists {
                return Ok(false);
            }
            let key_id: Option<Option<String>> = conn
                .query_row(
                    "SELECT key_id FROM opencode_install_key_registry WHERE singleton = 1",
                    [],
                    |row| row.get(0),
                )
                .optional()?;
            Ok(key_id.flatten().is_some())
        })
        .map_err(|_| "unavailable")
}

/// 检查「已发布」绑定密钥是否可读（未初始化或尚未发布密钥时返回 `Ok(())`，
/// 不影响全新安装与无密钥夹具测试；一旦注册表存在已发布 `key_id` 而钥匙串读取失败，
/// 则 fail-closed 返回具体错误词供上层发射 `OC_BINDING_KEY_UNAVAILABLE`）。
pub(crate) fn check_published_macos_binding_key_state(
    store: &crate::remote::pairing::DeviceStore,
) -> Result<(), &'static str> {
    if !has_published_macos_binding_key(store)? {
        return Ok(());
    }
    retry_read_macos_binding_key(store).map(|_| ())
}

/// 正式构建：直调 macOS 原生 `SecItemAdd` / `SecItemCopyMatching` 的不可覆盖密钥存储。
///
/// 采用传统文件型登录钥匙串（不启用需要额外 entitlement 的 Data Protection 钥匙串，
/// 因此不传在文件型钥匙串下会被忽略的 `kSecAttrAccessible`）。
#[cfg(all(target_os = "macos", not(debug_assertions)))]
#[allow(dead_code)] // WP-6 正式接线 macOS 密钥初始化与凭据指纹时消费
pub(super) struct MacosKeychainStore {
    namespace: &'static str,
    service: &'static str,
}

#[cfg(all(target_os = "macos", not(debug_assertions)))]
#[allow(dead_code)] // WP-6 正式接线 macOS 密钥初始化与凭据指纹时消费
impl MacosKeychainStore {
    pub(super) fn new() -> Self {
        Self {
            namespace: KEYCHAIN_NAMESPACE,
            service: KEYCHAIN_SERVICE,
        }
    }
}

#[cfg(all(target_os = "macos", not(debug_assertions)))]
mod native_sec {
    use std::ffi::c_void;
    use std::ptr;

    use core_foundation_sys::base::{CFGetTypeID, CFIndex, CFRelease, CFTypeRef};
    use core_foundation_sys::data::{
        CFDataCreate, CFDataGetBytePtr, CFDataGetLength, CFDataGetTypeID, CFDataRef,
    };
    use core_foundation_sys::dictionary::{
        kCFTypeDictionaryKeyCallBacks, kCFTypeDictionaryValueCallBacks, CFDictionaryCreate,
        CFDictionaryRef,
    };
    use core_foundation_sys::number::kCFBooleanTrue;
    use core_foundation_sys::string::{
        kCFStringEncodingUTF8, CFStringCreateWithBytes, CFStringRef,
    };
    use security_framework_sys::item::{
        kSecAttrAccount, kSecAttrService, kSecClass, kSecClassGenericPassword, kSecMatchLimit,
        kSecReturnData, kSecValueData,
    };
    use security_framework_sys::keychain_item::{SecItemAdd, SecItemCopyMatching};
    use zeroize::Zeroizing;

    use super::{decode_key_bytes, map_sec_add_status, map_sec_read_status, ReadStatus, KEY_LEN};
    use crate::services::opencode_native::binding_key_init::KeyError;

    // `security-framework-sys 2.17.0` 未导出 `kSecMatchLimitOne`，直接从 Security.framework 链接引入。
    #[link(name = "Security", kind = "framework")]
    extern "C" {
        static kSecMatchLimitOne: CFStringRef;
    }

    /// CoreFoundation 对象 RAII 守卫，保证任意提前返回路径都释放一次引用。
    struct CfGuard(CFTypeRef);

    impl CfGuard {
        unsafe fn from_raw(ptr: CFTypeRef) -> Option<Self> {
            (!ptr.is_null()).then_some(Self(ptr))
        }

        fn as_ptr(&self) -> CFTypeRef {
            self.0
        }
    }

    impl Drop for CfGuard {
        fn drop(&mut self) {
            // SAFETY: `self.0` 非空且由本守卫独占一次 Create/Copy 所有权。
            unsafe {
                CFRelease(self.0);
            }
        }
    }

    fn cf_string(text: &str) -> Result<CfGuard, KeyError> {
        let len = CFIndex::try_from(text.len()).map_err(|_| KeyError::Corrupt)?;
        // SAFETY: `text` 指向有效 UTF-8 字节且长度在 `CFIndex` 范围内；不传递外部所有权。
        let raw = unsafe {
            CFStringCreateWithBytes(ptr::null(), text.as_ptr(), len, kCFStringEncodingUTF8, 0)
        };
        unsafe { CfGuard::from_raw(raw.cast::<c_void>()) }.ok_or(KeyError::Unavailable)
    }

    fn cf_data(bytes: &[u8]) -> Result<CfGuard, KeyError> {
        let len = CFIndex::try_from(bytes.len()).map_err(|_| KeyError::Corrupt)?;
        // SAFETY: `CFDataCreate` 立即复制 `bytes` 内容，不保留调用方指针。
        let raw = unsafe { CFDataCreate(ptr::null(), bytes.as_ptr(), len) };
        unsafe { CfGuard::from_raw(raw.cast::<c_void>()) }.ok_or(KeyError::Unavailable)
    }

    fn cf_dict(keys: &[*const c_void], values: &[*const c_void]) -> Result<CfGuard, KeyError> {
        debug_assert_eq!(keys.len(), values.len());
        let len = CFIndex::try_from(keys.len()).map_err(|_| KeyError::Corrupt)?;
        // SAFETY: 键和值在本次调用期间均有效且符合 CFType 引用计数回调约定。
        let raw = unsafe {
            CFDictionaryCreate(
                ptr::null(),
                keys.as_ptr(),
                values.as_ptr(),
                len,
                &kCFTypeDictionaryKeyCallBacks,
                &kCFTypeDictionaryValueCallBacks,
            )
        };
        unsafe { CfGuard::from_raw(raw.cast::<c_void>()) }.ok_or(KeyError::Unavailable)
    }

    /// 原子新增通用密码项；若已存在则返回 `KeyError::AlreadyExists`，绝不覆盖。
    pub(super) fn sec_item_add_atomic(
        service: &str,
        account: &str,
        key: &[u8; KEY_LEN],
    ) -> Result<(), KeyError> {
        let cf_service = cf_string(service)?;
        let cf_account = cf_string(account)?;
        let cf_key = cf_data(key)?;

        // SAFETY: 以下均为 Security.framework 静态只读 CFStringRef 常量。
        // 文件型登录钥匙串不消费 `kSecAttrAccessible`，仅设通用密码必需属性。
        let keys = unsafe {
            [
                kSecClass.cast::<c_void>(),
                kSecAttrService.cast::<c_void>(),
                kSecAttrAccount.cast::<c_void>(),
                kSecValueData.cast::<c_void>(),
            ]
        };
        let values = unsafe {
            [
                kSecClassGenericPassword.cast::<c_void>(),
                cf_service.as_ptr(),
                cf_account.as_ptr(),
                cf_key.as_ptr(),
            ]
        };
        let attrs = cf_dict(&keys, &values)?;

        // SAFETY: `attrs` 为有效 CFDictionaryRef；不请求返回结果句柄。
        let status = unsafe { SecItemAdd(attrs.as_ptr() as CFDictionaryRef, ptr::null_mut()) };
        map_sec_add_status(status)
    }

    /// 只读查询通用密码项并校验为 32 字节非全零密钥。
    pub(super) fn sec_item_read_key(
        service: &str,
        account: &str,
    ) -> Result<Option<Zeroizing<[u8; KEY_LEN]>>, KeyError> {
        let cf_service = cf_string(service)?;
        let cf_account = cf_string(account)?;

        // SAFETY: 以下均为 Security.framework / CoreFoundation 静态只读常量。
        let keys = unsafe {
            [
                kSecClass.cast::<c_void>(),
                kSecAttrService.cast::<c_void>(),
                kSecAttrAccount.cast::<c_void>(),
                kSecReturnData.cast::<c_void>(),
                kSecMatchLimit.cast::<c_void>(),
            ]
        };
        let values = unsafe {
            [
                kSecClassGenericPassword.cast::<c_void>(),
                cf_service.as_ptr(),
                cf_account.as_ptr(),
                kCFBooleanTrue.cast::<c_void>(),
                kSecMatchLimitOne.cast::<c_void>(),
            ]
        };
        let query = cf_dict(&keys, &values)?;

        let mut raw_result: CFTypeRef = ptr::null();
        // SAFETY: `query` 为有效 CFDictionaryRef；若成功，调用方拥有 `raw_result` 的引用计数。
        let status =
            unsafe { SecItemCopyMatching(query.as_ptr() as CFDictionaryRef, &mut raw_result) };
        let result_guard = unsafe { CfGuard::from_raw(raw_result) };

        match map_sec_read_status(status) {
            ReadStatus::NotFound => Ok(None),
            ReadStatus::Err(error) => Err(error),
            ReadStatus::Found => {
                let result = result_guard.ok_or(KeyError::Corrupt)?;
                // SAFETY: `result` 非空且由 `result_guard` 持有，先核对 CFTypeID 再转为 CFDataRef。
                let is_data = unsafe { CFGetTypeID(result.as_ptr()) == CFDataGetTypeID() };
                if !is_data {
                    return Err(KeyError::Corrupt);
                }
                let data_ref = result.as_ptr() as CFDataRef;
                let len = unsafe { CFDataGetLength(data_ref) };
                let len = usize::try_from(len).map_err(|_| KeyError::Corrupt)?;
                let ptr = unsafe { CFDataGetBytePtr(data_ref) };
                if ptr.is_null() {
                    return Err(KeyError::Corrupt);
                }
                // SAFETY: `len` 与 `ptr` 来自经类型验证的 CFDataRef，切片仅在守卫存活期间借用。
                let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
                decode_key_bytes(bytes).map(Some)
            }
        }
    }
}

#[cfg(all(target_os = "macos", not(debug_assertions)))]
impl BindingKeyStore for MacosKeychainStore {
    fn namespace(&self) -> &str {
        self.namespace
    }

    fn read(&self, key_id: &str) -> Result<Option<Zeroizing<[u8; KEY_LEN]>>, KeyError> {
        native_sec::sec_item_read_key(self.service, key_id)
    }

    fn create(&self, key_id: &str, key: &[u8; KEY_LEN]) -> Result<(), KeyError> {
        native_sec::sec_item_add_atomic(self.service, key_id, key)
    }
}

/// 调试/测试构建默认隔离后端：纯进程内原子存储，绝不访问或弹窗真实登录钥匙串。
#[cfg(any(test, debug_assertions))]
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Default)]
struct IsolatedState {
    /// 已存入的原始字节（故意保留 `Vec<u8>` 以支持模拟损坏/非 32 字节/全零条目）。
    items: std::collections::BTreeMap<String, Vec<u8>>,
    /// 模拟 `OSStatus` 返回码（若设为非 `Some(0)` 则按原生映射函数返回错误）。
    forced_add_status: Option<i32>,
    forced_read_status: Option<i32>,
    create_calls: usize,
}

#[cfg(any(test, debug_assertions))]
#[cfg_attr(not(test), allow(dead_code))]
pub(super) struct IsolatedMacosKeyStore {
    namespace: &'static str,
    state: std::sync::Mutex<IsolatedState>,
}

#[cfg(any(test, debug_assertions))]
#[cfg_attr(not(test), allow(dead_code))]
impl Default for IsolatedMacosKeyStore {
    fn default() -> Self {
        Self::new()
    }
}

/// 进程级共享隔离密钥存储单例（仅 debug/test），保证初始化、读取校验与显式重试命中同一状态。
#[cfg(any(test, debug_assertions))]
pub(super) fn shared_isolated_key_store() -> &'static IsolatedMacosKeyStore {
    static STORE: std::sync::OnceLock<IsolatedMacosKeyStore> = std::sync::OnceLock::new();
    STORE.get_or_init(IsolatedMacosKeyStore::new)
}

#[cfg(any(test, debug_assertions))]
#[cfg_attr(not(test), allow(dead_code))]
impl IsolatedMacosKeyStore {
    pub(super) fn new() -> Self {
        Self {
            namespace: ISOLATED_NAMESPACE,
            state: std::sync::Mutex::new(IsolatedState::default()),
        }
    }

    #[cfg(test)]
    fn reset_for_test(&self) {
        *self.state.lock().unwrap_or_else(|p| p.into_inner()) = IsolatedState::default();
    }

    #[cfg(test)]
    fn set_forced_add_status(&self, status: Option<i32>) {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .forced_add_status = status;
    }

    #[cfg(test)]
    fn set_forced_read_status(&self, status: Option<i32>) {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .forced_read_status = status;
    }

    #[cfg(test)]
    fn inject_raw_item(&self, key_id: &str, raw: Vec<u8>) {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .items
            .insert(key_id.to_owned(), raw);
    }

    #[cfg(test)]
    fn remove_item(&self, key_id: &str) {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .items
            .remove(key_id);
    }

    #[cfg(test)]
    fn create_calls(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .create_calls
    }
}

#[cfg(any(test, debug_assertions))]
impl BindingKeyStore for IsolatedMacosKeyStore {
    fn namespace(&self) -> &str {
        self.namespace
    }

    fn read(&self, key_id: &str) -> Result<Option<Zeroizing<[u8; KEY_LEN]>>, KeyError> {
        let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(status) = state.forced_read_status {
            match map_sec_read_status(status) {
                ReadStatus::NotFound => return Ok(None),
                ReadStatus::Err(err) => return Err(err),
                ReadStatus::Found => {}
            }
        }
        match state.items.get(key_id) {
            None => Ok(None),
            Some(raw) => decode_key_bytes(raw).map(Some),
        }
    }

    fn create(&self, key_id: &str, key: &[u8; KEY_LEN]) -> Result<(), KeyError> {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        state.create_calls += 1;
        if let Some(status) = state.forced_add_status {
            map_sec_add_status(status)?;
        }
        // 严格模拟 `SecItemAdd` 原子不可覆盖语义：已存在（含损坏项）一律报 AlreadyExists。
        if state.items.contains_key(key_id) {
            return map_sec_add_status(ERR_SEC_DUPLICATE_ITEM);
        }
        state.items.insert(key_id.to_owned(), key.to_vec());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::opencode_native::binding_key_init::{
        prepare_candidate, publish_candidate, BindingKeyRegistry, PublishOutcome, PublishProof,
        PublishedRecord, RegistryState,
    };
    use std::sync::Mutex;

    struct MemoryRegistry {
        scope: String,
        published: Mutex<Option<PublishedRecord>>,
        has_bound_rows: Mutex<bool>,
    }

    impl MemoryRegistry {
        fn pristine() -> Self {
            Self {
                scope: "c".repeat(64),
                published: Mutex::new(None),
                has_bound_rows: Mutex::new(false),
            }
        }

        fn published_record(&self) -> Option<PublishedRecord> {
            self.published.lock().unwrap().clone()
        }
    }

    impl BindingKeyRegistry for MemoryRegistry {
        fn inspect(&self) -> Result<RegistryState, KeyError> {
            Ok(RegistryState {
                install_scope: self.scope.clone(),
                published: self.published.lock().unwrap().clone(),
                has_bound_rows: *self.has_bound_rows.lock().unwrap(),
            })
        }

        fn publish_if_pristine(&self, proof: PublishProof) -> Result<PublishOutcome, KeyError> {
            if proof.install_scope() != self.scope {
                return Err(KeyError::Mismatch);
            }
            let mut published = self.published.lock().unwrap();
            if let Some(existing) = published.as_ref() {
                return Ok(PublishOutcome::Lost(existing.clone()));
            }
            if *self.has_bound_rows.lock().unwrap() {
                return Ok(PublishOutcome::NotPristine);
            }
            *published = Some(PublishedRecord {
                key_id: proof.key_id().to_owned(),
                vault_namespace: proof.vault_namespace().to_owned(),
            });
            Ok(PublishOutcome::Won)
        }
    }

    #[test]
    fn macos_binding_key_os_status_mapping_covers_all_branches() {
        assert_eq!(map_sec_add_status(ERR_SEC_SUCCESS), Ok(()));
        assert_eq!(
            map_sec_add_status(ERR_SEC_DUPLICATE_ITEM),
            Err(KeyError::AlreadyExists)
        );
        for unavailable in [
            ERR_SEC_USER_CANCELED,
            ERR_SEC_AUTH_FAILED,
            ERR_SEC_INTERACTION_NOT_ALLOWED,
            ERR_SEC_NOT_AVAILABLE,
            -50,
            -99999,
        ] {
            assert_eq!(
                map_sec_add_status(unavailable),
                Err(KeyError::Unavailable),
                "add status {unavailable}"
            );
        }

        assert_eq!(map_sec_read_status(ERR_SEC_SUCCESS), ReadStatus::Found);
        assert_eq!(
            map_sec_read_status(ERR_SEC_ITEM_NOT_FOUND),
            ReadStatus::NotFound
        );
        for unavailable in [
            ERR_SEC_USER_CANCELED,
            ERR_SEC_AUTH_FAILED,
            ERR_SEC_INTERACTION_NOT_ALLOWED,
            ERR_SEC_NOT_AVAILABLE,
            -50,
            -99999,
        ] {
            assert_eq!(
                map_sec_read_status(unavailable),
                ReadStatus::Err(KeyError::Unavailable),
                "read status {unavailable}"
            );
        }
    }

    #[test]
    fn macos_binding_key_decode_rejects_wrong_length_and_all_zero() {
        assert_eq!(decode_key_bytes(&[]).err(), Some(KeyError::Corrupt));
        assert_eq!(decode_key_bytes(&[7u8; 31]).err(), Some(KeyError::Corrupt));
        assert_eq!(decode_key_bytes(&[7u8; 33]).err(), Some(KeyError::Corrupt));
        assert_eq!(decode_key_bytes(&[0u8; 32]).err(), Some(KeyError::Corrupt));
        let ok = decode_key_bytes(&[42u8; 32]).expect("32 字节非零必须解码成功");
        assert_eq!(*ok, [42u8; 32]);
    }

    #[test]
    fn macos_binding_key_atomic_create_never_overwrites_existing_entry() {
        let store = IsolatedMacosKeyStore::new();
        let first = [0x11u8; KEY_LEN];
        let second = [0x22u8; KEY_LEN];
        store.create("key_a", &first).expect("首次原子创建成功");
        assert_eq!(store.create("key_a", &second), Err(KeyError::AlreadyExists));
        let read_back = store
            .read("key_a")
            .expect("读取成功")
            .expect("原密钥必须在场");
        assert_eq!(*read_back, first, "重复创建绝不得覆盖原密钥");
    }

    #[test]
    fn macos_binding_key_locked_and_corrupt_states_fail_closed() {
        let store = IsolatedMacosKeyStore::new();
        store.set_forced_add_status(Some(ERR_SEC_INTERACTION_NOT_ALLOWED));
        assert_eq!(
            store.create("key_lock", &[0x33u8; KEY_LEN]),
            Err(KeyError::Unavailable)
        );
        store.set_forced_add_status(Some(ERR_SEC_USER_CANCELED));
        assert_eq!(
            store.create("key_cancel", &[0x33u8; KEY_LEN]),
            Err(KeyError::Unavailable)
        );
        store.set_forced_add_status(None);

        store.inject_raw_item("key_short", vec![1u8; 16]);
        assert_eq!(store.read("key_short").err(), Some(KeyError::Corrupt));
        store.inject_raw_item("key_zero", vec![0u8; KEY_LEN]);
        assert_eq!(store.read("key_zero").err(), Some(KeyError::Corrupt));
        // 损坏项也不得被覆盖。
        assert_eq!(
            store.create("key_short", &[0x44u8; KEY_LEN]),
            Err(KeyError::AlreadyExists)
        );

        store.set_forced_read_status(Some(ERR_SEC_AUTH_FAILED));
        assert_eq!(store.read("key_short").err(), Some(KeyError::Unavailable));
    }

    #[test]
    fn macos_binding_key_missing_published_key_forbids_rebuild_and_supports_retry() {
        let store = IsolatedMacosKeyStore::new();
        let registry = MemoryRegistry::pristine();
        let original = [0x55u8; KEY_LEN];

        let prepared = prepare_candidate(&store, &registry, original).expect("首次准备候选");
        let published = publish_candidate(prepared).expect("首次发布成功");
        assert!(published.key_matches_for_test(&original));
        let key_id = registry.published_record().expect("注册表已发布").key_id;
        assert_eq!(store.create_calls(), 1);

        // 模拟钥匙串锁定（暂不可用）：只读失败、禁止重建，随后解锁后显式重试恢复成功。
        store.set_forced_read_status(Some(ERR_SEC_INTERACTION_NOT_ALLOWED));
        assert_eq!(
            retry_read_binding_key(&store, &registry).err(),
            Some(KeyError::Unavailable)
        );
        assert_eq!(
            prepare_candidate(&store, &registry, [0x66u8; KEY_LEN]).err(),
            Some(KeyError::NotPristine)
        );
        assert_eq!(store.create_calls(), 1, "已发布密钥暂不可用时严禁静默重建");

        store.set_forced_read_status(None);
        let recovered = retry_read_binding_key(&store, &registry).expect("解锁后重试读取成功");
        assert!(recovered.key_matches_for_test(&original));

        // 模拟已发布密钥在钥匙串丢失：禁止静默重建，必须返回 Missing 且 create 零新增调用。
        store.remove_item(&key_id);
        assert_eq!(
            retry_read_binding_key(&store, &registry).err(),
            Some(KeyError::Missing)
        );
        assert_eq!(
            prepare_candidate(&store, &registry, [0x77u8; KEY_LEN]).err(),
            Some(KeyError::NotPristine)
        );
        assert_eq!(
            store.create_calls(),
            1,
            "已发布密钥丢失时严禁静默生成替代密钥"
        );
    }

    #[test]
    fn macos_load_or_create_persists_singleton_key_and_fails_closed_on_read_loss() {
        static SHARED_STORE_GUARD: Mutex<()> = Mutex::new(());
        let _guard = SHARED_STORE_GUARD.lock().unwrap_or_else(|p| p.into_inner());
        let shared = shared_isolated_key_store();
        shared.reset_for_test();
        struct ResetOnDrop(&'static IsolatedMacosKeyStore);
        impl Drop for ResetOnDrop {
            fn drop(&mut self) {
                self.0.reset_for_test();
            }
        }
        let _reset = ResetOnDrop(shared);

        let device_store = crate::remote::pairing::DeviceStore::memory();

        let changes = || device_store.with(|conn| conn.total_changes());
        let pristine = changes();
        assert_eq!(
            retry_read_macos_binding_key(&device_store),
            Err("unavailable")
        );
        assert_eq!(changes(), pristine);
        assert_eq!(shared.create_calls(), 0);
        assert_eq!(has_published_macos_binding_key(&device_store), Ok(false));

        // 1. 首次调用：创建 32 字节非零密钥，写入共享隔离存储并落库注册表。
        let first_key = load_or_create(&device_store).expect("首次 load_or_create 应成功");
        assert!(first_key.iter().any(|b| *b != 0), "生成的密钥不得为全零");
        assert_eq!(shared.create_calls(), 1);
        let (persisted_ns, persisted_key_id): (Option<String>, Option<String>) = device_store
            .with(|conn| {
                conn.query_row(
                    "SELECT vault_namespace, key_id FROM opencode_install_key_registry WHERE singleton = 1",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
            })
            .expect("注册表应存在已发布行");
        assert_eq!(persisted_ns.as_deref(), Some(ISOLATED_NAMESPACE));
        let key_id = persisted_key_id.expect("key_id 必须已持久化");
        assert_eq!(key_id.len(), 64);

        // 2. 第二次调用：返回完全相同的 32 字节密钥，不覆盖且不重复创建。
        let second_key = load_or_create(&device_store).expect("重复 load_or_create 应复用原密钥");
        assert_eq!(*second_key, *first_key);
        assert_eq!(shared.create_calls(), 1);

        let published = changes();
        // 3. 模拟钥匙串锁定（ERR_SEC_INTERACTION_NOT_ALLOWED）：fail-closed 且严禁新建替代密钥。
        shared.set_forced_read_status(Some(ERR_SEC_INTERACTION_NOT_ALLOWED));
        let err = load_or_create(&device_store).unwrap_err();
        assert_eq!(err.code, codes::OC_BINDING_KEY_UNAVAILABLE);
        assert_eq!(err.message, "unavailable");
        assert_eq!(
            retry_read_macos_binding_key(&device_store),
            Err("unavailable")
        );
        assert_eq!(shared.create_calls(), 1);

        // 4. 恢复可读性后：显式重试返回 Ok("ready")，再次 load_or_create 返回原 32 字节。
        shared.set_forced_read_status(None);
        assert_eq!(retry_read_macos_binding_key(&device_store), Ok("ready"));
        let recovered = load_or_create(&device_store).expect("恢复后应读回原密钥");
        assert_eq!(*recovered, *first_key);
        assert_eq!(shared.create_calls(), 1);

        // 5. 模拟已发布条目被删除：仍 fail-closed 返回 OC_BINDING_KEY_UNAVAILABLE，绝不重建。
        shared.remove_item(&key_id);
        let missing_err = load_or_create(&device_store).unwrap_err();
        assert_eq!(missing_err.code, codes::OC_BINDING_KEY_UNAVAILABLE);
        assert_eq!(missing_err.message, "missing");
        assert_eq!(retry_read_macos_binding_key(&device_store), Err("missing"));
        assert_eq!(changes(), published);
        assert_eq!(shared.create_calls(), 1);
    }
}
