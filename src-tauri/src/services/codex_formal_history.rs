//! Codex rollout 正式历史与回合状态只读原语（供原生队列对账、身份绑定与持久化水位使用）。
#![allow(dead_code)]

/// 单个 rollout 文件读取上限（1 GiB）。
pub(crate) const MAX_ROLLOUT_FILE_BYTES: u64 = 1024 * 1024 * 1024;
/// 捕获阶段单条历史记录原始字节上限（32 MiB，与追加段 2 MiB 预算分开）。
pub(crate) const MAX_CAPTURE_RECORD_BYTES: usize = 32 * 1024 * 1024;

fn sha256_hex(digest: [u8; 32]) -> String {
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// 以恒定 64 KiB 缓冲流式读取恰好 `len` 字节并计算 SHA-256。
fn stream_sha256_exact<R: std::io::Read>(reader: &mut R, len: u64) -> std::io::Result<[u8; 32]> {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    let mut remaining = len;
    let mut buffer = [0u8; 64 * 1024];
    while remaining > 0 {
        let want = remaining.min(buffer.len() as u64) as usize;
        reader.read_exact(&mut buffer[..want])?;
        hasher.update(&buffer[..want]);
        remaining -= want as u64;
    }
    Ok(hasher.finalize().into())
}

/// 流式有界读行结果。
struct BoundedLine {
    /// 本行总字节数（含可能的结尾 `\n`）；0 表示 EOF。
    len: u64,
    /// 本行是否以 `\n` 结尾。
    has_newline: bool,
    /// 本行是否全部为 ASCII 空白字符。
    all_ws: bool,
    /// 本行长度超过 `max_buf_bytes`（`buf` 已清空，不保留超长字节）。
    overflowed: bool,
}

/// 基于 `BufRead::fill_buf` / `consume` 的有界流式读行：
/// - `reject_on_overflow == true`：一旦本行累计字节数超过 `max_buf_bytes` 立即返回 `overflowed = true`，不再继续读入或分配；
/// - `reject_on_overflow == false`：超过 `max_buf_bytes` 后清空 `buf`，流式排空本行剩余字节直到 `\n` 或 EOF，并继续回调 `on_chunk`。
fn read_line_bounded<R: std::io::BufRead>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    max_buf_bytes: Option<usize>,
    reject_on_overflow: bool,
    mut on_chunk: impl FnMut(&[u8]),
) -> std::io::Result<BoundedLine> {
    buf.clear();
    let mut len = 0u64;
    let mut has_newline = false;
    let mut all_ws = true;
    let mut overflowed = false;

    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            break;
        }
        let (take, found_nl) = match available.iter().position(|&b| b == b'\n') {
            Some(pos) => (pos + 1, true),
            None => (available.len(), false),
        };
        let chunk = &available[..take];
        let next_len = len + take as u64;

        if !overflowed && max_buf_bytes.is_some_and(|limit| next_len > limit as u64) {
            overflowed = true;
            buf.clear();
            if reject_on_overflow {
                reader.consume(take);
                return Ok(BoundedLine {
                    len: next_len,
                    has_newline: found_nl,
                    all_ws: false,
                    overflowed: true,
                });
            }
        }

        on_chunk(chunk);
        if all_ws && !chunk.iter().all(u8::is_ascii_whitespace) {
            all_ws = false;
        }
        if !overflowed {
            buf.extend_from_slice(chunk);
        }
        len = next_len;
        reader.consume(take);
        if found_nl {
            has_newline = true;
            break;
        }
    }

    Ok(BoundedLine {
        len,
        has_newline,
        all_ws,
        overflowed,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ContentRole {
    User,
    Assistant,
}

/// 从 rollout 的 `payload.content` 取正文（形态一：字符串；形态二：数组。
/// 数组元素形如 `{"type":"input_text","text":"..."}`）。
fn message_text_of(payload: &serde_json::Value) -> Option<String> {
    let content = payload.get("content")?;
    if let Some(s) = content.as_str() {
        return Some(s.to_string());
    }
    let arr = content.as_array()?;
    let mut parts: Vec<String> = Vec::new();
    for item in arr {
        if let Some(t) = item.get("text").and_then(|t| t.as_str()) {
            parts.push(t.to_string());
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(""))
    }
}

/// 可持久化的正式记录边界。SHA-256 覆盖完整字节前缀，并非 UI 可见指纹。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct FormalWatermark {
    pub file_identity: (u32, u64),
    pub file_created: u64,
    pub session_meta_id: String,
    /// 最后一条有换行符的完整记录之后的字节位置。
    pub file_len: u64,
    pub record_count: u64,
    pub prefix_sha256: [u8; 32],
}

/// 只读文件戳：仅文件元数据（身份/创建代际/长度/修改时间），不读 rollout 正文。
///
/// 供提交写许可的短窗口内确认“先算好的 A/B 水位仍属同一文件代际”：许可外
/// 的 `exact_append` 可能耗时（完整前缀核对），等待共享写许可期间另一写者
/// 仍可能追加/改写。持许可后只取本戳做 O(1) 逐项比对；读不到即不可确认，
/// 调用方必须零写。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FormalFileStamp {
    pub file_identity: (u32, u64),
    pub file_created: u64,
    pub file_len: u64,
    pub modified_time: u64,
}

impl FormalFileStamp {
    /// 文件戳是否与一份已核对水位的身份/创建代际/长度逐项一致。
    ///
    /// `modified_time` 不参与这里：水位本身不记录修改时间；但它必须与
    /// “期望戳”逐项相等，用于捕捉同长原地改写（长度不变、修改时间变）。
    pub(crate) fn matches_watermark(&self, watermark: &FormalWatermark) -> bool {
        self.file_identity == watermark.file_identity
            && self.file_created == watermark.file_created
            && self.file_len == watermark.file_len
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ExactUserRecord {
    pub record_end: u64,
    /// 非纯文本或无正文的用户记录仍计数，但不得与纯文本载荷匹配。
    pub digest: Option<[u8; 32]>,
}

pub(crate) fn exact_text_hash(text: &str) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    Sha256::digest(text.as_bytes()).into()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ExactFormalSnapshot {
    /// P1-4：同一次精确读返回的短期只读凭据（不持久化、不跨重启复用）。
    /// 调用方（W4 prepare/clear、普通 fill/submit 短守卫）直接使用本戳，
    /// 不得在精确读之后另取一份基线戳代替。
    pub stamp: VerifiedHistoryStamp,
    pub watermark: FormalWatermark,
    pub exact_users: Vec<ExactUserRecord>,
    complete: bool,
    // 暂时兼容旧编排。T4 用 watermark + read_exact_formal_append 替换此接口。
    pub file_identity: (u32, u64),
    pub file_len: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileStamp {
    identity: (u32, u64),
    created: u64,
    len: u64,
    modified: u64,
    /// 文件元数据变更时刻（Windows `FILE_BASIC_INFO.ChangeTime`；unix `ctime`）。
    ///
    /// P1-4：LastWriteTime 可被写者/工具复原，单靠长度 + LastWrite 无法捕捉
    /// 同长原地改写。为零表示该形态取不到可信变更信号 → 精确读闭门。
    change: u64,
}

/// 精确历史读允许的文件形态白名单（P1-4）。
///
/// 短凭据依赖一个前提：同一路径/文件 ID/长度下的改写**一定**改变某个可观察
/// 元数据。该前提只在明确受支持的“文件系统 + 卷类型”组合上成立：
///
/// * Windows：本地固定 NTFS 卷——NTFS 在每次内容/元数据改写时更新
///   `ChangeTime`（`FILE_BASIC_INFO.ChangeTime`），可区分同长原地改写；
/// * unix：本地文件系统 ctime 可用的形态（本项目的 mac 开发路径）。
///
/// 其它形态（网络卷 / 可移动 / 光驱 / 未知卷、FAT32/exFAT/ReFS 等不维护
/// ChangeTime 或语义不足的文件系统）**一律闭门**：不能用长度 + 文件 ID 冒充
/// 短凭据。真实临时文件的测试只证明“测试卷属于受支持形态”，不能外推到所有
/// rollout 所在卷，因此每个文件都要在其真实句柄上重做本校验。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HistoryFileForm {
    /// Windows：本地固定 NTFS 卷。
    #[cfg(windows)]
    LocalFixedNtfs,
    /// unix：本地文件系统，ctime 变更信号可用。
    #[cfg(unix)]
    UnixChangeTime,
}

impl HistoryFileForm {
    /// 形态的稳定诊断码（报告/P1-2 预检用；主写路径只看 `Result` 是否 Ok）。
    #[allow(dead_code)]
    pub(crate) fn code(&self) -> &'static str {
        match *self {
            #[cfg(windows)]
            Self::LocalFixedNtfs => "local_fixed_ntfs",
            #[cfg(unix)]
            Self::UnixChangeTime => "unix_change_time",
        }
    }

    /// 合成替身形态：只用于无真实文件的测试/回环宿主戳，绝不由生产读签发。
    #[cfg(test)]
    fn synthetic() -> Self {
        #[cfg(windows)]
        {
            Self::LocalFixedNtfs
        }
        #[cfg(unix)]
        {
            Self::UnixChangeTime
        }
    }

    /// `FormalContentOnly` 读取签发的占位形态：本次读取**没有**验证过形态。
    ///
    /// 它只让 `VerifiedHistoryStamp` 保持可构造；W4 短许可必须看
    /// `is_short_usable()`，false 即闭门，不会把这个占位值当成"已证明受支持"。
    #[cfg(windows)]
    fn unverified_for_content_only() -> Self {
        Self::LocalFixedNtfs
    }

    #[cfg(unix)]
    fn unverified_for_content_only() -> Self {
        Self::UnixChangeTime
    }
}

/// 文件形态校验的明确闭门原因（诊断/报告用；既有 reader 仍返回 `Err(())`，
/// 接口语义不变，原因只能从 [`exact_history_file_form`] 或本枚举读取）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum HistoryFileFormRefusal {
    /// 卷/文件元数据取不到（句柄接口失败、卷序列号或文件系统名缺失）。
    MetadataUnavailable,
    /// 文件系统不在白名单（如 FAT32 / exFAT / 未知）。
    FilesystemUnsupported,
    /// 无法证明是本地固定卷（网络 / 可移动 / 光驱 / 未知，含查询失败）。
    VolumeNotFixedLocal,
    /// 卷信息查询到的序列号与句柄文件身份不一致（卷被替换 / 映射可疑）。
    VolumeIdentityMismatch,
    /// 取不到可信变更信号（ChangeTime 缺失或为零）。
    ChangeSignalUnavailable,
}

impl HistoryFileFormRefusal {
    /// 闭门原因的稳定诊断码（报告/P1-2 预检用；主写路径只看 `Err`）。
    #[allow(dead_code)]
    pub(crate) fn code(&self) -> &'static str {
        match self {
            Self::MetadataUnavailable => "history_form_metadata_unavailable",
            Self::FilesystemUnsupported => "history_form_filesystem_unsupported",
            Self::VolumeNotFixedLocal => "history_form_volume_not_fixed_local",
            Self::VolumeIdentityMismatch => "history_form_volume_identity_mismatch",
            Self::ChangeSignalUnavailable => "history_form_change_signal_unavailable",
        }
    }
}

/// Win32 `GetDriveTypeW` 的 `DRIVE_FIXED` / `DRIVE_REMOTE` 字面值。
///
/// 用字面值而不是导入常量：常量位于 `Win32_System_WindowsProgramming`，
/// 本 crate 未启用该 feature，而这两个值是稳定的 Win32 ABI 契约。
#[cfg(windows)]
const WIN_DRIVE_FIXED: u32 = 3;
#[cfg(windows)]
const WIN_DRIVE_REMOTE: u32 = 4;

/// 合成/真实卷事实 → 形态判定（纯函数；测试可直接喂不支持形态）。
#[cfg(windows)]
#[derive(Debug, Clone, Copy)]
struct HistoryVolumeFacts<'a> {
    filesystem_name: Option<&'a str>,
    drive_type: Option<u32>,
    volume_serial: Option<u32>,
    file_volume_serial: u32,
    change_time: Option<u64>,
}

#[cfg(windows)]
fn classify_history_file_form(
    facts: HistoryVolumeFacts<'_>,
) -> Result<HistoryFileForm, HistoryFileFormRefusal> {
    let filesystem = facts
        .filesystem_name
        .ok_or(HistoryFileFormRefusal::MetadataUnavailable)?;
    if !filesystem.eq_ignore_ascii_case("NTFS") {
        return Err(HistoryFileFormRefusal::FilesystemUnsupported);
    }
    if facts.drive_type != Some(WIN_DRIVE_FIXED) {
        return Err(HistoryFileFormRefusal::VolumeNotFixedLocal);
    }
    let serial = facts
        .volume_serial
        .ok_or(HistoryFileFormRefusal::MetadataUnavailable)?;
    if serial != facts.file_volume_serial {
        return Err(HistoryFileFormRefusal::VolumeIdentityMismatch);
    }
    if facts.change_time.is_none_or(|change| change == 0) {
        return Err(HistoryFileFormRefusal::ChangeSignalUnavailable);
    }
    Ok(HistoryFileForm::LocalFixedNtfs)
}

/// 一次读取是否具备可信的“元数据变更”信号（ChangeTime 非零）。
///
/// 长度 + 文件 ID 不是短凭据；该信号缺失时宁可拒绝，也不退化成
/// “同长同 ID 即未变化”。注意这只是必要条件：[`HistoryFileForm`] 的卷/文件
/// 系统白名单由 [`history_file_form`] 在每个真实句柄上单独证明。
fn has_usable_change_signal(stamp: &FileStamp) -> Result<(), ()> {
    if stamp.change == 0 {
        return Err(());
    }
    Ok(())
}

/// 在真实句柄上验证受支持文件形态（Windows：本地固定 NTFS 卷）。
///
/// 任一事实缺失/不符即返回明确原因；调用方必须闭门。`stamp.change == 0`
/// 表示**本句柄**取不到 ChangeTime，排在卷/文件系统判定之后给出独立原因，
/// 避免把“看得到但不能信”的卷误报成“取不到元数据”。
#[cfg(windows)]
fn history_file_form(
    file: &std::fs::File,
    stamp: &FileStamp,
) -> Result<HistoryFileForm, HistoryFileFormRefusal> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::GetVolumeInformationByHandleW;

    let handle = HANDLE(file.as_raw_handle());
    let mut filesystem_buffer = [0u16; 64];
    let mut volume_serial = 0u32;
    // `addr_of_mut!` 只取地址、不制造 `&mut` 引用，避免临时可变借用与稍后
    // 读取 `volume_serial` 的借用检查纠缠。
    let volume_serial_ptr = std::ptr::addr_of_mut!(volume_serial);
    let query = unsafe {
        GetVolumeInformationByHandleW(
            handle,
            None,
            Some(volume_serial_ptr),
            None,
            None,
            Some(filesystem_buffer.as_mut_slice()),
        )
    };
    let filesystem = query.ok().map(|()| {
        let end = filesystem_buffer
            .iter()
            .position(|unit| *unit == 0)
            .unwrap_or(filesystem_buffer.len());
        String::from_utf16_lossy(&filesystem_buffer[..end])
    });
    classify_history_file_form(HistoryVolumeFacts {
        filesystem_name: filesystem.as_deref(),
        drive_type: final_path_drive_type(handle),
        volume_serial: filesystem.is_some().then_some(volume_serial),
        file_volume_serial: stamp.identity.0,
        change_time: (stamp.change != 0).then_some(stamp.change),
    })
}

