//! 仅桌面手动查询 CLI 订阅额度。原始响应不出此模块，不接入账本。
use serde::Serialize;
use serde_json::Value;
use std::{
    io::Read,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Mutex,
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::Command,
    sync::watch,
};

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Quota {
    updated_at: i64,
    groups: Vec<Group>,
}

#[derive(Clone, Serialize)]
struct Group {
    name: String,
    models: Vec<String>,
    buckets: Vec<Bucket>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Bucket {
    window: String,
    remaining_fraction: f64,
    reset_time: Option<i64>,
}

type Reply = Result<Quota, &'static str>;
const INVALID: &str = "invalid";
const MISSING: &str = "missing";
const FAILED: &str = "failed";

fn label(v: &Value) -> Result<String, &'static str> {
    let s = v.as_str().ok_or(INVALID)?.trim();
    if s.is_empty() || s.len() > 256 || s.contains(['@', '\n', '\r']) {
        return Err(INVALID);
    }
    Ok(s.to_owned())
}

fn parse(raw: &[u8]) -> Reply {
    let v: Value = serde_json::from_slice(raw).map_err(|_| INVALID)?;
    if v["status"] != "SUCCESS" || v["command"]["name"] != "usage" {
        return Err(INVALID);
    }
    let mut groups: Vec<Group> = Vec::new();
    for g in v["command"]["data"]["groups"].as_array().ok_or(INVALID)? {
        let name = label(&g["name"])?;
        if groups.iter().any(|old| old.name == name) {
            return Err(INVALID);
        }
        // 官方各版本可能给出结构化模型列表，或仅在组说明中列出模型。
        let mut models: Vec<String> = g["models"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|m| label(m.get("name").unwrap_or(m)).ok())
            .collect();
        if models.is_empty() {
            if let Ok(description) = label(&g["description"]) {
                if description != name
                    && ["Gemini", "Claude", "GPT"]
                        .iter()
                        .any(|m| description.contains(m))
                {
                    models.push(description);
                }
            }
        }
        let mut buckets: Vec<Bucket> = Vec::new();
        for b in g["buckets"].as_array().ok_or(INVALID)? {
            let window = label(&b["window"])?;
            if buckets.iter().any(|old| old.window == window) {
                return Err(INVALID);
            }
            let remaining_fraction = b["remaining_fraction"]
                .as_f64()
                .filter(|v| (0.0..=1.0).contains(v))
                .ok_or(INVALID)?;
            let reset_time = b["reset_time"]
                .as_str()
                .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                .map(|t| t.timestamp_millis());
            buckets.push(Bucket {
                window,
                remaining_fraction,
                reset_time,
            });
        }
        if buckets.is_empty() {
            return Err(INVALID);
        }
        groups.push(Group {
            name,
            models,
            buckets,
        });
    }
    if groups.is_empty() {
        return Err(INVALID);
    }
    Ok(Quota {
        groups,
        updated_at: chrono::Utc::now().timestamp_millis(),
    })
}

// 仅接受固定安装目录内的原生文件。禁止 PATH 搜索、链接、脚本和命令包装器。
fn executable(home: &Path) -> Result<PathBuf, &'static str> {
    if !home.is_absolute() {
        return Err(MISSING);
    }
    let home = home.canonicalize().map_err(|_| MISSING)?;
    let path = home.join(if cfg!(windows) {
        "agy/bin/agy.exe"
    } else {
        ".local/bin/agy"
    });
    if path.canonicalize().map_err(|_| MISSING)? != path {
        return Err(MISSING);
    }
    let meta = path.symlink_metadata().map_err(|_| MISSING)?;
    if !meta.is_file() {
        return Err(MISSING);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = meta.permissions().mode();
        if mode & 0o111 == 0 || mode & 0o022 != 0 {
            return Err(MISSING);
        }
    }
    let mut header = [0u8; 4];
    std::fs::File::open(&path)
        .and_then(|mut f| f.read_exact(&mut header))
        .map_err(|_| MISSING)?;
    let native = if cfg!(windows) {
        header.starts_with(b"MZ")
    } else if cfg!(target_os = "macos") {
        matches!(
            u32::from_be_bytes(header),
            0xcffaedfe | 0xcafebabe | 0xcafebabf
        )
    } else {
        &header == b"\x7fELF"
    };
    native.then_some(path).ok_or(MISSING)
}

async fn limited(stream: impl AsyncRead + Unpin, limit: u64) -> Result<Vec<u8>, &'static str> {
    let mut bytes = Vec::new();
    stream
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| FAILED)?;
    if bytes.len() as u64 > limit {
        return Err(INVALID);
    }
    Ok(bytes)
}

#[cfg(windows)]
fn google_signed(path: &Path) -> bool {
    use std::{mem::size_of, os::windows::ffi::OsStrExt};
    use windows::{
        core::PCWSTR,
        Win32::{
            Foundation::HWND,
            Security::{
                Cryptography::{szOID_ORGANIZATION_NAME, CertGetNameStringW, CERT_NAME_ATTR_TYPE},
                WinTrust::*,
            },
        },
    };
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut file = WINTRUST_FILE_INFO {
        cbStruct: size_of::<WINTRUST_FILE_INFO>() as u32,
        pcwszFilePath: PCWSTR(wide.as_ptr()),
        ..Default::default()
    };
    let mut data = WINTRUST_DATA {
        cbStruct: size_of::<WINTRUST_DATA>() as u32,
        dwUIChoice: WTD_UI_NONE,
        dwUnionChoice: WTD_CHOICE_FILE,
        Anonymous: WINTRUST_DATA_0 { pFile: &mut file },
        dwStateAction: WTD_STATEACTION_VERIFY,
        dwProvFlags: WTD_CACHE_ONLY_URL_RETRIEVAL,
        ..Default::default()
    };
    let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    // SAFETY: wide、file 和 data 在 VERIFY 到 CLOSE 间均存活。仅借用此次验证的叶证书。
    unsafe {
        let ok = WinVerifyTrustEx(HWND::default(), &mut action, &mut data) == 0;
        let publisher = (|| {
            if !ok || data.hWVTStateData.is_invalid() {
                return None;
            }
            let provider = WTHelperProvDataFromStateData(data.hWVTStateData);
            if provider.is_null() {
                return None;
            }
            let signer = WTHelperGetProvSignerFromChain(provider, 0, false, 0);
            if signer.is_null() {
                return None;
            }
            let cert = WTHelperGetProvCertFromChain(signer, 0).as_ref()?;
            if cert.pCert.is_null() {
                return None;
            }
            let mut name = [0u16; 128];
            let n = CertGetNameStringW(
                cert.pCert,
                CERT_NAME_ATTR_TYPE,
                0,
                Some(szOID_ORGANIZATION_NAME.as_ptr().cast()),
                Some(&mut name),
            ) as usize;
            String::from_utf16(name.get(..n.checked_sub(1)?)?).ok()
        })();
        data.dwStateAction = WTD_STATEACTION_CLOSE;
        WinVerifyTrustEx(HWND::default(), &mut action, &mut data);
        publisher.as_deref() == Some("Google LLC")
    }
}

/// 安装状态只做文件检查，发起受控动作前再做发布者核验。
pub(crate) fn installed_path() -> Result<PathBuf, &'static str> {
    if !cfg!(any(windows, target_os = "macos")) {
        return Err(MISSING);
    }
    #[cfg(windows)]
    let root = dirs::data_local_dir();
    #[cfg(not(windows))]
    let root = dirs::home_dir();
    executable(&root.ok_or(MISSING)?)
}

pub(crate) async fn trusted_path() -> Result<PathBuf, &'static str> {
    let path = installed_path()?;
    #[cfg(target_os = "macos")]
    run(&path, Query::Signature, Duration::from_secs(5))
        .await
        .map_err(|_| MISSING)?;
    #[cfg(windows)]
    if !google_signed(&path) {
        return Err(MISSING);
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = path;
        return Err(MISSING);
    }
    #[cfg(any(windows, target_os = "macos"))]
    Ok(path)
}