/// 句柄最终路径 → 卷根 → `GetDriveTypeW`。无法证明为本地固定卷返回 `None`
/// （含 UNC 之外的查询失败），由分类器统一按 `VolumeNotFixedLocal` 闭门。
#[cfg(windows)]
fn final_path_drive_type(handle: windows::Win32::Foundation::HANDLE) -> Option<u32> {
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::{
        GetDriveTypeW, GetFinalPathNameByHandleW, GetVolumePathNameW, VOLUME_NAME_DOS,
    };

    let mut path_buffer = [0u16; 1024];
    let len =
        unsafe { GetFinalPathNameByHandleW(handle, &mut path_buffer, VOLUME_NAME_DOS) } as usize;
    if len == 0 || len > path_buffer.len() {
        return None;
    }
    let mut path: Vec<u16> = path_buffer[..len].to_vec();
    // 去掉 `\\?\` 前缀；之后仍是 UNC 形态（`\\server\...` 或
    // `UNC\server\...`）= 网络卷，直接按远端闭门。
    const PREFIX: [u16; 4] = [92, 92, 63, 92];
    if path.len() >= PREFIX.len() && path[..PREFIX.len()] == PREFIX {
        path.drain(..PREFIX.len());
    }
    const UNC_TAG: [u16; 4] = [85, 78, 67, 92]; // "UNC\"
    if (path.len() >= 2 && path[0] == 92 && path[1] == 92)
        || (path.len() >= UNC_TAG.len() && path[..UNC_TAG.len()] == UNC_TAG)
    {
        return Some(WIN_DRIVE_REMOTE);
    }
    path.push(0);
    let mut volume_buffer = [0u16; 1024];
    unsafe { GetVolumePathNameW(PCWSTR(path.as_ptr()), &mut volume_buffer) }.ok()?;
    let root_len = volume_buffer.iter().position(|unit| *unit == 0)?;
    if root_len == 0 {
        return None;
    }
    let mut root: Vec<u16> = volume_buffer[..root_len].to_vec();
    root.push(0);
    // `GetDriveTypeW` 失败返回 `DRIVE_UNKNOWN(0)`，同样视为不可证明。
    let drive_type = unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) };
    (drive_type != 0).then_some(drive_type)
}

/// unix 形态：本地文件系统由内核维护 ctime；仍要求变更信号非零。
#[cfg(unix)]
fn history_file_form(
    _file: &std::fs::File,
    stamp: &FileStamp,
) -> Result<HistoryFileForm, HistoryFileFormRefusal> {
    has_usable_change_signal(stamp)
        .map(|()| HistoryFileForm::UnixChangeTime)
        .map_err(|()| HistoryFileFormRefusal::ChangeSignalUnavailable)
}

/// 诊断入口：按路径回答“该精确历史读目标是否属于受支持文件形态”。
///
/// 只取句柄元数据（不读正文、不遍历），返回明确闭门原因；既有精确读
/// reader 仍按 `Err(())` 闭门，接口语义不变。供报告/诊断与 P1-2 预检使用，
/// 主写路径不依赖它。
#[cfg(windows)]
#[allow(dead_code)]
pub(crate) fn exact_history_file_form(
    path: &std::path::Path,
) -> Result<HistoryFileForm, HistoryFileFormRefusal> {
    let file =
        std::fs::File::open(path).map_err(|_| HistoryFileFormRefusal::MetadataUnavailable)?;
    let stamp = file_stamp(&file).map_err(|_| HistoryFileFormRefusal::MetadataUnavailable)?;
    history_file_form(&file, &stamp)
}

#[cfg(windows)]
fn file_stamp(file: &std::fs::File) -> Result<FileStamp, ()> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        FileBasicInfo, GetFileInformationByHandle, GetFileInformationByHandleEx,
        BY_HANDLE_FILE_INFORMATION, FILE_BASIC_INFO,
    };
    let handle = HANDLE(file.as_raw_handle());
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(handle, &mut info) }.map_err(|_| ())?;
    // ChangeTime 只能从 FILE_BASIC_INFO 取（BY_HANDLE_FILE_INFORMATION 没有）。
    //
    // 这里**不**因该调用失败或返回 0 而拒绝：底层 `file_stamp` 同时服务原生队列
    // reader（`read_formal_turn_append*`）等既有入口，其语义不得改变。只能签
    // 短凭据的精确历史读入口（[`capture_rollout_handle`]）用
    // [`has_usable_change_signal`] + [`history_file_form`] 双重闭门。
    let mut basic = FILE_BASIC_INFO::default();
    let change = unsafe {
        GetFileInformationByHandleEx(
            handle,
            FileBasicInfo,
            (&mut basic as *mut FILE_BASIC_INFO).cast(),
            std::mem::size_of::<FILE_BASIC_INFO>() as u32,
        )
    }
    .ok()
    .map(|()| basic.ChangeTime as u64)
    .unwrap_or(0);
    let join = |hi, lo| (u64::from(hi) << 32) | u64::from(lo);
    let index = join(info.nFileIndexHigh, info.nFileIndexLow);
    let created = join(
        info.ftCreationTime.dwHighDateTime,
        info.ftCreationTime.dwLowDateTime,
    );
    if index == 0 || created == 0 {
        return Err(());
    }
    let stamp = FileStamp {
        identity: (info.dwVolumeSerialNumber, index),
        created,
        len: join(info.nFileSizeHigh, info.nFileSizeLow),
        modified: join(
            info.ftLastWriteTime.dwHighDateTime,
            info.ftLastWriteTime.dwLowDateTime,
        ),
        change,
    };
    Ok(stamp)
}

#[cfg(unix)]
fn file_stamp(file: &std::fs::File) -> Result<FileStamp, ()> {
    use std::os::unix::fs::MetadataExt;
    let m = file.metadata().map_err(|_| ())?;
    Ok(FileStamp {
        identity: (m.dev() as u32, m.ino()),
        created: m
            .created()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos() as u64),
        len: m.len(),
        modified: (m.mtime() as u64)
            .wrapping_mul(1_000_000_000)
            .wrapping_add(m.mtime_nsec() as u64),
        change: (m.ctime() as u64)
            .wrapping_mul(1_000_000_000)
            .wrapping_add(m.ctime_nsec() as u64),
    })
}

/// 精确读的签发策略（P1-4 P2 修正：UIA 短戳资格与 NQ 精确正文读取分离）。
///
/// `capture_rollout_handle` 同时服务两类消费者，收紧面必须分开：
///
/// * [`Self::UiaShortStamp`]：UIA/W4 需要**可短复核**的凭据。要求受支持文件形态
///   （本地固定 NTFS / unix ctime）与可用 ChangeTime，否则闭门——没有可信变更
///   信号就不能把长度 + 文件 ID 当短凭据。
/// * [`Self::FormalContentOnly`]：原生队列（NQ）只读正式水位/正文。它的契约是
///   「代际 + 双读 + 冻结前缀」，**不**依赖 ChangeTime，也不因卷非 NTFS 而拒绝；
///   语义与 P1-4 之前完全一致。该策略签发的戳只描述读取事实，W4 不得拿它做
///   短许可判据（`VerifiedHistoryStamp` 上的 `stamp_is_short_usable` 标记区分）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StampPolicy {
    UiaShortStamp,
    FormalContentOnly,
}

/// 一次精确历史读签发的短期只读凭据（P1-4）。
///
/// **不持久化、不序列化、不跨重启或重读复用。** 它只回答一个问题：
/// “刚才那次已经通过双读/读后/路径复核的精确读取，读到的到底是文件的哪个状态？”
/// W4 prepare/clear 在许可内直接拿这次读取返回的戳做 O(1) 元数据全等复查，
/// 而不是在精确读之后再另取一份基线戳（那会把校验之后、取戳之前的同长改写
/// 认成未变化）。
///
/// 绑定：
/// * `thread_id`：本次读取的 rollout `session_meta.id`；
/// * `path`：按索引解析并完成路径复核的 rollout 路径（钉句柄读取没有路径，
///   `None` 表示不可按路径复核）；
/// * `watermark`：同一次读取的完整持久水位（代际/长度/记录数/前缀摘要）；
/// * 文件身份、创建代际、读取长度、LastWrite 与 ChangeTime：同句柄首读前、
///   复读后以及路径复核一致才签发；
/// * `file_form`：签发时在**同一真实句柄**上验证过的受支持文件形态
///   （本地固定 NTFS 卷 / unix ctime 形态）。不属于白名单即不签发。
/// * `short_usable`：本戳是否具备 W4 短许可资格（`StampPolicy::UiaShortStamp`
///   签发为 true；`FormalContentOnly` 为 false，即使当前卷恰好受支持也不冒充）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct VerifiedHistoryStamp {
    thread_id: String,
    path: Option<std::path::PathBuf>,
    watermark: FormalWatermark,
    file_identity: (u32, u64),
    file_created: u64,
    file_len: u64,
    last_write_time: u64,
    change_time: u64,
    file_form: HistoryFileForm,
    short_usable: bool,
}

impl VerifiedHistoryStamp {
    /// 测试/回环宿主替身：合成同读戳（无绑定路径；只能由覆写
    /// `verified_history_stamp_holds` 的合成 watcher 消费，绝不代表生产可复查）。
    #[cfg(test)]
    pub(crate) fn synthetic(watermark: FormalWatermark, change_time: u64) -> Self {
        Self {
            thread_id: watermark.session_meta_id.clone(),
            path: None,
            watermark,
            file_identity: (1, 1),
            file_created: 17,
            file_len: 0,
            last_write_time: 0,
            change_time,
            file_form: HistoryFileForm::synthetic(),
            short_usable: true,
        }
    }

    fn from_capture(
        watermark: FormalWatermark,
        stamp: &FileStamp,
        file_form: HistoryFileForm,
        policy: StampPolicy,
    ) -> Self {
        Self {
            thread_id: watermark.session_meta_id.clone(),
            path: None,
            watermark,
            file_identity: stamp.identity,
            file_created: stamp.created,
            file_len: stamp.len,
            last_write_time: stamp.modified,
            change_time: stamp.change,
            file_form,
            short_usable: policy == StampPolicy::UiaShortStamp,
        }
    }

    /// 路径复核通过后绑定路径；调用方必须先确认第二句柄元数据全等。
    fn bind_verified_path(&mut self, path: std::path::PathBuf) {
        self.path = Some(path);
    }

    pub(crate) fn thread_id(&self) -> &str {
        &self.thread_id
    }

    pub(crate) fn watermark(&self) -> &FormalWatermark {
        &self.watermark
    }

    /// 本次读取绑定的 rollout 路径；钉句柄读取为 `None`（不可按路径复核）。
    pub(crate) fn path(&self) -> Option<&std::path::Path> {
        self.path.as_deref()
    }

    pub(crate) fn change_time(&self) -> u64 {
        self.change_time
    }

    /// 旧式 `FormalFileStamp` 投影（不含 ChangeTime），仅供兼容/诊断；
    /// 短许可内**不得**拿它代替本凭据。
    pub(crate) fn formal_file_stamp(&self) -> FormalFileStamp {
        FormalFileStamp {
            file_identity: self.file_identity,
            file_created: self.file_created,
            file_len: self.file_len,
            modified_time: self.last_write_time,
        }
    }

    pub(crate) fn matches_watermark(&self, watermark: &FormalWatermark) -> bool {
        self.watermark == *watermark
    }

    /// 本戳是否具备 W4 短许可资格（只有 `StampPolicy::UiaShortStamp` 签发为真）。
    ///
    /// NQ 的 `FormalContentOnly` 读取也会产出 `VerifiedHistoryStamp`（携带同读
    /// 水位与元数据事实），但它**不是**短凭据：W4 侧必须先看本标记，false 即
    /// 按不可确认闭门，不得拿长度 + ID 冒充。
    pub(crate) fn is_short_usable(&self) -> bool {
        self.short_usable
    }

    fn matches_file_stamp(&self, current: &FileStamp) -> bool {
        self.file_identity == current.identity
            && self.file_created == current.created
            && self.file_len == current.len
            && self.last_write_time == current.modified
            && self.change_time == current.change
    }
}

/// 短许可内的 O(1) 元数据全等复查：**不读正文、不枚举、不持锁**。
///
/// 要求路径仍与戳绑定路径一致、文件仍可打开、文件形态仍与签发时一致且属
/// 受支持白名单（本地固定 NTFS / unix ctime 形态），且全部元数据（含
/// ChangeTime）与同读凭据逐项相等。任一不满足即 false，调用方零写。
pub(crate) fn verified_history_stamp_holds_at_path(
    stamp: &VerifiedHistoryStamp,
    mapped_path: &std::path::Path,
) -> bool {
    let Some(bound) = stamp.path.as_deref() else {
        return false;
    };
    if bound != mapped_path {
        return false;
    }
    let Ok(file) = std::fs::File::open(mapped_path) else {
        return false;
    };
    let Ok(current) = file_stamp(&file) else {
        return false;
    };
    let form = history_file_form(&file, &current).ok();
    // 双保险：绑定戳签发时已验过形态；当前形态若不再属于受支持白名单、与签发
    // 形态不一致或取不到变更信号，也必须闭门（不得退回长度 + ID 比对）。
    verified_history_stamp_holds_with_form(stamp, current, form)
}

/// 短复核的纯判定核心：短资格 + 元数据全等 + 形态与签发时一致。
///
/// `short_usable == false`（NQ `FormalContentOnly` 读取产生的戳）一律 false：
/// 那些戳只证明"读取事实"，不构成 W4 短凭据。测试可注入合成形态，不用真实
/// 网络盘/FAT32 卷。
fn verified_history_stamp_holds_with_form(
    stamp: &VerifiedHistoryStamp,
    current: FileStamp,
    current_form: Option<HistoryFileForm>,
) -> bool {
    stamp.is_short_usable()
        && has_usable_change_signal(&current).is_ok()
        && current_form == Some(stamp.file_form)
        && stamp.matches_file_stamp(&current)
}

/// 生产短复核：按线程做一次**无等待**只读索引映射点查，再做元数据全等复查。
///
/// 索引被锁/映射改指/线程消失/元数据不可用/任一字段不等 → false（闭门）。
/// 不使用默认 1000ms busy 等待，避免写许可或事务内被 SQLite 阻塞。
#[cfg(windows)]
pub(crate) fn verified_history_stamp_holds(stamp: &VerifiedHistoryStamp) -> bool {
    let Some(bound) = stamp.path.as_deref() else {
        return false;
    };
    match thread_rollout_path_nowait(&stamp.thread_id) {
        Ok(mapped) if mapped == bound => verified_history_stamp_holds_at_path(stamp, &mapped),
        _ => false,
    }
}

/// 首读 + 同句柄复读 + 解析 + 读后句柄戳复核的共用核心（**不重开路径**）。
///
/// P1-4：这里的严格形态门**只对 `StampPolicy::UiaShortStamp` 生效**。
/// 原生队列（NQ）的正式水位/精确正文读取沿用 `FormalContentOnly`：其契约是
/// 「代际 + 双读 + 冻结前缀」，不依赖 ChangeTime，也不因卷非 NTFS 而拒绝，
/// 语义与 P1-4 之前完全一致。底层 `file_stamp` 仍可报告 `change == 0`。
fn capture_rollout_handle(
    file: &mut std::fs::File,
    stamp: &FileStamp,
    baseline: Option<&FormalWatermark>,
    policy: StampPolicy,
) -> Result<ExactFormalSnapshot, ()> {
    capture_rollout_handle_with_limit(
        file,
        stamp,
        baseline,
        policy,
        MAX_CAPTURE_RECORD_BYTES,
        true,
    )
}