enum Query {
    #[cfg(target_os = "macos")]
    Signature,
    Version,
    Help,
    SharedStatus(&'static str),
    Usage,
}

async fn run(path: &Path, query: Query, timeout: Duration) -> Result<Vec<u8>, &'static str> {
    let mut cmd = match query {
        #[cfg(target_os = "macos")]
        Query::Signature => Command::new("/usr/bin/codesign"),
        _ => Command::new(path),
    };
    match query {
        #[cfg(target_os = "macos")]
        Query::Signature => cmd
            .args(["--verify", "--strict", "-R"])
            .arg(r#"=anchor apple generic and identifier "cli" and certificate leaf[subject.OU] = "EQHXZ8M8AV""#)
            .arg(path),
        Query::Version => cmd.arg("--version"),
        Query::Help => cmd.arg("--help"),
        Query::SharedStatus(mode) => cmd
            .arg("--settings")
            .arg(serde_json::json!({"sharedServer": mode}).to_string())
            .args(["server", "status"]),
        Query::Usage => cmd.args(["usage", "--json"]),
    };
    #[cfg(windows)]
    cmd.creation_flags(0x08000000);
    let mut child = cmd
        .current_dir(path.parent().ok_or(MISSING)?)
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| MISSING)?;
    let out = child.stdout.take().ok_or(FAILED)?;
    let err = child.stderr.take().ok_or(FAILED)?;
    let result = tokio::time::timeout(timeout, async {
        tokio::try_join!(limited(out, 256 * 1024), limited(err, 16 * 1024), async {
            child.wait().await.map_err(|_| FAILED)
        })
    })
    .await;
    let (out, err, status) = match result {
        Ok(Ok(values)) => values,
        failure => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err(failure.map_or("timeout", |v| v.err().unwrap_or(FAILED)));
        }
    };
    if !status.success() {
        let msg = String::from_utf8_lossy(&err).to_ascii_lowercase();
        if matches!(query, Query::SharedStatus("invalid_test_mode"))
            && status.code() == Some(1)
            && msg.contains("sharedserver: unrecognized value")
        {
            return Err("invalidSharedMode");
        }
        return Err(if msg.contains("please sign in") {
            "signedOut"
        } else if msg.contains("permission denied") || msg.contains("forbidden") {
            "denied"
        } else {
            FAILED
        });
    }
    // agy 的帮助写到 stderr，内容只用于本地判定工具类型。
    if matches!(query, Query::Help) && out.is_empty() {
        return Ok(err);
    }
    Ok(out)
}

fn parse_cli_version(raw: &[u8]) -> Result<semver::Version, &'static str> {
    let value = std::str::from_utf8(raw).map_err(|_| "unsupported")?.trim();
    let version = value
        .strip_prefix("agy version ")
        .or_else(|| value.strip_prefix("agy "))
        .unwrap_or(value);
    semver::Version::parse(version.trim_start_matches('v')).map_err(|_| "unsupported")
}

pub(crate) async fn cli_version(path: &Path) -> Result<semver::Version, &'static str> {
    parse_cli_version(&run(path, Query::Version, Duration::from_secs(3)).await?)
}

/// 整个 D21 受理和起窗阶段都持有同一可执行文件。Windows 禁止删除/写入共享；
/// macOS 在终端交接的两端再比较设备、inode 和修改时间，防止更新后误用旧结论。
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct ProgramStamp {
    volume: u64,
    file_id: u64,
    len: u64,
    modified: u64,
}
fn program_stamp(file: &std::fs::File) -> Result<ProgramStamp, &'static str> {
    let meta = file.metadata().map_err(|_| MISSING)?;
    if !meta.is_file() {
        return Err(MISSING);
    }
    #[cfg(unix)]
    let (volume, file_id) = {
        use std::os::unix::fs::MetadataExt;
        (meta.dev(), meta.ino())
    };
    #[cfg(windows)]
    let (volume, file_id) = {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::{
            Foundation::HANDLE,
            Storage::FileSystem::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION},
        };
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: file 在调用期间持有有效句柄，info 是已分配的输出结构。
        unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
            .map_err(|_| MISSING)?;
        (
            u64::from(info.dwVolumeSerialNumber),
            (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
        )
    };
    if volume == 0 || file_id == 0 {
        return Err(MISSING);
    }
    let modified = meta
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .and_then(|duration| u64::try_from(duration.as_nanos()).ok())
        .ok_or(MISSING)?;
    Ok(ProgramStamp {
        volume,
        file_id,
        len: meta.len(),
        modified,
    })
}

pub(crate) struct VerifiedCli {
    pub(crate) path: PathBuf,
    pub(crate) stamp: ProgramStamp,
    file: std::fs::File,
}
impl VerifiedCli {
    pub(crate) fn pin(path: PathBuf) -> Result<Self, &'static str> {
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.share_mode(1);
        }
        let file = options.open(&path).map_err(|_| MISSING)?;
        Ok(Self {
            path,
            stamp: program_stamp(&file)?,
            file,
        })
    }
    pub(crate) fn still_current(&self) -> bool {
        program_stamp(&self.file) == Ok(self.stamp)
            && Self::pin(self.path.clone()).is_ok_and(|other| other.stamp == self.stamp)
    }
}

fn is_agy_help(raw: &[u8]) -> bool {
    let help = String::from_utf8_lossy(raw);
    (help.contains("Usage of agy:")
        || help.contains("Usage of agy.exe:")
        || help.contains("Antigravity CLI"))
        && ["--prompt-interactive", "--conversation", "--model"]
            .iter()
            .all(|s| help.contains(s))
}

pub(crate) async fn signed_program() -> Result<VerifiedCli, &'static str> {
    let cli = VerifiedCli::pin(installed_path()?)?;
    if trusted_path().await? != cli.path || !cli.still_current() {
        return Err(MISSING);
    }
    Ok(cli)
}

// 1.5.32 修复了交互首句在信任和登录确认之前即运行的问题。额度查询仍按原版本约束。
pub(crate) async fn trusted_create_program() -> Result<VerifiedCli, &'static str> {
    let cli = signed_program().await?;
    if cli_version(&cli.path).await? < semver::Version::new(1, 5, 32) {
        return Err("unsupported");
    }
    if !cli.still_current()
        || !is_agy_help(&run(&cli.path, Query::Help, Duration::from_secs(3)).await?)
        || !cli.still_current()
    {
        return Err(MISSING);
    }
    Ok(cli)
}

async fn query(path: &Path) -> Reply {
    if cli_version(path).await? < semver::Version::new(1, 5, 22) {
        return Err("unsupported");
    }
    parse(&run(path, Query::Usage, Duration::from_secs(12)).await?)
}

// 单次广播，不缓存身份不明的历史结果。发起窗口关闭时也由独立任务回收子进程。
static FLIGHT: Mutex<Option<watch::Receiver<Option<Reply>>>> = Mutex::new(None);
pub async fn refresh() -> Reply {
    shared(async {
        let path = trusted_path().await?;
        query(&path).await
    })
    .await
}

async fn shared(work: impl std::future::Future<Output = Reply> + Send + 'static) -> Reply {
    let mut receiver = {
        let mut flight = FLIGHT.lock().map_err(|_| FAILED)?;
        if let Some(rx) = flight.as_ref() {
            rx.clone()
        } else {
            let (tx, rx) = watch::channel(None);
            *flight = Some(rx.clone());
            tokio::spawn(async move {
                let result = work.await;
                if let Ok(mut lock) = FLIGHT.lock() {
                    *lock = None;
                    let _ = tx.send(Some(result));
                }
            });
            rx
        }
    };
    receiver.changed().await.map_err(|_| FAILED)?;
    let reply = receiver.borrow().clone();
    reply.ok_or(FAILED)?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agy_d21_verifies_cli_contract_and_detects_same_path_replacement() {
        assert_eq!(
            parse_cli_version(b"1.6.1\n").unwrap(),
            semver::Version::new(1, 6, 1)
        );
        assert!(parse_cli_version(b"another product 9.0.0").is_err());
        assert!(parse_cli_version(b"1.5.31").unwrap() < semver::Version::new(1, 5, 32));
        assert!(!is_agy_help(
            b"Usage of other: --prompt-interactive --conversation --model"
        ));
        assert!(is_agy_help(
            b"Usage of agy: --prompt-interactive --conversation --model"
        ));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("binary");
        std::fs::write(&path, b"original").unwrap();
        let checked = VerifiedCli::pin(path.clone()).unwrap();
        assert!(checked.still_current());
        let renamed = std::fs::rename(&path, dir.path().join("old"));
        #[cfg(windows)]
        assert!(renamed.is_err(), "启动完成前锁定可执行文件");
        #[cfg(unix)]
        {
            renamed.unwrap();
            std::fs::write(&path, b"replaced").unwrap();
            assert!(!checked.still_current());
        }
    }

    use serde_json::json;

    fn sample() -> Value {
        json!({"status":"SUCCESS","account":"private@example.com","usage":{"total_tokens":0},
            "command":{"name":"usage","data":{"groups":[{"name":"Shared","description":"Gemini A, Gemini B",
            "buckets":[{"window":"weekly","remaining_fraction":0.9157,"reset_time":"2030-12-21T13:05:05Z"},
            {"window":"5h","remaining_fraction":1.0,"description":"PRIVATE"}]}]}}})
    }

    #[test]
    fn quota_preserves_windows_without_account_or_usage() {
        let q = parse(sample().to_string().as_bytes()).unwrap();
        let group = &q.groups[0];
        assert_eq!(group.models, ["Gemini A, Gemini B"]);
        assert_eq!(group.buckets[0].remaining_fraction, 0.9157);
        assert!(group.buckets[0].reset_time.is_some());
        assert!(group.buckets[1].reset_time.is_none());
        let output = serde_json::to_string(&q).unwrap();
        for forbidden in ["private@example.com", "PRIVATE", "total_tokens"] {
            assert!(!output.contains(forbidden));
        }
        for bad in [Value::Null, json!(-0.1), json!(1.01), json!("0.5")] {
            let mut value = sample();
            value["command"]["data"]["groups"][0]["buckets"][0]["remaining_fraction"] = bad;
            assert_eq!(parse(value.to_string().as_bytes()).err(), Some(INVALID));
        }
        assert_eq!(
            parse(br#"{"usage":{"total_tokens":0}}"#).err(),
            Some(INVALID)
        );
    }

    #[tokio::test]
    async fn quota_coalesces_only_overlapping_calls() {
        let (a, b) = tokio::join!(
            shared(async {
                tokio::task::yield_now().await;
                Err("first")
            }),
            shared(async { Err("second") })
        );
        assert_eq!(a.err(), b.err());
        assert_eq!(shared(async { Err("new") }).await.err(), Some("new"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn quota_fixed_arguments_errors_limits_and_timeout() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join(".local/bin/agy");
        std::fs::create_dir_all(bin.parent().unwrap()).unwrap();
        let fake = |body: &str| {
            std::fs::write(&bin, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
        };
        fake(&format!(
            r#"case "$*" in
            --version) echo 1.5.22 ;;
            "usage --json") echo '{}' ;;
            *) exit 2 ;;
        esac"#,
            sample()
        ));
        assert!(executable(dir.path()).is_err());
        assert!(query(&bin).await.is_ok());
        fake("echo 1.5.21");
        assert_eq!(query(&bin).await.err(), Some("unsupported"));
        fake("echo 'Please sign in to view account usage' >&2; exit 1");
        assert_eq!(
            run(&bin, Query::Usage, Duration::from_secs(2)).await.err(),
            Some("signedOut")
        );
        fake("exec /bin/sleep 5");
        assert_eq!(
            run(&bin, Query::Usage, Duration::from_millis(50))
                .await
                .err(),
            Some("timeout")
        );
        assert_eq!(limited(&b"12345"[..], 4).await.err(), Some(INVALID));
    }
}

// 共享配置需在已核实的平台上逐次验证档位契约。只在用户点击保存后运行。
pub(crate) async fn trusted_shared_program() -> Result<VerifiedCli, &'static str> {
    if !cfg!(target_os = "macos") {
        return Err("unsupported");
    }
    verify_shared_contract(signed_program().await?).await
}