fn capture_rollout_handle_with_limit(
    file: &mut std::fs::File,
    stamp: &FileStamp,
    baseline: Option<&FormalWatermark>,
    policy: StampPolicy,
    max_record_bytes: usize,
    collect_exact_users: bool,
) -> Result<ExactFormalSnapshot, ()> {
    use sha2::{Digest, Sha256};
    use std::io::{BufReader, Read, Seek, SeekFrom};
    let mut file_form = None;
    if policy == StampPolicy::UiaShortStamp {
        // 短凭据资格：必须同时具备可信变更信号与受支持文件形态。
        has_usable_change_signal(stamp)?;
        file_form = Some(history_file_form(file, stamp).map_err(|_| ())?);
    }
    file.seek(SeekFrom::Start(0)).map_err(|_| ())?;
    let mut reader = BufReader::with_capacity(64 * 1024, (&mut *file).take(stamp.len));
    let mut pass1_full_hasher = Sha256::new();
    let mut complete_hasher = Sha256::new();
    let mut total_read = 0u64;
    let mut exact_users = Vec::new();
    let mut session_meta_id: Option<String> = None;
    let mut file_len = 0u64;
    let mut record_count = 0u64;
    let mut checked_baseline = baseline.is_none();
    let mut line_buf = Vec::new();
    loop {
        let line = read_line_bounded(
            &mut reader,
            &mut line_buf,
            Some(max_record_bytes),
            true,
            |chunk| {
                pass1_full_hasher.update(chunk);
            },
        )
        .map_err(|_| ())?;
        if line.len == 0 {
            break;
        }
        if line.overflowed {
            // 单条记录（含无换行的超长半行）在缓冲扩容前立即拒绝，绝不跳过 JSON 验证。
            return Err(());
        }
        total_read += line.len;
        if !line.has_newline {
            // 未写完的尾行不当完整记录，也不计入水位。
            break;
        }
        complete_hasher.update(&line_buf);
        file_len += line.len;
        if !line.all_ws {
            let value: serde_json::Value = serde_json::from_slice(&line_buf).map_err(|_| ())?;
            record_count += 1;
            let kind = value.get("type").and_then(|v| v.as_str()).ok_or(())?;
            let payload = value.get("payload");
            if kind == "response_item" && !payload.is_some_and(serde_json::Value::is_object) {
                return Err(());
            }
            if record_count == 1 {
                if kind != "session_meta" {
                    return Err(());
                }
                session_meta_id = Some(
                    payload
                        .and_then(|v| v.get("id"))
                        .and_then(|v| v.as_str())
                        .filter(|id| !id.trim().is_empty())
                        .ok_or(())?
                        .into(),
                );
            } else if kind == "session_meta" {
                return Err(());
            } else if let Some(payload) = payload {
                let role = record_role(kind, payload)?;
                let text = role.and_then(|_| message_text_of(payload));
                let tombstone = role == Some(ContentRole::User)
                    && text.as_deref().is_some_and(|s| {
                        s.starts_with(crate::monitor::codex_parser::CODEX_TURN_ABORTED_MARKER)
                    });
                // 既有墓碑切断可见段、不是正式用户消息。若出现在追加段，纯文本前缀
                // 不能区分系统墓碑与同文用户消息。拒绝核对，不把它删掉来凑唯一增量。
                if tombstone && baseline.is_some() && checked_baseline {
                    return Err(());
                }
                if collect_exact_users
                    && role == Some(ContentRole::User)
                    && !tombstone
                    && checked_baseline
                {
                    let plain = exact_user_text(payload);
                    exact_users.push(ExactUserRecord {
                        record_end: file_len,
                        digest: plain.as_deref().map(exact_text_hash),
                    });
                }
            }
        }
        if let Some(b) = baseline.filter(|b| b.file_len == file_len) {
            let hash: [u8; 32] = complete_hasher.clone().finalize().into();
            if record_count != b.record_count
                || hash != b.prefix_sha256
                || session_meta_id.as_deref() != Some(b.session_meta_id.as_str())
            {
                return Err(());
            }
            checked_baseline = true;
        }
    }
    if total_read != stamp.len {
        return Err(());
    }
    let pass1_digest: [u8; 32] = pass1_full_hasher.finalize().into();
    file.seek(SeekFrom::Start(0)).map_err(|_| ())?;
    let pass2_digest = stream_sha256_exact(file, stamp.len).map_err(|_| ())?;
    if pass2_digest != pass1_digest {
        return Err(());
    }
    if !checked_baseline {
        return Err(());
    }
    let session_meta_id = session_meta_id.ok_or(())?;
    let after = file_stamp(file)?;
    if after != *stamp {
        return Err(());
    }
    if policy == StampPolicy::UiaShortStamp {
        // 形态在同一次读取的后置戳上再验一次：读期间若卷被替换/重定向，
        // 前验通过也不代表后验仍属受支持形态。
        file_form = Some(history_file_form(file, &after).map_err(|_| ())?);
    }
    let watermark = FormalWatermark {
        file_identity: stamp.identity,
        file_created: stamp.created,
        session_meta_id,
        file_len,
        record_count,
        prefix_sha256: complete_hasher.finalize().into(),
    };
    Ok(ExactFormalSnapshot {
        stamp: VerifiedHistoryStamp::from_capture(
            watermark.clone(),
            stamp,
            file_form.unwrap_or_else(HistoryFileForm::unverified_for_content_only),
            policy,
        ),
        watermark,
        exact_users,
        complete: file_len == stamp.len,
        file_identity: stamp.identity,
        file_len,
    })
}

/// 首次读取与复读共用一个句柄和首次测得的固定长度。路径复核的第二句柄不读正文。
///
/// P1-4：返回的快照携带**同一次读取**得到的 [`VerifiedHistoryStamp`]。首读前、
/// 同句柄复读后与路径第二句柄三处元数据全等才签发（含 ChangeTime；后者由
/// [`StampPolicy`] 决定是否强制）；任一不一致或元数据不可用即 `Err(())`
/// （闭门），调用方不需要也不得再另取基线戳。
///
/// `policy` 区分两类消费者：UIA 短戳入口用 [`StampPolicy::UiaShortStamp`]，
/// NQ 正式水位/正文读取用 [`StampPolicy::FormalContentOnly`]（语义与 P1-4 前一致）。
fn capture_rollout_with(
    path: &std::path::Path,
    baseline: Option<&FormalWatermark>,
    policy: StampPolicy,
) -> Result<ExactFormalSnapshot, ()> {
    let mut file = std::fs::File::open(path).map_err(|_| ())?;
    let stamp = file_stamp(&file)?;
    // 过大的记录也不是排除证据；保留该索引项为不可读，不无界分配内存。
    if stamp.len > MAX_ROLLOUT_FILE_BYTES
        || baseline.is_some_and(|b| {
            b.file_identity != stamp.identity
                || b.file_created != stamp.created
                || b.file_len > stamp.len
        })
    {
        return Err(());
    }
    let mut captured = capture_rollout_handle(&mut file, &stamp, baseline, policy)?;
    let path_file = std::fs::File::open(path).map_err(|_| ())?;
    if file_stamp(&file)? != stamp || file_stamp(&path_file)? != stamp {
        return Err(());
    }
    // 路径第二句柄复核通过，才把“索引映射到的路径”写入同读戳。
    captured.stamp.bind_verified_path(path.to_path_buf());
    Ok(captured)
}

/// 既有两参入口：NQ/通用精确读取语义（`FormalContentOnly`）。
///
/// 不强制 UIA 短凭据的卷/形态门；水位、双读、读后戳复核、路径复核语义与
/// P1-4 之前完全一致。W4 短许可**不得**消费本入口签发的戳（其
/// `is_short_usable()` 为 false）。
fn capture_rollout(
    path: &std::path::Path,
    baseline: Option<&FormalWatermark>,
) -> Result<ExactFormalSnapshot, ()> {
    capture_rollout_with(path, baseline, StampPolicy::FormalContentOnly)
}

fn record_role(kind: &str, payload: &serde_json::Value) -> Result<Option<ContentRole>, ()> {
    if kind != "response_item" {
        return Ok(None);
    }
    if payload.get("type").and_then(|v| v.as_str()).ok_or(())? != "message" {
        return Ok(None);
    }
    match payload.get("role").and_then(|v| v.as_str()) {
        Some("user") => Ok(Some(ContentRole::User)),
        Some("assistant")
            if payload.get("phase").and_then(|v| v.as_str()) != Some("commentary") =>
        {
            Ok(Some(ContentRole::Assistant))
        }
        Some("assistant" | "developer" | "system") => Ok(None),
        // 缺失、非法或不认识的角色不能证明该条不是第二条用户消息。
        _ => Err(()),
    }
}

fn is_question_boundary(kind: &str, payload: &serde_json::Value) -> bool {
    let payload_type = payload.get("type").and_then(|v| v.as_str());
    let known_name = |name: &str| {
        matches!(
            name,
            "request_user_input"
                | "request_user_input_v2"
                | "requestUserInput"
                | "ask_user_question"
        )
    };
    if kind == "response_item" && payload_type == Some("function_call") {
        // 已知名称在参数损坏时仍是结构边界。未知名称使用与既有问答卡同一纯解析器，
        // 只有完整的 question/options/label 形态才算边界。
        return payload
            .get("name")
            .and_then(|v| v.as_str())
            .is_some_and(known_name)
            || payload
                .get("arguments")
                .and_then(|v| v.as_str())
                .is_some_and(|arguments| {
                    crate::inject::question::parse_questions(arguments).is_some()
                });
    }
    matches!(kind, "response_item" | "event_msg") && payload_type.is_some_and(known_name)
        || (kind == "response_item"
            && payload_type == Some("message")
            && payload.get("questions").is_some()
            && crate::inject::question::parse_questions(&payload.to_string()).is_some())
}

fn exact_user_text(payload: &serde_json::Value) -> Option<String> {
    let content = payload.get("content")?;
    if let Some(text) = content.as_str() {
        return Some(text.to_string());
    }
    let parts = content.as_array()?;
    if parts.is_empty() {
        return None;
    }
    let mut text = String::new();
    for part in parts {
        if !matches!(
            part.get("type").and_then(|v| v.as_str()),
            Some("input_text" | "text")
        ) {
            return None;
        }
        text.push_str(part.get("text")?.as_str()?);
    }
    Some(text)
}

#[cfg(windows)]
fn thread_rollout_path(thread_id: &str) -> Result<std::path::PathBuf, ()> {
    let home = dirs::home_dir().ok_or(())?;
    thread_rollout_path_with(&home.join(".codex"), thread_id, None)
}

/// 无等待索引映射点查（P1-4 短许可内用）：`busy_timeout(0)`，锁忙立即失败。
#[cfg(windows)]
fn thread_rollout_path_nowait(thread_id: &str) -> Result<std::path::PathBuf, ()> {
    let home = dirs::home_dir().ok_or(())?;
    thread_rollout_path_with(
        &home.join(".codex"),
        thread_id,
        Some(std::time::Duration::ZERO),
    )
}

/// 索引映射点查核心：显式 codex 根，便于测试只碰临时目录。
#[cfg(windows)]
fn thread_rollout_path_with(
    codex_root: &std::path::Path,
    thread_id: &str,
    busy_timeout: Option<std::time::Duration>,
) -> Result<std::path::PathBuf, ()> {
    let roots = crate::monitor::codex_thread_parser::CodexThreadRoots::from_codex_root(codex_root);
    let conn = match busy_timeout {
        None => crate::monitor::sqlite::open_readonly_with_timeout(&roots.state_db),
        Some(timeout) => open_readonly_timeout(&roots.state_db, timeout),
    }
    .ok_or(())?;
    let path: String = conn
        .query_row(
            "SELECT rollout_path FROM threads WHERE id = ?1",
            [thread_id],
            |r| r.get(0),
        )
        .map_err(|_| ())?;
    Ok(path.into())
}

/// 只读打开工具数据库并设置显式 busy 预算（`ZERO` = 不等待）。
#[cfg(windows)]
fn open_readonly_timeout(
    path: &std::path::Path,
    timeout: std::time::Duration,
) -> Option<rusqlite::Connection> {
    use rusqlite::OpenFlags;
    let conn = rusqlite::Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    let _ = conn.busy_timeout(timeout);
    Some(conn)
}

#[cfg(windows)]
/// 只读文件戳查询：按线程解析 rollout 路径后打开同一文件，仅取
/// `GetFileInformationByHandle` 元数据（不读正文、不遍历、不持 DB 事务）。
///
/// 读不到（无索引/无路径/打开失败/元数据不可用）返回 `None`；调用方必须
/// 按“代际不可确认”处理并零写。
pub(crate) fn formal_watermark_stamp(thread_id: &str) -> Option<FormalFileStamp> {
    let path = thread_rollout_path(thread_id).ok()?;
    let file = std::fs::File::open(path).ok()?;
    let stamp = file_stamp(&file).ok()?;
    if stamp.identity.0 == 0 || stamp.identity.1 == 0 || stamp.created == 0 {
        return None;
    }
    Some(FormalFileStamp {
        file_identity: stamp.identity,
        file_created: stamp.created,
        file_len: stamp.len,
        modified_time: stamp.modified,
    })
}

#[cfg(windows)]
pub(crate) fn read_exact_formal_snapshot(thread_id: &str) -> Result<ExactFormalSnapshot, ()> {
    read_thread_capture(thread_id, None)
}

/// NQ 定位器专用：从**绑定路径**读完整正式快照，不按 thread_id 重解析索引。
#[cfg(windows)]
pub(crate) fn read_exact_formal_snapshot_at(
    path: &std::path::Path,
    thread_id: &str,
) -> Result<ExactFormalSnapshot, ()> {
    #[cfg(all(windows, test))]
    crate::remote::codex_native_queue_identity::note_opened_file(path);
    // NQ 正式水位：沿用 P1-4 之前的契约，不引入 UIA 短凭据的卷/形态门。
    read_complete_thread_capture(path, thread_id, None, StampPolicy::FormalContentOnly)
}

#[cfg(all(test, windows))]
static PARENT_SNAPSHOT_CALLS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
#[cfg(all(test, windows))]
static PARENT_BUSY_CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[cfg(all(test, windows))]
pub(crate) fn reset_parent_read_call_counters() {
    use std::sync::atomic::Ordering;
    PARENT_SNAPSHOT_CALLS.store(0, Ordering::SeqCst);
    PARENT_BUSY_CALLS.store(0, Ordering::SeqCst);
}

#[cfg(all(test, windows))]
pub(crate) fn parent_read_call_counts() -> (usize, usize) {
    use std::sync::atomic::Ordering;
    (
        PARENT_SNAPSHOT_CALLS.load(Ordering::SeqCst),
        PARENT_BUSY_CALLS.load(Ordering::SeqCst),
    )
}

/// NQ 定位器专用：从**已验证 `FileId` 的钉句柄**读完整正式快照。
///
/// 零二次按路径打开：同一句柄完成首读、复读、解析与读后句柄戳复核；钉句柄
/// 无 `FILE_SHARE_DELETE`，读期间路径不可替换。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn read_exact_formal_snapshot_from_file(
    file: &mut std::fs::File,
    expected_file_id: (u64, u64),
    thread_id: &str,
) -> Result<ExactFormalSnapshot, ()> {
    #[cfg(all(test, windows))]
    PARENT_SNAPSHOT_CALLS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let stamp = file_stamp(file)?;
    if (u64::from(stamp.identity.0), stamp.identity.1) != expected_file_id {
        return Err(());
    }
    // 过大的记录也不是排除证据；不无界分配内存。
    if stamp.len > MAX_ROLLOUT_FILE_BYTES {
        return Err(());
    }
    // NQ 正式水位：沿用 P1-4 之前的契约（代际 + 双读 + 冻结前缀），
    // 不引入 UIA 短凭据的卷/形态门；且调用方只消费 watermark，不积累 `exact_users`。
    let captured = capture_rollout_handle_with_limit(
        file,
        &stamp,
        None,
        StampPolicy::FormalContentOnly,
        MAX_CAPTURE_RECORD_BYTES,
        false,
    )?;
    // 半行可能是提交前已开始的记录，不能用于建立基线或声称追加已结束。
    if !captured.complete || captured.watermark.session_meta_id != thread_id {
        return Err(());
    }
    Ok(captured)
}

/// NQ 定位器专用：从**绑定路径**按冻结水位读追加段，不按 thread_id 重解析索引。
#[cfg(windows)]
pub(crate) fn read_exact_formal_append_at(
    path: &std::path::Path,
    baseline: &FormalWatermark,
) -> Result<ExactFormalSnapshot, ()> {
    #[cfg(all(windows, test))]
    crate::remote::codex_native_queue_identity::note_opened_file(path);
    // NQ 正式水位：沿用 P1-4 之前的契约，不引入 UIA 短凭据的卷/形态门。
    read_complete_thread_capture(
        path,
        &baseline.session_meta_id,
        Some(baseline),
        StampPolicy::FormalContentOnly,
    )
}

/// NQ 定位器专用：只读绑定路径的文件戳（`GetFileInformationByHandle`）。
#[cfg(windows)]
pub(crate) fn formal_watermark_stamp_at(path: &std::path::Path) -> Option<FormalFileStamp> {
    #[cfg(all(windows, test))]
    crate::remote::codex_native_queue_identity::note_opened_file(path);
    let file = std::fs::File::open(path).ok()?;
    let stamp = file_stamp(&file).ok()?;
    if stamp.identity.0 == 0 || stamp.identity.1 == 0 || stamp.created == 0 {
        return None;
    }
    Some(FormalFileStamp {
        file_identity: stamp.identity,
        file_created: stamp.created,
        file_len: stamp.len,
        modified_time: stamp.modified,
    })
}

/// 跨重启按持久化水位复核。返回的 exact_users 仅含新增完整记录。
#[cfg(windows)]
pub(crate) fn read_exact_formal_append(
    baseline: &FormalWatermark,
) -> Result<ExactFormalSnapshot, ()> {
    read_thread_capture(&baseline.session_meta_id, Some(baseline))
}

#[cfg(windows)]
fn read_thread_capture(
    thread_id: &str,
    baseline: Option<&FormalWatermark>,
) -> Result<ExactFormalSnapshot, ()> {
    let path = thread_rollout_path(thread_id)?;
    // UIA watcher 入口（`RolloutFileWatcher` / W4）：短戳必须过严格形态门。
    let captured =
        read_complete_thread_capture(&path, thread_id, baseline, StampPolicy::UiaShortStamp)?;
    if thread_rollout_path(thread_id)? != path {
        return Err(());
    }
    Ok(captured)
}

#[cfg(any(windows, test))]
fn read_complete_thread_capture(
    path: &std::path::Path,
    thread_id: &str,
    baseline: Option<&FormalWatermark>,
    policy: StampPolicy,
) -> Result<ExactFormalSnapshot, ()> {
    let captured = capture_rollout_with(path, baseline, policy)?;
    // 半行可能是提交前已开始的记录，不能用于建立基线或声称追加已结束。
    if !captured.complete || captured.watermark.session_meta_id != thread_id {
        return Err(());
    }
    Ok(captured)
}

/// 用显式夹具路径复用生产快照核验，不查询 Codex 索引或用户目录。
///
/// `native-queue-e2e` 回环宿主（非 `cfg(test)`）也必须复用同一快照核，
/// 只把「rollout 路径来源」换成显式夹具，不允许复制一份解析逻辑。
///
/// 夹具走 [`StampPolicy::UiaShortStamp`]：UIA 内联测试用它产出可短复核的戳；
/// NQ 测试只消费 `.watermark`（短戳资格不影响水位语义）。真实 NQ 生产读链
/// 不经过本入口（见 `read_exact_formal_snapshot_at/_from_file`）。
#[cfg(any(test, all(windows, feature = "native-queue-e2e")))]
pub(crate) fn read_exact_formal_fixture(
    path: &std::path::Path,
    thread_id: &str,
    baseline: Option<&FormalWatermark>,
) -> Result<ExactFormalSnapshot, ()> {
    read_complete_thread_capture(path, thread_id, baseline, StampPolicy::UiaShortStamp)
}

// ============================================================
// 原生队列：只读正式历史追加段事件归类（契约 §2.4）
//
// 与既有 `read_exact_formal_append` 的区别：旧函数只回答「追加段里有哪些
// 精确匹配的用户记录」，失败一律 `Err(())`；本组纯解析核把追加段逐条归为
// 用户消息 / 中止标记 / 正式助手回复 / 回合开始 / 回合完成 / 损坏记录，并把
// 「文件换代 / 前缀改写 / 尾部半行」区分成显式错误，供 T2 只读升级做
// 「保持 / observed / replied / unknown」四向判定。
//
// 只记录「记录结束位置」与纯文本摘要，不保留正文；非纯文本/空文本用户记录
// 仍计一条（`digest = None`），绝不与纯文本载荷误配。
// ============================================================

/// 追加段读取的显式失败原因（契约 §2.4）。
///
/// * [`GenerationChanged`](Self::GenerationChanged)：文件身份/创建代际变化、
///   长度回退或读不到——必须转 `unknown`，绝不当成「无新增」；
/// * [`PrefixMismatch`](Self::PrefixMismatch)：冻结前缀的记录数/SHA-256/首行
///   `session_meta.id` 不符，或出现重复 `session_meta`——必须转 `unknown`。
///
/// 末尾未以换行结束的半行（正在写入）不是读取失败：[`FormalTurnAppend`] 仍返回
/// 同一次已验证读取的完整前缀与已读字节，由调用方先复核既有观察锚再决定维持
/// 当前阶段（见 [`FormalTurnAppend::tail_incomplete`]）。
#[cfg(any(windows, target_os = "macos", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FormalAppendError {
    GenerationChanged,
    PrefixMismatch,
}

/// 追加段中一条已归类事件（位置 = 该记录含换行符后的字节结束位置）。
#[cfg(any(windows, target_os = "macos", test))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FormalTurnEvent {
    /// `response_item` + `message` + `role="user"`，且不是中止墓碑。
    /// `digest` 仅对纯文本正文计算；非纯文本/空文本为 `None`（仍算一条用户消息）。
    UserMessage {
        record_end: u64,
        digest: Option<[u8; 32]>,
    },
    /// 中止墓碑：`role="user"` 且正文以 `CODEX_TURN_ABORTED_MARKER` 开头，
    /// 或 `event_msg` 类型属于 `turn_aborted` / `task_failed` / `task_interrupted`。
    AbortedMarker { record_end: u64 },
    /// 正式助手回复：`role="assistant"`、非 commentary、正文 trim 非空。
    FormalAssistantReply { record_end: u64 },
    /// `event_msg` + `task_started`。
    TurnStarted {
        record_end: u64,
        turn_id: Option<String>,
    },
    /// `event_msg` + `task_complete`。
    TurnComplete {
        record_end: u64,
        turn_id: Option<String>,
    },
    /// 无法归类（损坏 JSON、缺失/未知 `role`、`response_item` 非对象 payload）：
    /// 调用方必须保守转 `unknown`。
    MalformedRecord { record_end: u64 },
}

/// 一次只读正式历史追加段的归类结果（只含冻结水位之后的新增记录）。
///
/// 事件、记录末尾偏移、前缀摘要与可证回合 ID 全部来自**同一次**已验证读取：
/// 历史冻结前缀 `[0, baseline_len)` 与追加段均按原始字节流式增量计算 SHA-256；
/// **不**把整文件或整段追加字节常驻内存，仅在已验证的完整记录边界保存：
/// 1. 调用方请求的原持久锚点摘要（`stored_user_digest`）；
/// 2. 整段恰有一条 `UserMessage` 时的唯一候选锚点与摘要（`unique_user_candidate`）。
///
/// 调用方不得再按路径二次打开文件重算摘要。
#[cfg(any(windows, target_os = "macos", test))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FormalTurnAppend {
    pub events: Vec<FormalTurnEvent>,
    /// 本次已验证读取的字节总数（含末尾半行，若存在）。
    sample_len: u64,
    /// 最后一条完整记录（含换行）之后的字节位置；末尾半行不计入。
    last_complete_end: u64,
    /// 末尾存在未以换行结束的半行（正在写入）。
    incomplete_tail: bool,
    /// 调用方传入的 `stored_user_end` 恰好落在已验证完整边界上时的 `[0, end)` SHA-256 hex。
    stored_user_digest: Option<String>,
    /// 追加段恰有一条 `UserMessage` 时的 `(record_end, prefix_sha256_hex)`；0 条或 ≥2 条为 `None`。
    unique_user_candidate: Option<(u64, String)>,
}

#[cfg(any(windows, target_os = "macos", test))]
impl FormalTurnAppend {
    /// 尾部半行：本次读取停在正在写入的记录中断处，调用方须先复核既有观察锚，
    /// 通过后维持当前阶段。
    pub(crate) fn tail_incomplete(&self) -> bool {
        self.incomplete_tail
    }

    /// 本次已验证读取的字节总数（NQ 追加证据 DTO 的 `sample_len`）。
    pub(crate) fn sample_len(&self) -> u64 {
        self.sample_len
    }

    /// 最后一条完整记录（含换行）之后的字节位置；末尾半行不计入。
    pub(crate) fn last_complete_end(&self) -> u64 {
        self.last_complete_end
    }

    /// 调用方传入的 `stored_user_end` 恰好落在本次已验证完整记录边界时的 `[0, end)` SHA-256 hex。
    pub(crate) fn stored_user_digest(&self) -> Option<String> {
        self.stored_user_digest.clone()
    }

    /// 追加段恰有一条 `UserMessage` 时的 `(record_end, prefix_sha256_hex)`；0 条或 ≥2 条为 `None`。
    pub(crate) fn unique_user_candidate(&self) -> Option<(u64, &str)> {
        self.unique_user_candidate
            .as_ref()
            .map(|(end, digest)| (*end, digest.as_str()))
    }
}

#[cfg(any(windows, target_os = "macos", test))]
enum UniqueUserCandidateState {
    None,
    One { record_end: u64, digest: String },
    Multiple,
}

/// 读取批准线程 A 的正式 rollout 追加段并归类（生产路径；只读，零越界）。
///
/// 只解析 `baseline.session_meta_id` 对应文件；`file_identity`/`file_created`
/// 变化、长度回退或文件不可读 → [`FormalAppendError::GenerationChanged`]；
/// 冻结前缀不复核通过或出现重复 `session_meta` → [`FormalAppendError::PrefixMismatch`]。
/// 末尾半行不算失败：结果里带 [`FormalTurnAppend::tail_incomplete`]，由调用方在
/// 锚复核之后维持当前阶段。
#[cfg(windows)]
pub(crate) fn read_formal_turn_append(
    baseline: &FormalWatermark,
) -> Result<FormalTurnAppend, FormalAppendError> {
    let path = thread_rollout_path(&baseline.session_meta_id)
        .map_err(|_| FormalAppendError::GenerationChanged)?;
    let append = read_formal_turn_append_at(&path, baseline)?;
    // 与既有双句柄核验同纪律：路径二次解析不一致 = 代际不可确认。
    let resolved = thread_rollout_path(&baseline.session_meta_id)
        .map_err(|_| FormalAppendError::GenerationChanged)?;
    if resolved != path {
        return Err(FormalAppendError::GenerationChanged);
    }
    Ok(append)
}

/// 用显式夹具路径复用同一个追加段解析核（测试与 `native-queue-e2e` 回环宿主）。
#[cfg(any(test, all(windows, feature = "native-queue-e2e")))]
pub(crate) fn read_formal_turn_append_fixture(
    path: &std::path::Path,
    baseline: &FormalWatermark,
) -> Result<FormalTurnAppend, FormalAppendError> {
    read_formal_turn_append_at(path, baseline)
}

/// 追加段读取 + 双次内容复读 + 归类（生产/夹具共用）。
///
/// * 首句柄只认冻结代际（身份/创建时间/长度下界）；
/// * 读满首句柄长度后按块复读，内容变化 → 代际不可确认；
/// * 第二次打开同一路径复核身份/创建时间（**允许文件继续增长**：并发追加
///   不影响本次已读前缀），路径被替换/截短 → 代际不可确认；
/// * 解析核只归类 `baseline.file_len` 之后的完整记录；末尾半行以
///   [`FormalTurnAppend::tail_incomplete`] 标记（不丢弃同一次读取的字节）。
#[cfg(any(windows, test))]
pub(crate) fn read_formal_turn_append_at(
    path: &std::path::Path,
    baseline: &FormalWatermark,
) -> Result<FormalTurnAppend, FormalAppendError> {
    read_formal_turn_append_at_with_anchor(path, baseline, None)
}

#[cfg(any(windows, test))]
pub(crate) fn read_formal_turn_append_at_with_anchor(
    path: &std::path::Path,
    baseline: &FormalWatermark,
    stored_user_end: Option<u64>,
) -> Result<FormalTurnAppend, FormalAppendError> {
    #[cfg(all(windows, test))]
    crate::remote::codex_native_queue_identity::note_opened_file(path);
    let mut file = std::fs::File::open(path).map_err(|_| FormalAppendError::GenerationChanged)?;
    let (append, stamp) =
        read_formal_turn_append_handle_with_anchor(&mut file, baseline, stored_user_end)?;
    // 兼容旧的显式路径入口：再按路径开第二句柄确认未被替换/截短。
    let path_file = std::fs::File::open(path).map_err(|_| FormalAppendError::GenerationChanged)?;
    let latest = file_stamp(&path_file).map_err(|_| FormalAppendError::GenerationChanged)?;
    if latest.identity != stamp.identity
        || latest.created != stamp.created
        || latest.len < stamp.len
    {
        return Err(FormalAppendError::GenerationChanged);
    }
    Ok(append)
}

/// NQ 定位器专用：从**已验证句柄**读正式追加段。
///
/// 同一句柄完成身份/创建代际核验、首读、同句柄复读与读后戳复核；因
/// `BoundRolloutFile` 持无 `FILE_SHARE_DELETE` 句柄，读期间路径不可替换。
#[cfg(windows)]
pub(crate) fn read_formal_turn_append_from_file(
    file: &mut std::fs::File,
    baseline: &FormalWatermark,
) -> Result<FormalTurnAppend, FormalAppendError> {
    read_formal_turn_append_handle(file, baseline).map(|(append, _)| append)
}

/// 追加段读取的预算拒绝（R6 §7：事件数 / 单行 / 总记录上限）。
///
/// 与 [`FormalAppendError`] 分开，避免改变既有消费方的两向判定语义。预算只由
/// NQ 专用入口（[`read_formal_turn_append_from_file_limited`]）开启，既有
/// UIA/delivery 入口保持无 NQ 上限。
#[cfg(any(windows, target_os = "macos", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FormalTurnAppendLimitError {
    Append(FormalAppendError),
    /// 事件数、单行字节或完整记录总数越过 NQ 上限：整次拒绝，无部分结果。
    LimitExceeded,
}

#[cfg(any(windows, target_os = "macos", test))]
impl From<FormalAppendError> for FormalTurnAppendLimitError {
    fn from(error: FormalAppendError) -> Self {
        Self::Append(error)
    }
}

/// NQ 追加段预算（R6 §7）。
#[cfg(any(windows, target_os = "macos", test))]
#[derive(Debug, Clone, Copy)]
struct AppendBudgets {
    max_events: usize,
    max_record_bytes: usize,
    max_records: u64,
}

/// NQ 定位器专用（bounded）：从**已验证句柄**读正式追加段，并在解析循环内执行
/// 事件数预算（`max_events`）。遇第 `max_events + 1` 个事件立即 `LimitExceeded`，
/// **不**保留前 `max_events` 项假装完整。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn read_formal_turn_append_from_file_limited(
    file: &mut std::fs::File,
    baseline: &FormalWatermark,
    max_events: usize,
    stored_user_end: Option<u64>,
) -> Result<FormalTurnAppend, FormalTurnAppendLimitError> {
    read_formal_turn_append_handle_impl(
        file,
        baseline,
        Some(AppendBudgets {
            max_events,
            max_record_bytes: MAX_APPEND_RECORD_BYTES,
            max_records: MAX_APPEND_RECORD_COUNT,
        }),
        stored_user_end,
    )
    .map(|(append, _)| append)
}

/// 首读 + 同句柄复读 + 解析 + 读后复核的共用核心（返回首次句柄戳供路径复核）。
#[cfg(any(windows, test))]
fn read_formal_turn_append_handle(
    file: &mut std::fs::File,
    baseline: &FormalWatermark,
) -> Result<(FormalTurnAppend, FileStamp), FormalAppendError> {
    read_formal_turn_append_handle_with_anchor(file, baseline, None)
}

#[cfg(any(windows, test))]
fn read_formal_turn_append_handle_with_anchor(
    file: &mut std::fs::File,
    baseline: &FormalWatermark,
    stored_user_end: Option<u64>,
) -> Result<(FormalTurnAppend, FileStamp), FormalAppendError> {
    read_formal_turn_append_handle_impl(file, baseline, None, stored_user_end).map_err(|error| {
        match error {
            FormalTurnAppendLimitError::Append(error) => error,
            // 无预算入口不会触发该分支；保守归前缀不可证。
            FormalTurnAppendLimitError::LimitExceeded => FormalAppendError::PrefixMismatch,
        }
    })
}