async fn verify_shared_contract(cli: VerifiedCli) -> Result<VerifiedCli, &'static str> {
    if !cli.still_current() {
        return Err("unsupported");
    }
    let raw = run(&cli.path, Query::Help, Duration::from_secs(3)).await?;
    let help = String::from_utf8_lossy(&raw);
    if !cli.still_current()
        || !["--server", "--no-server", "--settings"]
            .iter()
            .all(|flag| {
                help.lines()
                    .any(|line| line.split_whitespace().next() == Some(*flag))
            })
    {
        return Err("unsupported");
    }
    for mode in ["off", "attach", "auto-start", "invalid_test_mode"] {
        if !cli.still_current() {
            return Err("unsupported");
        }
        let result = run(&cli.path, Query::SharedStatus(mode), Duration::from_secs(3)).await;
        if mode == "invalid_test_mode" {
            if result != Err("invalidSharedMode") {
                return Err("unsupported");
            }
        } else {
            result?;
        }
    }
    if !cli.still_current() {
        return Err("unsupported");
    }
    Ok(cli)
}

#[cfg(all(test, unix))]
#[tokio::test]
async fn agy_p4_t03_shared_contract() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("fixture");
    for (reject, supported) in [
        ("echo sharedServer: unrecognized value >&2; exit 1", true),
        ("exit 0", false),
        ("exit 1", false),
    ] {
        let script = r#"#!/bin/sh
if [ "$1" = "--help" ]; then
    printf '%s\n' --server --no-server --settings
    exit 0
fi
[ "$#" = 4 ] && [ "$1" = --settings ] && [ "$3" = server ] && [ "$4" = status ] || exit 2
case "$2" in
    '{"sharedServer":"off"}'|'{"sharedServer":"attach"}'|'{"sharedServer":"auto-start"}') exit 0 ;;
    '{"sharedServer":"invalid_test_mode"}') REJECT ;;
    *) exit 2 ;;
esac
"#
        .replace("REJECT", reject);
        std::fs::write(&bin, script).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(
            verify_shared_contract(VerifiedCli::pin(bin.clone()).unwrap())
                .await
                .is_ok(),
            supported
        );
    }
}