#[cfg(any(windows, target_os = "macos", test))]
fn read_formal_turn_append_handle_impl(
    file: &mut std::fs::File,
    baseline: &FormalWatermark,
    budgets: Option<AppendBudgets>,
    stored_user_end: Option<u64>,
) -> Result<(FormalTurnAppend, FileStamp), FormalTurnAppendLimitError> {
    use sha2::{Digest, Sha256};
    use std::io::{BufReader, Read, Seek, SeekFrom};

    file.seek(SeekFrom::Start(0))
        .map_err(|_| FormalAppendError::GenerationChanged)?;
    let stamp = file_stamp(file).map_err(|_| FormalAppendError::GenerationChanged)?;
    if stamp.identity != baseline.file_identity || stamp.created != baseline.file_created {
        return Err(FormalAppendError::GenerationChanged.into());
    }
    if stamp.len < baseline.file_len || stamp.len > MAX_ROLLOUT_FILE_BYTES {
        return Err(FormalAppendError::GenerationChanged.into());
    }

    let mut reader = BufReader::with_capacity(64 * 1024, (&mut *file).take(stamp.len));
    let mut pass1_full_hasher = Sha256::new();
    let mut prefix_hasher = Sha256::new();
    let mut running_hasher = Sha256::new();
    let mut stored_user_digest: Option<String> = None;
    let mut user_candidate = UniqueUserCandidateState::None;
    let mut events = Vec::new();
    let mut end = 0u64;
    let mut total_read = 0u64;
    let mut count = 0u64;
    let mut session_meta_id: Option<String> = None;
    let mut checked_baseline = false;
    let mut incomplete_tail = false;
    let mut prefix_mismatch = false;
    let mut line_buf = Vec::new();

    loop {
        let (max_buf_bytes, reject_on_overflow) = match budgets {
            Some(budgets) if checked_baseline => (Some(budgets.max_record_bytes), true),
            Some(budgets) if count >= 1 => (Some(budgets.max_record_bytes), false),
            Some(_) => (Some(MAX_CAPTURE_RECORD_BYTES), true),
            None if count >= 1 && !checked_baseline => (Some(MAX_CAPTURE_RECORD_BYTES), false),
            None => (Some(MAX_CAPTURE_RECORD_BYTES), true),
        };
        let line = read_line_bounded(
            &mut reader,
            &mut line_buf,
            max_buf_bytes,
            reject_on_overflow,
            |chunk| {
                pass1_full_hasher.update(chunk);
                running_hasher.update(chunk);
                if !checked_baseline {
                    prefix_hasher.update(chunk);
                }
            },
        )
        .map_err(|_| FormalAppendError::GenerationChanged)?;
        if line.len == 0 {
            break;
        }
        if reject_on_overflow && line.overflowed {
            // 追加段单行（含超长末尾半行）或超长首行越限：立即拒绝，不再分配或继续读取。
            return Err(FormalTurnAppendLimitError::LimitExceeded);
        }
        total_read += line.len;
        if !line.has_newline {
            // 末尾半行：正在写入，不计入完整记录边界也不更新锚点摘要；
            // 若半行落在冻结前缀内，说明冻结水位本身不是完整记录边界 → 延后至复读后报 PrefixMismatch。
            if end >= baseline.file_len {
                incomplete_tail = true;
            } else {
                prefix_mismatch = true;
            }
            break;
        }
        end += line.len;
        let record_digest_if_needed = || sha256_hex(running_hasher.clone().finalize().into());
        if checked_baseline && stored_user_end == Some(end) && end > 0 {
            stored_user_digest = Some(record_digest_if_needed());
        }
        if !line.all_ws {
            count += 1;
            if budgets.is_some_and(|budgets| count > budgets.max_records) {
                return Err(FormalTurnAppendLimitError::LimitExceeded);
            }
            if !checked_baseline && line.overflowed {
                if end == baseline.file_len {
                    let hash: [u8; 32] = prefix_hasher.clone().finalize().into();
                    if verify_formal_prefix_digest(
                        hash,
                        count,
                        session_meta_id.as_deref(),
                        baseline,
                    )
                    .is_err()
                    {
                        prefix_mismatch = true;
                        break;
                    }
                    if stored_user_end == Some(end) && end > 0 {
                        stored_user_digest = Some(sha256_hex(hash));
                    }
                    checked_baseline = true;
                    continue;
                }
                if end > baseline.file_len {
                    prefix_mismatch = true;
                    break;
                }
                continue;
            }
            let value: serde_json::Value = match serde_json::from_slice(&line_buf) {
                Ok(value) => value,
                Err(_) => {
                    if !checked_baseline {
                        // 冻结前缀无法复核 = 前缀改写，不是「可归类的坏记录」。
                        prefix_mismatch = true;
                        break;
                    }
                    if event_budget_reached(&events, budgets) {
                        return Err(FormalTurnAppendLimitError::LimitExceeded);
                    }
                    events.push(FormalTurnEvent::MalformedRecord { record_end: end });
                    continue;
                }
            };
            let kind = value.get("type").and_then(|v| v.as_str());
            let payload = value.get("payload");
            if count == 1 {
                if kind != Some("session_meta") {
                    prefix_mismatch = true;
                    break;
                }
                session_meta_id = payload
                    .and_then(|p| p.get("id"))
                    .and_then(|v| v.as_str())
                    .filter(|id| !id.trim().is_empty())
                    .map(str::to_string);
                if session_meta_id.is_none() {
                    prefix_mismatch = true;
                    break;
                }
            } else if kind == Some("session_meta") {
                // 重复 session_meta：契约 §2.4 前缀代际不复核。
                prefix_mismatch = true;
                break;
            }
            if !checked_baseline {
                if end == baseline.file_len {
                    let hash: [u8; 32] = prefix_hasher.clone().finalize().into();
                    if verify_formal_prefix_digest(
                        hash,
                        count,
                        session_meta_id.as_deref(),
                        baseline,
                    )
                    .is_err()
                    {
                        prefix_mismatch = true;
                        break;
                    }
                    if stored_user_end == Some(end) && end > 0 {
                        stored_user_digest = Some(sha256_hex(hash));
                    }
                    checked_baseline = true;
                    continue;
                }
                if end > baseline.file_len {
                    // 冻结水位不是记录边界。
                    prefix_mismatch = true;
                    break;
                }
                continue;
            }
            if let Some(event) = classify_formal_turn_event(kind, payload, end) {
                if event_budget_reached(&events, budgets) {
                    return Err(FormalTurnAppendLimitError::LimitExceeded);
                }
                if matches!(event, FormalTurnEvent::UserMessage { .. }) {
                    user_candidate = match user_candidate {
                        UniqueUserCandidateState::None => UniqueUserCandidateState::One {
                            record_end: end,
                            digest: record_digest_if_needed(),
                        },
                        UniqueUserCandidateState::One { .. }
                        | UniqueUserCandidateState::Multiple => UniqueUserCandidateState::Multiple,
                    };
                }
                events.push(event);
            }
        } else if !checked_baseline && end == baseline.file_len {
            // 空白行不计数，但可以恰好是冻结水位的结尾。
            let hash: [u8; 32] = prefix_hasher.clone().finalize().into();
            if verify_formal_prefix_digest(hash, count, session_meta_id.as_deref(), baseline)
                .is_err()
            {
                prefix_mismatch = true;
                break;
            }
            if stored_user_end == Some(end) && end > 0 {
                stored_user_digest = Some(sha256_hex(hash));
            }
            checked_baseline = true;
        }
    }

    if prefix_mismatch {
        // 先流式排空剩余字节，确保读取期并发截断/覆写优先归类为 GenerationChanged。
        let mut drain_buf = [0u8; 64 * 1024];
        loop {
            let n = reader
                .read(&mut drain_buf)
                .map_err(|_| FormalAppendError::GenerationChanged)?;
            if n == 0 {
                break;
            }
            total_read += n as u64;
            pass1_full_hasher.update(&drain_buf[..n]);
        }
    }

    if total_read != stamp.len {
        return Err(FormalAppendError::GenerationChanged.into());
    }
    let pass1_digest: [u8; 32] = pass1_full_hasher.finalize().into();
    file.seek(SeekFrom::Start(0))
        .map_err(|_| FormalAppendError::GenerationChanged)?;
    let pass2_digest =
        stream_sha256_exact(file, stamp.len).map_err(|_| FormalAppendError::GenerationChanged)?;
    if pass2_digest != pass1_digest {
        return Err(FormalAppendError::GenerationChanged.into());
    }
    let latest = file_stamp(file).map_err(|_| FormalAppendError::GenerationChanged)?;
    if latest.identity != stamp.identity
        || latest.created != stamp.created
        || latest.len < stamp.len
    {
        return Err(FormalAppendError::GenerationChanged.into());
    }
    if prefix_mismatch || !checked_baseline {
        return Err(FormalAppendError::PrefixMismatch.into());
    }
    let unique_user_candidate = match user_candidate {
        UniqueUserCandidateState::One { record_end, digest } => Some((record_end, digest)),
        UniqueUserCandidateState::None | UniqueUserCandidateState::Multiple => None,
    };
    Ok((
        FormalTurnAppend {
            events,
            sample_len: stamp.len,
            last_complete_end: end,
            incomplete_tail,
            stored_user_digest,
            unique_user_candidate,
        },
        stamp,
    ))
}

/// 冻结前缀复核：记录数 + 前缀 SHA-256 + 首行 `session_meta.id`。
#[cfg(any(windows, target_os = "macos", test))]
fn verify_formal_prefix_digest(
    hash: [u8; 32],
    record_count: u64,
    session_meta_id: Option<&str>,
    baseline: &FormalWatermark,
) -> Result<(), FormalAppendError> {
    if record_count != baseline.record_count
        || hash != baseline.prefix_sha256
        || session_meta_id != Some(baseline.session_meta_id.as_str())
    {
        return Err(FormalAppendError::PrefixMismatch);
    }
    Ok(())
}

/// 追加段单行原始字节上限（R6 §7：2 MiB）。
#[cfg(any(windows, target_os = "macos", test))]
const MAX_APPEND_RECORD_BYTES: usize = 2 * 1024 * 1024;
/// 追加段完整记录总数上限（R6 §7：1,000,000）。
#[cfg(any(windows, target_os = "macos", test))]
const MAX_APPEND_RECORD_COUNT: u64 = 1_000_000;

/// 事件预算判定：只有启用 NQ 预算时才在 push 前拒绝第 `max_events + 1` 个事件。
#[cfg(any(windows, target_os = "macos", test))]
fn event_budget_reached(events: &[FormalTurnEvent], budgets: Option<AppendBudgets>) -> bool {
    budgets.is_some_and(|budgets| events.len() >= budgets.max_events)
}

/// 追加段单条记录归类（契约 §2.4「追加段事件归类」）。
///
/// 返回 `None` = 与本判定无关的良性记录（工具调用、推理、commentary、其他
/// `event_msg`、其他记录类别等），不参与升级；只有损坏 JSON、缺失 `type`、
/// `response_item` 非对象 payload 或未知/缺失 role 才落
/// [`FormalTurnEvent::MalformedRecord`]。
#[cfg(any(windows, target_os = "macos", test))]
fn classify_formal_turn_event(
    kind: Option<&str>,
    payload: Option<&serde_json::Value>,
    record_end: u64,
) -> Option<FormalTurnEvent> {
    let Some(kind) = kind else {
        // 缺 `type` 的记录无法证明不是用户消息。
        return Some(FormalTurnEvent::MalformedRecord { record_end });
    };
    match kind {
        "response_item" => {
            let Some(payload) = payload.filter(|p| p.is_object()) else {
                return Some(FormalTurnEvent::MalformedRecord { record_end });
            };
            match payload.get("type").and_then(|v| v.as_str()) {
                Some("message") => match payload.get("role").and_then(|v| v.as_str()) {
                    Some("user") => {
                        // 中止墓碑判定与既有解析器同口径（`message_text_of`）；
                        // 精确摘要只认纯文本形态（`exact_user_text`）。
                        let tombstone = message_text_of(payload).as_deref().is_some_and(|t| {
                            t.starts_with(crate::monitor::codex_parser::CODEX_TURN_ABORTED_MARKER)
                        });
                        if tombstone {
                            return Some(FormalTurnEvent::AbortedMarker { record_end });
                        }
                        Some(FormalTurnEvent::UserMessage {
                            record_end,
                            digest: exact_user_text(payload)
                                .filter(|t| !t.is_empty())
                                .map(|t| exact_text_hash(&t)),
                        })
                    }
                    Some("assistant") => {
                        let formal = payload.get("phase").and_then(|v| v.as_str())
                            != Some("commentary")
                            && message_text_of(payload)
                                .map(|t| !t.trim().is_empty())
                                .unwrap_or(false);
                        // commentary / 空正文助手记录不是正式回复。
                        formal.then_some(FormalTurnEvent::FormalAssistantReply { record_end })
                    }
                    // developer / system 与未知/缺失 role：
                    // 前者是良性非用户角色；后者无法证明不是第二条用户消息。
                    Some("developer" | "system") => None,
                    _ => Some(FormalTurnEvent::MalformedRecord { record_end }),
                },
                // 非 message 的 response_item（工具调用/推理等）不参与升级判定。
                _ => None,
            }
        }
        "event_msg" => {
            let payload_type = payload.and_then(|p| p.get("type")).and_then(|v| v.as_str());
            let turn_id = payload
                .and_then(|p| p.get("turn_id"))
                .and_then(|v| v.as_str())
                .map(str::to_string);
            match payload_type {
                Some("task_started") => Some(FormalTurnEvent::TurnStarted {
                    record_end,
                    turn_id,
                }),
                Some("task_complete") => Some(FormalTurnEvent::TurnComplete {
                    record_end,
                    turn_id,
                }),
                Some("turn_aborted" | "task_failed" | "task_interrupted") => {
                    Some(FormalTurnEvent::AbortedMarker { record_end })
                }
                _ => None,
            }
        }
        // 其他记录类别（turn_context / compacted 等）与本判定无关。
        _ => None,
    }
}

#[cfg(windows)]
/// 目标线程是否有**运行中**的回合（窗口之外的"忙闲"证据）。
///
/// # 返回值语义
///
/// * `Some(true)`：最后一个回合状态是 inProgress → 忙；
/// * `Some(false)`：明确已完结（completed/failed/interrupted）→ 空闲；
/// * `None`：读不到（库打不开、没有回合记录、状态无法识别）→ **未证明空闲**。
///
/// 调用方必须把 `None` 当"未证明"处理（拒），不能当"空闲"。
pub fn latest_turn_running(thread_id: &str) -> Option<bool> {
    let home = dirs::home_dir()?;
    let roots = crate::monitor::codex_thread_parser::CodexThreadRoots::from_codex_root(
        &home.join(".codex"),
    );
    // 回合状态在 history 库（thread_turns）；缺失时退到 state 库同名表。
    for db in [&roots.history_db, &roots.state_db] {
        if let Some(running) = latest_turn_running_in(db, thread_id) {
            return Some(running);
        }
    }
    None
}

fn latest_turn_running_in(db: &std::path::Path, thread_id: &str) -> Option<bool> {
    let conn = crate::monitor::sqlite::open_readonly_with_timeout(db)?;
    latest_turn_running_in_conn(&conn, thread_id)
}

fn latest_turn_running_in_conn(conn: &rusqlite::Connection, thread_id: &str) -> Option<bool> {
    let mut stmt = conn
        .prepare(
            "SELECT status FROM thread_turns WHERE thread_id = ?1              ORDER BY rollout_ordinal DESC LIMIT 1",
        )
        .ok()?;
    let status = stmt
        .query_row([thread_id], |r| r.get::<_, String>(0))
        .ok()?;
    match status.as_str() {
        "inProgress" | "in_progress" => Some(true),
        "completed" | "failed" | "interrupted" => Some(false),
        // 状态不认识的字符串：未证明（fail-closed）。
        _ => None,
    }
}

/// NQ 定位器专用忙闲判定：直接在**已验证绑定**的连接上查回合状态。
///
/// `history_conn` 必须来自 `VerifiedBoundLocator::history`：启动时未绑定即
/// `None`，绝不再传递/打开 `history_db` 路径；查不到历史表时回退 state 连接
/// （与原 `latest_turn_running_bound` 语义一致）。
#[cfg(windows)]
pub(crate) fn latest_turn_running_on_conns(
    state_conn: &rusqlite::Connection,
    history_conn: Option<&rusqlite::Connection>,
    thread_id: &str,
) -> Option<bool> {
    #[cfg(all(test, windows))]
    PARENT_BUSY_CALLS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    if let Some(history) = history_conn {
        if let Some(running) = latest_turn_running_in_conn(history, thread_id) {
            return Some(running);
        }
    }
    latest_turn_running_in_conn(state_conn, thread_id)
}

/// NQ 定位器专用忙闲判定：只查定位器绑定的 `history_db` / `state_db`。
///
/// 与 [`latest_turn_running`] 的区别：后者按 `home` 现选最新版历史库，可能在
/// 领票后被较新版替换；本入口只查绑定文件，读不到即 `None`（未证明），
/// 调用方必须按忙闲未知拒绝。旧 UIA 调用者的语义完全不变。
#[cfg(windows)]
pub(crate) fn latest_turn_running_bound(
    state_db: &std::path::Path,
    history_db: Option<&std::path::Path>,
    thread_id: &str,
) -> Option<bool> {
    #[cfg(all(windows, test))]
    crate::remote::codex_native_queue_identity::note_opened_file(state_db);
    if let Some(history_db) = history_db {
        #[cfg(all(windows, test))]
        crate::remote::codex_native_queue_identity::note_opened_file(history_db);
        if let Some(running) = latest_turn_running_in(history_db, thread_id) {
            return Some(running);
        }
    }
    latest_turn_running_in(state_db, thread_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_fixture_checks_thread_and_complete_records_for_baseline_and_append() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.jsonl");
        let prefix = format!("{}\n{}\n", meta("t1"), user("before"));
        std::fs::write(&path, &prefix).unwrap();
        let baseline = read_exact_formal_fixture(&path, "t1", None)
            .unwrap()
            .watermark;
        assert!(read_exact_formal_fixture(&path, "other", None).is_err());

        let appended = format!("{prefix}{}", user("new payload"));
        std::fs::write(&path, &appended).unwrap();
        assert!(read_exact_formal_fixture(&path, "t1", None).is_err());
        assert!(read_exact_formal_fixture(&path, "t1", Some(&baseline)).is_err());

        std::fs::write(&path, format!("{appended}\n")).unwrap();
        assert!(read_exact_formal_fixture(&path, "other", Some(&baseline)).is_err());
        let verified = read_exact_formal_fixture(&path, "t1", Some(&baseline)).unwrap();
        assert_eq!(verified.exact_users.len(), 1);
        assert_eq!(
            verified.exact_users[0].digest,
            Some(exact_text_hash("new payload"))
        );
    }

    #[test]
    fn complete_record_watermark_never_counts_an_unterminated_record() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.jsonl");
        let prefix = format!("{}\n{}\n", meta("t1"), user("复制"));
        std::fs::write(&path, format!("{prefix}{}", user("not-yet-complete"))).unwrap();
        let captured = capture_rollout(&path, None).unwrap();
        assert!(!captured.complete);
        assert_eq!(captured.watermark.file_len, prefix.len() as u64);
        assert_eq!(captured.watermark.record_count, 2);
        assert_eq!(captured.exact_users.len(), 1);
        assert_eq!(
            captured.exact_users[0].digest,
            Some(exact_text_hash("复制"))
        );
    }

    #[test]
    fn exact_append_reopens_without_accepting_rewrites_or_rotation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.jsonl");
        let prefix = format!("{}\n{}\n", meta("t1"), user("before"));
        std::fs::write(&path, &prefix).unwrap();
        let baseline = capture_rollout(&path, None).unwrap().watermark;
        let baseline: FormalWatermark =
            serde_json::from_slice(&serde_json::to_vec(&baseline).unwrap()).unwrap();
        let body = "**复制**，!\n第二行";
        let json = serde_json::json!({"type":"response_item", "payload": {
            "type":"message", "role":"user", "content": body
        }});
        let appended = format!("{prefix}{json}\n{}\n", assistant("later answer"));
        std::fs::write(&path, &appended).unwrap();
        let found = capture_rollout(&path, Some(&baseline)).unwrap();
        assert_eq!(found.exact_users.len(), 1);
        assert_eq!(found.exact_users[0].digest, Some(exact_text_hash(body)));
        assert_ne!(
            found.exact_users[0].digest,
            Some(exact_text_hash("复制，! 第二行"))
        );
        std::fs::write(&path, appended.replace("before", "change")).unwrap();
        assert!(capture_rollout(&path, Some(&baseline)).is_err());
        std::fs::write(&path, format!("{}\n", meta("t1"))).unwrap();
        assert!(capture_rollout(&path, Some(&baseline)).is_err());
        std::fs::rename(&path, dir.path().join("old.jsonl")).unwrap();
        std::fs::write(&path, appended).unwrap();
        assert!(capture_rollout(&path, Some(&baseline)).is_err());
    }

    /// 写一个临时 rollout 文件并返回路径。
    fn write_rollout(dir: &std::path::Path, name: &str, lines: &[&str]) -> String {
        let p = dir.join(name);
        std::fs::write(&p, lines.join("\n") + "\n").unwrap();
        p.to_string_lossy().to_string()
    }

    fn meta(id: &str) -> String {
        format!(r#"{{"type":"session_meta","payload":{{"id":"{id}","cwd":"/w"}}}}"#)
    }

    fn user(text: &str) -> String {
        format!(
            r#"{{"type":"response_item","payload":{{"type":"message","role":"user","content":[{{"type":"input_text","text":"{text}"}}]}}}}"#
        )
    }

    fn assistant(text: &str) -> String {
        format!(
            r#"{{"type":"response_item","payload":{{"type":"message","role":"assistant","content":[{{"type":"text","text":"{text}"}}]}}}}"#
        )
    }

    /// 正文取值支持字符串形态与数组形态。
    #[test]
    fn message_text_supports_both_content_shapes() {
        let as_str: serde_json::Value = serde_json::json!({"content": "纯字符串正文"});
        assert_eq!(message_text_of(&as_str).as_deref(), Some("纯字符串正文"));
        let as_arr: serde_json::Value = serde_json::json!({
            "content": [{"type":"input_text","text":"一"},{"type":"input_text","text":"二"}]
        });
        assert_eq!(message_text_of(&as_arr).as_deref(), Some("一二"));
        let empty: serde_json::Value = serde_json::json!({"content": []});
        assert!(message_text_of(&empty).is_none());
    }

    fn wait_for_distinct_timestamp_tick() {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }

    /// 未变化正例：同一次精确读返回的戳可复核，正常追加后的新读也签发新戳。
    #[cfg(windows)]
    #[test]
    fn exact_read_returns_verified_stamp_for_unchanged_and_appended_history() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.jsonl");
        let before = format!("{}\n{}\n", meta("t1"), user("before"));
        std::fs::write(&path, &before).unwrap();

        let first = capture_rollout_with(&path, None, StampPolicy::UiaShortStamp).unwrap();
        assert_eq!(first.stamp.thread_id(), "t1");
        assert_eq!(first.stamp.watermark(), &first.watermark);
        assert_eq!(first.stamp.path(), Some(path.as_path()));
        assert!(first.stamp.matches_watermark(&first.watermark));
        assert!(verified_history_stamp_holds_at_path(&first.stamp, &path));
        // 旧式另取戳与同读戳的旧式投影一致：未变化正例不因新增 ChangeTime 误拒。
        assert_eq!(
            formal_watermark_stamp_at(&path),
            Some(first.stamp.formal_file_stamp())
        );

        // 精确追加复核（baseline 之后无新增）直接返回同一次读取的戳。
        let unchanged = read_exact_formal_fixture(&path, "t1", Some(&first.watermark)).unwrap();
        assert_eq!(unchanged.watermark, first.watermark);
        assert!(verified_history_stamp_holds_at_path(
            &unchanged.stamp,
            &path
        ));

        // 正常追加：新一次读返回绑定新水位的戳，且对追加后的文件成立。
        wait_for_distinct_timestamp_tick();
        let grown = format!("{before}{}\n", user("new payload"));
        std::fs::write(&path, &grown).unwrap();
        let appended = read_exact_formal_fixture(&path, "t1", Some(&first.watermark)).unwrap();
        assert!(!appended.stamp.matches_watermark(&first.watermark));
        assert!(appended.stamp.matches_watermark(&appended.watermark));
        assert!(verified_history_stamp_holds_at_path(&appended.stamp, &path));
    }

    /// 精确校验之后、旧逻辑另取基线戳之前发生同长改写（mtime 变）：
    /// 同读凭据必须识别；按同读投影比对旧式另取戳也必须不等。
    #[cfg(windows)]
    #[test]
    fn same_length_rewrite_with_changed_mtime_is_detected_by_the_read_stamp() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.jsonl");
        let before = format!("{}\n{}\n", meta("t1"), user("AAAA"));
        std::fs::write(&path, &before).unwrap();
        let captured = capture_rollout_with(&path, None, StampPolicy::UiaShortStamp).unwrap();
        let old_before = formal_watermark_stamp_at(&path).unwrap();

        wait_for_distinct_timestamp_tick();
        let after = format!("{}\n{}\n", meta("t1"), user("BBBB"));
        assert_eq!(after.len(), before.len(), "fixture must keep byte length");
        std::fs::write(&path, &after).unwrap();

        // 同读凭据：识别同路径/同 ID/同创建代际/同长度下的正文改写。
        assert!(!verified_history_stamp_holds_at_path(
            &captured.stamp,
            &path
        ));
        // 旧式另取戳（此时文件已是改写后状态）与同读投影不等 → 若拿它当基线
        // 再互比，会被新同读凭据拒绝；但它仍满足旧水位长度/ID 核对，说明旧裂缝
        // 确实存在（旧逻辑会把改写后的文件认成“基线”）。
        let old_after = formal_watermark_stamp_at(&path).unwrap();
        assert_ne!(old_after, old_before);
        assert_ne!(old_after, captured.stamp.formal_file_stamp());
        assert!(old_after.matches_watermark(&captured.watermark));
        // 正文已变：按旧水位精确追加复核必须失败。
        assert!(
            capture_rollout_with(&path, Some(&captured.watermark), StampPolicy::UiaShortStamp)
                .is_err()
        );
    }

    /// LastWrite 复原但 ChangeTime 可区分：旧式戳完全看不出同长改写，
    /// 只有同读凭据里的 ChangeTime 能识别。
    #[cfg(windows)]
    #[test]
    fn restored_last_write_is_only_detected_by_change_time() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.jsonl");
        let before = format!("{}\n{}\n", meta("t1"), user("AAAA"));
        std::fs::write(&path, &before).unwrap();
        let captured = capture_rollout_with(&path, None, StampPolicy::UiaShortStamp).unwrap();
        let original_modified = std::fs::metadata(&path).unwrap().modified().unwrap();

        wait_for_distinct_timestamp_tick();
        let after = format!("{}\n{}\n", meta("t1"), user("BBBB"));
        std::fs::write(&path, &after).unwrap();
        // 复原 LastWrite：长度 + 文件 ID + 创建代际 + LastWrite 全部与精确读时相同。
        let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.set_times(std::fs::FileTimes::new().set_modified(original_modified))
            .unwrap();
        drop(file);

        let old_after = formal_watermark_stamp_at(&path).unwrap();
        assert_eq!(
            old_after,
            captured.stamp.formal_file_stamp(),
            "旧式戳被 LastWrite 复原点，不能作为短凭据"
        );
        // ChangeTime 仍是新的：同读凭据识别。
        let current = {
            let file = std::fs::File::open(&path).unwrap();
            file_stamp(&file).unwrap()
        };
        assert_ne!(current.change, captured.stamp.change_time());
        assert!(!verified_history_stamp_holds_at_path(
            &captured.stamp,
            &path
        ));
        assert!(
            capture_rollout_with(&path, Some(&captured.watermark), StampPolicy::UiaShortStamp)
                .is_err()
        );
    }

    /// 截短、换代、映射改指：同读凭据都必须拒绝。
    #[cfg(windows)]
    #[test]
    fn truncation_generation_rotation_and_mapping_redirect_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.jsonl");
        let body = format!("{}\n{}\n", meta("t1"), user("before"));
        std::fs::write(&path, &body).unwrap();
        let captured = capture_rollout_with(&path, None, StampPolicy::UiaShortStamp).unwrap();

        // 截短：同路径/同 ID/同创建代际，长度回退。
        wait_for_distinct_timestamp_tick();
        std::fs::write(&path, format!("{}\n", meta("t1"))).unwrap();
        assert!(!verified_history_stamp_holds_at_path(
            &captured.stamp,
            &path
        ));
        assert!(
            capture_rollout_with(&path, Some(&captured.watermark), StampPolicy::UiaShortStamp)
                .is_err()
        );

        // 换代：原文件移走，同路径换成新文件（新标识/新创建代际）。
        wait_for_distinct_timestamp_tick();
        std::fs::write(&path, &body).unwrap();
        let moved = dir.path().join("moved.jsonl");
        std::fs::rename(&path, &moved).unwrap();
        std::fs::write(&path, &body).unwrap();
        assert!(!verified_history_stamp_holds_at_path(
            &captured.stamp,
            &path
        ));
        assert!(
            capture_rollout_with(&path, Some(&captured.watermark), StampPolicy::UiaShortStamp)
                .is_err()
        );

        // 映射改指：原文件还活着并被索引改指到另一路径；旧式戳只看元数据，
        // 在改指后的路径上仍能取到同一文件，同读凭据因绑定原路径而拒绝。
        let fresh = capture_rollout_with(&moved, None, StampPolicy::UiaShortStamp).unwrap();
        assert!(verified_history_stamp_holds_at_path(&fresh.stamp, &moved));
        assert_eq!(
            formal_watermark_stamp_at(&moved),
            Some(fresh.stamp.formal_file_stamp())
        );
        assert!(!verified_history_stamp_holds_at_path(
            &captured.stamp,
            &moved
        ));
    }

    /// 索引映射点查：无等待只读解析线程 → 路径；映射改指/线程消失即闭门。
    #[cfg(windows)]
    #[test]
    fn unavailable_metadata_or_change_signal_closes_the_door() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.jsonl");
        std::fs::write(&path, format!("{}\n{}\n", meta("t1"), user("before"))).unwrap();
        let captured = capture_rollout_with(&path, None, StampPolicy::UiaShortStamp).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert!(!verified_history_stamp_holds_at_path(
            &captured.stamp,
            &path
        ));
        assert!(capture_rollout_with(&path, None, StampPolicy::UiaShortStamp).is_err());

        // 合成替身（单独记账）：长度/ID/创建代际齐全但无 ChangeTime =
        // 当前形态无法证明同长未改写，精确读必须闭门。
        let no_change_signal = FileStamp {
            identity: (1, 1),
            created: 1,
            len: 1,
            modified: 1,
            change: 0,
        };
        assert!(has_usable_change_signal(&no_change_signal).is_err());
    }

    /// 真实临时文件上的形态接线不变量：精确读能否签发短凭据，必须与
    /// `exact_history_file_form` 对同一卷的判定完全一致。
    ///
    /// * 受支持卷（本仓开发机为本地固定 NTFS）：精确读成功，戳内形态与判定一致，
    ///   短复核成立；
    /// * 不支持卷（ReFS / 网络 / FAT32 等）：精确读**必须**闭门、零签发。
    ///
    /// 这样测试既不会在非 NTFS 开发机上假绿，也不会把“测试卷行为”外推成
    /// “所有 rollout 卷都可信”。
    #[cfg(windows)]
    #[test]
    fn real_temp_file_form_matches_stamp_capability() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.jsonl");
        std::fs::write(&path, format!("{}\n{}\n", meta("t1"), user("before"))).unwrap();
        match exact_history_file_form(&path) {
            Ok(form) => {
                assert!(
                    form.code().starts_with("local_fixed_") || form.code() == "unix_change_time"
                );
                let captured =
                    capture_rollout_with(&path, None, StampPolicy::UiaShortStamp).unwrap();
                assert_eq!(captured.stamp.file_form, form);
                assert!(verified_history_stamp_holds_at_path(&captured.stamp, &path));
            }
            Err(reason) => {
                assert!(reason.code().starts_with("history_form_"));
                assert!(
                    capture_rollout_with(&path, None, StampPolicy::UiaShortStamp).is_err(),
                    "unsupported volume must not sign a short stamp: {reason:?}"
                );
            }
        }
    }

    /// 不支持形态反例（合成卷事实，不依赖本机是否真有网络盘/FAT32 卷）：
    /// 网络卷、可移动、未知驱动类型、FAT32/exFAT、卷序列号不一致、ChangeTime
    /// 缺失都必须闭门，且各有明确原因码。
    #[cfg(windows)]
    #[test]
    fn unsupported_history_file_forms_are_refused_with_explicit_reason() {
        let volume = |filesystem: Option<&'static str>,
                      drive_type: Option<u32>,
                      volume_serial: Option<u32>,
                      change_time: Option<u64>| HistoryVolumeFacts {
            filesystem_name: filesystem,
            drive_type,
            volume_serial,
            file_volume_serial: 7,
            change_time,
        };
        // 正例先立：本地固定 NTFS + 序列号一致 + ChangeTime 可用 → 受支持。
        assert_eq!(
            classify_history_file_form(volume(
                Some("ntfs"),
                Some(WIN_DRIVE_FIXED),
                Some(7),
                Some(9)
            )),
            Ok(HistoryFileForm::LocalFixedNtfs)
        );
        for (name, facts, expected) in [
            (
                "remote volume",
                volume(Some("NTFS"), Some(WIN_DRIVE_REMOTE), Some(7), Some(9)),
                HistoryFileFormRefusal::VolumeNotFixedLocal,
            ),
            (
                "removable volume",
                volume(Some("NTFS"), Some(2), Some(7), Some(9)),
                HistoryFileFormRefusal::VolumeNotFixedLocal,
            ),
            (
                "unknown drive type",
                volume(Some("NTFS"), None, Some(7), Some(9)),
                HistoryFileFormRefusal::VolumeNotFixedLocal,
            ),
            (
                "fat32 filesystem",
                volume(Some("FAT32"), Some(WIN_DRIVE_FIXED), Some(7), Some(9)),
                HistoryFileFormRefusal::FilesystemUnsupported,
            ),
            (
                "exfat filesystem",
                volume(Some("exFAT"), Some(WIN_DRIVE_FIXED), Some(7), Some(9)),
                HistoryFileFormRefusal::FilesystemUnsupported,
            ),
            (
                "metadata missing",
                volume(None, Some(WIN_DRIVE_FIXED), None, Some(9)),
                HistoryFileFormRefusal::MetadataUnavailable,
            ),
            (
                "volume serial mismatch",
                volume(Some("NTFS"), Some(WIN_DRIVE_FIXED), Some(8), Some(9)),
                HistoryFileFormRefusal::VolumeIdentityMismatch,
            ),
            (
                "change time missing",
                volume(Some("NTFS"), Some(WIN_DRIVE_FIXED), Some(7), Some(0)),
                HistoryFileFormRefusal::ChangeSignalUnavailable,
            ),
        ] {
            assert_eq!(
                classify_history_file_form(facts),
                Err(expected),
                "case: {name}"
            );
            assert!(expected.code().starts_with("history_form_"));
        }
    }

    /// 端到端形态反例（真实临时文件 + 合成形态事实）：即使元数据逐项全等，
    /// 只要当前形态不是签发时的受支持形态（如卷变成网络卷/FAT32 被判不支持），
    /// 短复核也必须拒绝。合成部分只是注入形态判定，不伪造文件内容。
    #[cfg(windows)]
    #[test]
    fn metadata_identical_but_unsupported_form_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.jsonl");
        std::fs::write(&path, format!("{}\n{}\n", meta("t1"), user("before"))).unwrap();
        let Ok(captured) = capture_rollout_with(&path, None, StampPolicy::UiaShortStamp) else {
            // 非受支持开发卷：本用例不适用，形态闭门已由上一用例覆盖。
            return;
        };
        let current = {
            let file = std::fs::File::open(&path).unwrap();
            file_stamp(&file).unwrap()
        };
        // 真实文件、元数据完全一致 → 受支持形态下成立。
        assert!(verified_history_stamp_holds_with_form(
            &captured.stamp,
            current.clone(),
            Some(captured.stamp.file_form)
        ));
        // 同一真实文件，形态判定变成不支持（None = 未证明受支持）→ 必须拒绝。
        assert!(!verified_history_stamp_holds_with_form(
            &captured.stamp,
            current,
            None
        ));
    }

    // ============================================================
    // P1-4 P2：UIA 短戳资格与 NQ 精确正文读取分离的回归
    //
    // 复审指出的缺口：文件形态门原本落在共用读核里，会连带收紧 NQ 的正式
    // 水位/正文读取。以下用例锁定分离后的两端语义。
    // ============================================================

    /// NQ 语义不受 UIA 形态门影响：
    ///
    /// * `capture_rollout`（两参，`FormalContentOnly`）与 UIA 严格读在**受支持
    ///   卷**上产出完全相同的水位/正文，说明分离没有改变正常路径；
    /// * 卷形态不可证明时（合成替身：把 `history_file_form` 的判定注入为失败），
    ///   UIA 严格读闭门，而 `FormalContentOnly` 仍然成功——NQ 的「代际 + 双读 +
    ///   冻结前缀」契约不依赖 ChangeTime 或卷类型。
    #[cfg(windows)]
    #[test]
    fn formal_content_only_reads_are_not_gated_by_uia_file_form() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.jsonl");
        std::fs::write(&path, format!("{}\n{}\n", meta("t1"), user("before"))).unwrap();

        // 受支持卷：两条策略结果一致（水位、正文、完整标记）。
        let strict = capture_rollout_with(&path, None, StampPolicy::UiaShortStamp).unwrap();
        let content = capture_rollout(&path, None).unwrap();
        assert_eq!(strict.watermark, content.watermark);
        assert_eq!(strict.exact_users, content.exact_users);
        // 资格标记是唯一区别：NQ 戳不可当短凭据。
        assert!(strict.stamp.is_short_usable());
        assert!(!content.stamp.is_short_usable());

        // 追加读取：NQ 的冻结前缀核对同样不受形态门影响。
        wait_for_distinct_timestamp_tick();
        let grown = format!(
            "{}\n{}\n{}\n",
            meta("t1"),
            user("before"),
            user("new payload")
        );
        std::fs::write(&path, &grown).unwrap();
        let appended = capture_rollout(&path, Some(&content.watermark)).unwrap();
        assert_eq!(appended.exact_users.len(), 1);
        assert_eq!(
            appended.exact_users[0].digest,
            Some(exact_text_hash("new payload"))
        );
        assert!(!appended.stamp.is_short_usable());
    }

    /// NQ 签发的戳即使元数据全等，也不能通过 W4 短复核。
    ///
    /// 这是分离方案的安全端：`FormalContentOnly` 会产出携带真实元数据的戳
    /// （NQ 自己需要水位与正文事实），但 `is_short_usable() == false` 使所有
    /// 短许可入口恒 false——长度 + 文件 ID 不会因为走 NQ 路径就被当成短凭据。
    #[cfg(windows)]
    #[test]
    fn nq_content_stamp_is_never_usable_as_a_w4_short_stamp() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.jsonl");
        std::fs::write(&path, format!("{}\n{}\n", meta("t1"), user("before"))).unwrap();
        let content = capture_rollout(&path, None).unwrap();
        let current = {
            let file = std::fs::File::open(&path).unwrap();
            file_stamp(&file).unwrap()
        };
        // 元数据完全一致、形态也确实受支持：仍然拒绝，因为戳的资格是 false。
        assert!(!verified_history_stamp_holds_with_form(
            &content.stamp,
            current.clone(),
            Some(content.stamp.file_form)
        ));
        // 若按路径复核（潜台词：路径存在且元数据全等），同样 false。
        assert!(!verified_history_stamp_holds_at_path(&content.stamp, &path));

        // 对照：同一文件的严格读签发的戳可以过（证明不是路径/元数据问题）。
        if let Ok(strict) = capture_rollout_with(&path, None, StampPolicy::UiaShortStamp) {
            assert!(strict.stamp.is_short_usable());
            assert!(verified_history_stamp_holds_with_form(
                &strict.stamp,
                current,
                Some(strict.stamp.file_form)
            ));
        }
    }

    /// NQ 的钉句柄读取（`read_exact_formal_snapshot_from_file`）同样保持既有
    /// 语义：不因体积/形态门而额外拒绝，且签发的戳不带 W4 短资格。
    #[cfg(windows)]
    #[test]
    fn nq_pinned_handle_read_keeps_legacy_semantics_and_no_short_stamp() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.jsonl");
        std::fs::write(&path, format!("{}\n{}\n", meta("t1"), user("before"))).unwrap();
        let expected_id = {
            let file = std::fs::File::open(&path).unwrap();
            let stamp = file_stamp(&file).unwrap();
            (u64::from(stamp.identity.0), stamp.identity.1)
        };
        let mut file = std::fs::File::open(&path).unwrap();
        let snapshot = read_exact_formal_snapshot_from_file(&mut file, expected_id, "t1").unwrap();
        assert_eq!(snapshot.watermark.session_meta_id, "t1");
        assert!(!snapshot.stamp.is_short_usable());
        // 短复核仍拒绝（内容戳不是短凭据）。
        assert!(!verified_history_stamp_holds_at_path(
            &snapshot.stamp,
            &path
        ));
    }

    /// NQ 的绑定路径读取（`_at` 入口，含追加段）同样不受 UIA 形态门约束，
    /// 且签发的戳一律不可当短凭据；冻结前缀与新增记录的既有语义不变。
    #[cfg(windows)]
    #[test]
    fn nq_bound_path_reads_keep_legacy_semantics_and_no_short_stamp() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.jsonl");
        std::fs::write(&path, format!("{}\n{}\n", meta("t1"), user("before"))).unwrap();

        let snapshot = read_exact_formal_snapshot_at(&path, "t1").unwrap();
        assert!(!snapshot.stamp.is_short_usable());
        assert_eq!(snapshot.watermark.record_count, 2);

        wait_for_distinct_timestamp_tick();
        let grown = format!(
            "{}\n{}\n{}\n",
            meta("t1"),
            user("before"),
            user("new payload")
        );
        std::fs::write(&path, &grown).unwrap();
        let appended = read_exact_formal_append_at(&path, &snapshot.watermark).unwrap();
        assert_eq!(appended.exact_users.len(), 1);
        assert_eq!(
            appended.exact_users[0].digest,
            Some(exact_text_hash("new payload"))
        );
        assert!(!appended.stamp.is_short_usable());
        assert_eq!(appended.watermark.record_count, 3);
    }

    #[cfg(windows)]
    #[test]
    fn append_allows_oversized_historical_line_in_frozen_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.jsonl");
        let big_text = "x".repeat(MAX_APPEND_RECORD_BYTES + 4096);
        let prefix = format!("{}\n{}\n", meta("t1"), user(&big_text));
        std::fs::write(&path, &prefix).unwrap();
        let expected_id = {
            let file = std::fs::File::open(&path).unwrap();
            let stamp = file_stamp(&file).unwrap();
            (u64::from(stamp.identity.0), stamp.identity.1)
        };
        let mut file = std::fs::File::open(&path).unwrap();
        let snapshot = read_exact_formal_snapshot_from_file(&mut file, expected_id, "t1").unwrap();

        let appended = format!(
            "{prefix}{}\n{}\n{}\n{}\n",
            r#"{"type":"event_msg","payload":{"type":"task_started","turn_id":"turn-1"}}"#,
            user("测试发送"),
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","phase":"final_answer","content":[{"type":"output_text","text":"收到，发送正常。"}]}}"#,
            r#"{"type":"event_msg","payload":{"type":"task_complete","turn_id":"turn-1"}}"#
        );
        std::fs::write(&path, &appended).unwrap();
        let mut file = std::fs::File::open(&path).unwrap();
        let result =
            read_formal_turn_append_from_file_limited(&mut file, &snapshot.watermark, 64, None)
                .expect("冻结前缀中的历史超长行不应阻塞追加段对账");
        assert_eq!(result.events.len(), 4);
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn streaming_capture_rollout_handle_matches_full_sha256() {
        use sha2::{Digest, Sha256};

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rollout.jsonl");
        let content = format!(
            "{}\n{}\n{}\n{}\n",
            meta("t-stream-1"),
            user("hello streaming"),
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"ok"}]}}"#,
            user("second turn")
        );
        std::fs::write(&path, &content).unwrap();

        let mut file = std::fs::File::open(&path).unwrap();
        let stamp = file_stamp(&file).unwrap();
        let captured =
            capture_rollout_handle(&mut file, &stamp, None, StampPolicy::FormalContentOnly)
                .expect("streaming capture should succeed");

        let expected_hash: [u8; 32] = Sha256::digest(content.as_bytes()).into();
        assert!(captured.complete);
        assert_eq!(captured.watermark.file_len, content.len() as u64);
        assert_eq!(captured.watermark.record_count, 4);
        assert_eq!(captured.watermark.session_meta_id, "t-stream-1");
        assert_eq!(captured.watermark.prefix_sha256, expected_hash);
        assert_eq!(captured.exact_users.len(), 2);
        assert_eq!(
            captured.exact_users[0].digest,
            Some(exact_text_hash("hello streaming"))
        );
        assert_eq!(
            captured.exact_users[1].digest,
            Some(exact_text_hash("second turn"))
        );

        // 追加半行时，complete 应为 false，但 watermark.prefix_sha256 仍覆盖完整前缀 [0, file_len)。
        let with_tail = format!("{content}{{\"type\":\"event_msg\"");
        std::fs::write(&path, &with_tail).unwrap();
        let mut file_tail = std::fs::File::open(&path).unwrap();
        let stamp_tail = file_stamp(&file_tail).unwrap();
        let captured_tail = capture_rollout_handle(
            &mut file_tail,
            &stamp_tail,
            Some(&captured.watermark),
            StampPolicy::FormalContentOnly,
        )
        .expect("streaming capture with trailing partial line should succeed");
        assert!(!captured_tail.complete);
        assert_eq!(captured_tail.watermark.file_len, content.len() as u64);
        assert_eq!(captured_tail.watermark.prefix_sha256, expected_hash);
        assert!(captured_tail.exact_users.is_empty());
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn streaming_formal_turn_append_matches_full_sha256_and_rejects_tamper() {
        use sha2::{Digest, Sha256};

        let hex_digest = |slice: &[u8]| -> String {
            Sha256::digest(slice)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect()
        };

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("append.jsonl");
        let prefix = format!("{}\n{}\n", meta("t-append-1"), user("baseline user"));
        std::fs::write(&path, &prefix).unwrap();

        let expected_id = {
            let file = std::fs::File::open(&path).unwrap();
            let stamp = file_stamp(&file).unwrap();
            (u64::from(stamp.identity.0), stamp.identity.1)
        };
        let mut file = std::fs::File::open(&path).unwrap();
        let snapshot =
            read_exact_formal_snapshot_from_file(&mut file, expected_id, "t-append-1").unwrap();

        let ev1 = format!(
            "{}\n",
            r#"{"type":"event_msg","payload":{"type":"task_started","turn_id":"turn-a"}}"#
        );
        let ev2 = format!("{}\n", user("follow-up"));
        let ev3 = format!(
            "{}\n",
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","phase":"final_answer","content":[{"type":"output_text","text":"done"}]}}"#
        );
        let full = format!("{prefix}{ev1}{ev2}{ev3}");
        std::fs::write(&path, &full).unwrap();

        let end1 = (prefix.len() + ev1.len()) as u64;
        let end2 = (prefix.len() + ev1.len() + ev2.len()) as u64;

        // 1. stored_user_end = 基线边界
        let mut file = std::fs::File::open(&path).unwrap();
        let append_base = read_formal_turn_append_from_file_limited(
            &mut file,
            &snapshot.watermark,
            64,
            Some(prefix.len() as u64),
        )
        .expect("streaming append should succeed");
        assert!(!append_base.tail_incomplete());
        assert_eq!(append_base.sample_len(), full.len() as u64);
        assert_eq!(append_base.last_complete_end(), full.len() as u64);
        assert_eq!(append_base.events.len(), 3);
        assert_eq!(
            append_base.stored_user_digest(),
            Some(hex_digest(prefix.as_bytes()))
        );
        assert_eq!(
            append_base.unique_user_candidate(),
            Some((end2, hex_digest(&full.as_bytes()[..end2 as usize]).as_str()))
        );

        // 2. stored_user_end = ev1 边界
        let mut file = std::fs::File::open(&path).unwrap();
        let append_ev1 = read_formal_turn_append_from_file_limited(
            &mut file,
            &snapshot.watermark,
            64,
            Some(end1),
        )
        .unwrap();
        assert_eq!(
            append_ev1.stored_user_digest(),
            Some(hex_digest(&full.as_bytes()[..end1 as usize]))
        );

        // 3. 越界 / 低于基线 / 非换行边界 / 0 均应返回 None
        for bad_end in [0, prefix.len() as u64 - 1, end1 - 1, full.len() as u64 + 1] {
            let mut file = std::fs::File::open(&path).unwrap();
            let append_bad = read_formal_turn_append_from_file_limited(
                &mut file,
                &snapshot.watermark,
                64,
                Some(bad_end),
            )
            .unwrap();
            assert_eq!(
                append_bad.stored_user_digest(),
                None,
                "bad stored_user_end={bad_end} must yield None"
            );
        }

        // 4. 带尾部半行：stored_user_end 指向完整结尾有摘要，指向半行结尾为 None
        let tail = r#"{"type":"event_msg","payload":{"type":"task_co"#;
        let full_with_tail = format!("{full}{tail}");
        std::fs::write(&path, &full_with_tail).unwrap();
        let mut file = std::fs::File::open(&path).unwrap();
        let append_tail = read_formal_turn_append_from_file_limited(
            &mut file,
            &snapshot.watermark,
            64,
            Some(full.len() as u64),
        )
        .expect("streaming append with tail should succeed");
        assert!(append_tail.tail_incomplete());
        assert_eq!(append_tail.sample_len(), full_with_tail.len() as u64);
        assert_eq!(append_tail.last_complete_end(), full.len() as u64);
        assert_eq!(append_tail.events.len(), 3);
        assert_eq!(
            append_tail.stored_user_digest(),
            Some(hex_digest(full.as_bytes()))
        );
        let mut file = std::fs::File::open(&path).unwrap();
        let append_partial_anchor = read_formal_turn_append_from_file_limited(
            &mut file,
            &snapshot.watermark,
            64,
            Some(full_with_tail.len() as u64),
        )
        .unwrap();
        assert_eq!(append_partial_anchor.stored_user_digest(), None);

        // 5. 出现第二条 UserMessage 时撤销 unique_user_candidate
        let two_users = format!("{full}{}\n", user("second follow-up"));
        std::fs::write(&path, &two_users).unwrap();
        let mut file = std::fs::File::open(&path).unwrap();
        let append_two = read_formal_turn_append_from_file_limited(
            &mut file,
            &snapshot.watermark,
            64,
            Some(end2),
        )
        .unwrap();
        assert_eq!(append_two.unique_user_candidate(), None);
        assert_eq!(
            append_two.stored_user_digest(),
            Some(hex_digest(&two_users.as_bytes()[..end2 as usize]))
        );

        // 6. 篡改冻结前缀应拒绝为 PrefixMismatch
        let tampered_prefix = format!("{}\n{}\n", meta("t-append-1"), user("TAMPERED user"));
        let tampered = format!("{tampered_prefix}{ev1}");
        std::fs::write(&path, &tampered).unwrap();
        let mut file = std::fs::File::open(&path).unwrap();
        let err =
            read_formal_turn_append_from_file_limited(&mut file, &snapshot.watermark, 64, None)
                .expect_err("tampered prefix must be rejected");
        assert_eq!(
            err,
            FormalTurnAppendLimitError::Append(FormalAppendError::PrefixMismatch)
        );
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn rollout_limit_constants_are_1gib_and_validate_200mib_watermark() {
        use crate::remote::codex_native_queue_reader::protocol;

        const ONE_GIB: u64 = 1024 * 1024 * 1024;
        assert_eq!(MAX_ROLLOUT_FILE_BYTES, ONE_GIB);
        assert_eq!(protocol::MAX_ROLLOUT_SAMPLE_BYTES, ONE_GIB);
        assert_eq!(MAX_ROLLOUT_FILE_BYTES, protocol::MAX_ROLLOUT_SAMPLE_BYTES);

        let thread_id = "01234567-89ab-cdef-0123-456789abcdef";
        let wm = protocol::Watermark {
            file_id: protocol::FileId {
                volume: 1,
                index: 2,
            },
            file_created: 1,
            session_meta_id: thread_id.to_string(),
            file_len: 200 * 1024 * 1024,
            record_count: 100,
            prefix_sha256: "a".repeat(64),
        };
        assert!(wm.validate(thread_id));
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn append_budget_rejects_oversized_complete_line_and_partial_tail() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("budget.jsonl");
        let prefix = format!("{}\n{}\n", meta("t-budget"), user("baseline"));
        std::fs::write(&path, &prefix).unwrap();

        let expected_id = {
            let file = std::fs::File::open(&path).unwrap();
            let stamp = file_stamp(&file).unwrap();
            (u64::from(stamp.identity.0), stamp.identity.1)
        };
        let mut file = std::fs::File::open(&path).unwrap();
        let snapshot =
            read_exact_formal_snapshot_from_file(&mut file, expected_id, "t-budget").unwrap();

        // 1. 追加段超长完整行（> MAX_APPEND_RECORD_BYTES）→ LimitExceeded
        let big_text = "x".repeat(MAX_APPEND_RECORD_BYTES + 1024);
        let with_big_line = format!("{prefix}{}\n", user(&big_text));
        std::fs::write(&path, &with_big_line).unwrap();
        let mut file = std::fs::File::open(&path).unwrap();
        let err =
            read_formal_turn_append_from_file_limited(&mut file, &snapshot.watermark, 64, None)
                .expect_err("oversized complete append line must fail with LimitExceeded");
        assert_eq!(err, FormalTurnAppendLimitError::LimitExceeded);

        // 2. 追加段超长末尾半行（无换行符，> MAX_APPEND_RECORD_BYTES）→ LimitExceeded
        let big_partial =
            format!("{prefix}{{\"type\":\"response_item\",\"payload\":{{\"text\":\"{big_text}");
        std::fs::write(&path, &big_partial).unwrap();
        let mut file = std::fs::File::open(&path).unwrap();
        let err =
            read_formal_turn_append_from_file_limited(&mut file, &snapshot.watermark, 64, None)
                .expect_err("oversized partial append tail must fail with LimitExceeded");
        assert_eq!(err, FormalTurnAppendLimitError::LimitExceeded);
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn group1_long_unrelated_suffix_keeps_constant_retained_size_and_exact_digests() {
        use sha2::{Digest, Sha256};
        use std::io::Write;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("long_suffix.jsonl");
        let prefix = format!("{}\n{}\n", meta("t-g1"), user("baseline"));
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(prefix.as_bytes()).unwrap();
        f.flush().unwrap();

        let expected_id = {
            let file = std::fs::File::open(&path).unwrap();
            let stamp = file_stamp(&file).unwrap();
            (u64::from(stamp.identity.0), stamp.identity.1)
        };
        let mut file = std::fs::File::open(&path).unwrap();
        let snapshot =
            read_exact_formal_snapshot_from_file(&mut file, expected_id, "t-g1").unwrap();

        let mut ref_hasher = Sha256::new();
        ref_hasher.update(prefix.as_bytes());
        let mut cursor = prefix.len() as u64;

        // 先写 1 条无关小行，随后 1 条唯一 UserMessage，再写 20_000 条无关推理/工具小行（~4 MiB 后缀）。
        let filler = format!(
            "{{\"type\":\"event_msg\",\"payload\":{{\"type\":\"reasoning_delta\",\"text\":\"{}\"}}}}\n",
            "r".repeat(160)
        );
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        let target_user = format!("{}\n", user("single target message"));
        f.write_all(target_user.as_bytes()).unwrap();
        ref_hasher.update(target_user.as_bytes());
        cursor += target_user.len() as u64;
        let candidate_end = cursor;
        let candidate_digest = sha256_hex(ref_hasher.clone().finalize().into());

        for _ in 0..20_000 {
            f.write_all(filler.as_bytes()).unwrap();
            ref_hasher.update(filler.as_bytes());
            cursor += filler.len() as u64;
        }
        f.flush().unwrap();
        let _ = cursor;

        let mut file = std::fs::File::open(&path).unwrap();
        let append = read_formal_turn_append_from_file_limited(
            &mut file,
            &snapshot.watermark,
            64,
            Some(prefix.len() as u64),
        )
        .expect("long unrelated suffix must succeed");

        assert_eq!(append.events.len(), 1);
        assert_eq!(
            append.stored_user_digest(),
            Some(sha256_hex(Sha256::digest(prefix.as_bytes()).into()))
        );
        assert_eq!(
            append.unique_user_candidate(),
            Some((candidate_end, candidate_digest.as_str()))
        );
        // 常量保留字节：结构体本体 + 1 个事件 + 2 个 64-byte hex 摘要，远小于后缀字节数。
        let retained_estimate = std::mem::size_of_val(&append)
            + append.events.capacity() * std::mem::size_of::<FormalTurnEvent>()
            + append
                .stored_user_digest
                .as_ref()
                .map_or(0, String::capacity)
            + append
                .unique_user_candidate
                .as_ref()
                .map_or(0, |(_, d)| d.capacity());
        assert!(
            retained_estimate < 4096,
            "retained bytes must be O(1), got {retained_estimate}"
        );
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn group2_capture_rejects_oversized_complete_and_partial_lines_before_growth() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("capture_limit.jsonl");
        let small_limit = 512usize;

        // 1. 大完整行（> small_limit）在扩容前拒绝
        let big_line = format!(
            "{}\n{}\n",
            meta("t-g2"),
            user(&"a".repeat(small_limit + 128))
        );
        std::fs::write(&path, &big_line).unwrap();
        let mut file = std::fs::File::open(&path).unwrap();
        let stamp = file_stamp(&file).unwrap();
        assert!(capture_rollout_handle_with_limit(
            &mut file,
            &stamp,
            None,
            StampPolicy::FormalContentOnly,
            small_limit,
            true,
        )
        .is_err());

        // 2. 大半行（无换行符，> small_limit）在扩容前拒绝
        let big_partial = format!(
            "{}\n{{\"type\":\"response_item\",\"payload\":{{\"text\":\"{}",
            meta("t-g2"),
            "b".repeat(small_limit + 128)
        );
        std::fs::write(&path, &big_partial).unwrap();
        let mut file = std::fs::File::open(&path).unwrap();
        let stamp = file_stamp(&file).unwrap();
        assert!(capture_rollout_handle_with_limit(
            &mut file,
            &stamp,
            None,
            StampPolicy::FormalContentOnly,
            small_limit,
            true,
        )
        .is_err());

        // 3. 验证 read_line_bounded 在 reject_on_overflow=true 时 line_buf 容量不超 limit
        let payload = "x".repeat(4096);
        let mut cursor =
            std::io::BufReader::with_capacity(256, std::io::Cursor::new(payload.as_bytes()));
        let mut buf = Vec::new();
        let line = read_line_bounded(&mut cursor, &mut buf, Some(small_limit), true, |_| {})
            .expect("read_line_bounded should not io error");
        assert!(line.overflowed);
        assert!(buf.is_empty());
        assert!(
            buf.capacity() <= small_limit,
            "buf grew past limit before rejection: cap={} limit={small_limit}",
            buf.capacity()
        );
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn group3_over_128mib_multiline_rollout_digests_and_perf() {
        use sha2::{Digest, Sha256};
        use std::io::Write;
        use std::time::Instant;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("over_128mib.jsonl");
        let meta_line = format!("{}\r\n", meta("t-g3"));
        let filler_line = format!(
            "{{\"type\":\"event_msg\",\"payload\":{{\"type\":\"reasoning_delta\",\"text\":\"{}\"}}}}\r\n",
            "z".repeat(4000)
        );
        let target_bytes: u64 = 132 * 1024 * 1024;

        let mut writer =
            std::io::BufWriter::with_capacity(256 * 1024, std::fs::File::create(&path).unwrap());
        let mut prefix_hasher = Sha256::new();
        let mut prefix_len = 0u64;
        let mut prefix_records = 0u64;

        writer.write_all(meta_line.as_bytes()).unwrap();
        prefix_hasher.update(meta_line.as_bytes());
        prefix_len += meta_line.len() as u64;
        prefix_records += 1;

        while prefix_len < target_bytes {
            writer.write_all(filler_line.as_bytes()).unwrap();
            prefix_hasher.update(filler_line.as_bytes());
            prefix_len += filler_line.len() as u64;
            prefix_records += 1;
        }
        writer.flush().unwrap();
        let expected_prefix_hash: [u8; 32] = prefix_hasher.clone().finalize().into();

        let expected_id = {
            let file = std::fs::File::open(&path).unwrap();
            let stamp = file_stamp(&file).unwrap();
            (u64::from(stamp.identity.0), stamp.identity.1)
        };

        let t0 = Instant::now();
        let mut file = std::fs::File::open(&path).unwrap();
        let snapshot = read_exact_formal_snapshot_from_file(&mut file, expected_id, "t-g3")
            .expect("over-128MiB CRLF rollout capture must succeed");
        let capture_ms = t0.elapsed().as_millis();

        assert_eq!(snapshot.watermark.file_len, prefix_len);
        assert_eq!(snapshot.watermark.record_count, prefix_records);
        assert_eq!(snapshot.watermark.prefix_sha256, expected_prefix_hash);

        // 追加 1 条 UserMessage + 尾半行（CRLF）
        let user1 = format!("{}\r\n", user("unique after 132MiB"));
        let tail = r#"{"type":"event_msg","payload":{"type":"partial"#;
        let mut appender = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        appender.write_all(user1.as_bytes()).unwrap();
        prefix_hasher.update(user1.as_bytes());
        let user1_end = prefix_len + user1.len() as u64;
        let expected_user1_hex = sha256_hex(prefix_hasher.clone().finalize().into());
        appender.write_all(tail.as_bytes()).unwrap();
        appender.flush().unwrap();

        let t1 = Instant::now();
        let mut file = std::fs::File::open(&path).unwrap();
        let append = read_formal_turn_append_from_file_limited(
            &mut file,
            &snapshot.watermark,
            64,
            Some(prefix_len),
        )
        .expect("over-128MiB append with unique candidate and partial tail must succeed");
        let append_ms = t1.elapsed().as_millis();

        assert!(append.tail_incomplete());
        assert_eq!(append.last_complete_end(), user1_end);
        assert_eq!(
            append.stored_user_digest(),
            Some(sha256_hex(expected_prefix_hash))
        );
        assert_eq!(
            append.unique_user_candidate(),
            Some((user1_end, expected_user1_hex.as_str()))
        );

        #[cfg(unix)]
        let max_rss_kb = {
            let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
            unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) };
            usage.ru_maxrss / 1024
        };
        #[cfg(not(unix))]
        let max_rss_kb = 0i64;
        println!(
            "[synthetic-perf] rollout_bytes={prefix_len} capture_ms={capture_ms} append_ms={append_ms} max_rss_kb={max_rss_kb}"
        );

        // 再追加第 2 条 UserMessage：unique_user_candidate 必须被撤销为 None
        let mut appender = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        let finish_tail_and_user2 = format!("_end\"}}}}\r\n{}\r\n", user("second user"));
        appender
            .write_all(finish_tail_and_user2.as_bytes())
            .unwrap();
        appender.flush().unwrap();

        let mut file = std::fs::File::open(&path).unwrap();
        let append2 = read_formal_turn_append_from_file_limited(
            &mut file,
            &snapshot.watermark,
            64,
            Some(user1_end),
        )
        .expect("over-128MiB append with two users must succeed");
        assert!(!append2.tail_incomplete());
        assert_eq!(append2.unique_user_candidate(), None);
        assert_eq!(append2.stored_user_digest(), Some(expected_user1_hex));

        // 截断 → GenerationChanged
        let truncated = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        truncated.set_len(prefix_len - 16).unwrap();
        let mut file = std::fs::File::open(&path).unwrap();
        let err = read_formal_turn_append_from_file_limited(
            &mut file,
            &snapshot.watermark,
            64,
            Some(prefix_len),
        )
        .expect_err("truncated rollout must fail");
        assert_eq!(
            err,
            FormalTurnAppendLimitError::Append(FormalAppendError::GenerationChanged)
        );
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn dense_short_user_records_capture_watermark_without_accumulating_exact_users() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("dense_users.jsonl");
        let mut writer = std::io::BufWriter::new(std::fs::File::create(&path).unwrap());
        writeln!(writer, "{}", meta("t-dense")).unwrap();
        for i in 0..10_000 {
            writeln!(writer, "{}", user(&format!("u{i}"))).unwrap();
        }
        writer.flush().unwrap();

        let expected_id = {
            let file = std::fs::File::open(&path).unwrap();
            let stamp = file_stamp(&file).unwrap();
            (u64::from(stamp.identity.0), stamp.identity.1)
        };
        let mut file = std::fs::File::open(&path).unwrap();
        let snapshot = read_exact_formal_snapshot_from_file(&mut file, expected_id, "t-dense")
            .expect("dense user capture must succeed");
        assert!(snapshot.complete);
        assert_eq!(snapshot.watermark.record_count, 10_001);
        assert!(
            snapshot.exact_users.is_empty(),
            "production watermark capture must not accumulate exact_users"
        );
    }
}
