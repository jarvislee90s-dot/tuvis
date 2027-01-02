//! 隔离读者宿主：单请求、纯同步、无 Tauri/日志/监听/数据库启动。
//!
//! 生产候选由 `src-tauri/src/main.rs` 的**第一分支**在 `lib::run()` 之前调用
//! [`dispatch_process_args`]；只有唯一保留参数 `--tuvis-nq-reader-v1` 命中且
//! 私有两管道与启动范围标记有效时才进入 [`run`]。任何 malformed 直启都在这里
//! 终止，绝不落回 Tauri 主入口，也不产生应用级副作用。
//!
//! 七个固定操作在 [`dispatch`] 中全部交给
//! `codex_native_queue_identity::execute_reader_operation`（绑定内核）执行；
//! 本文件只负责协议/宿主/停点，不做 SQL，也不持有连接。

use std::ffi::OsString;

#[cfg(all(windows, feature = "native-queue-reader-tests"))]
use windows::Win32::Foundation::GetHandleInformation;
#[cfg(windows)]
use windows::Win32::Foundation::HANDLE;
#[cfg(all(windows, feature = "native-queue-reader-tests"))]
use windows::Win32::Storage::FileSystem::FILE_TYPE_DISK;
#[cfg(windows)]
use windows::Win32::Storage::FileSystem::{GetFileType, ReadFile, WriteFile, FILE_TYPE_PIPE};
#[cfg(windows)]
use windows::Win32::System::Console::{GetStdHandle, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE};

use super::protocol::{
    self, exit_code, exit_code_for_error, ReaderError, ReaderErrorCode, ReaderStage, ReaderSuccess,
    ValidatedRequest, FRAME_LENGTH_PREFIX_BYTES, MAX_REQUEST_FRAME_BYTES, RESERVED_ARG,
};
use crate::remote::codex_native_queue_identity::{
    execute_reader_operation, ReaderDiagnostics, ReaderObserver, ReaderPoint, ReaderScope,
};

/// `main.rs` 第一分支入口：识别唯一保留参数。
///
/// 返回 `None` = 不是读者调用，调用方继续 `lib::run()`；`Some(code)` = 读者
/// 调用（含 malformed 直启），调用方立即 `process::exit(code)`，不得进入 Tauri。
pub fn dispatch_process_args(args: impl IntoIterator<Item = OsString>) -> Option<i32> {
    let mut args = args.into_iter();
    let _executable = args.next();
    let rest: Vec<OsString> = args.collect();
    let reserved = std::ffi::OsStr::new(RESERVED_ARG);
    if !rest.iter().any(|arg| arg == reserved) {
        return None;
    }
    // 唯一参数且必须居首位；多参数、位置错误、重复参数一律按协议拒绝，
    // 不落 Tauri 主入口（无 UI/日志/监听/配对/CLI/monitor/Tuvis DB 副作用）。
    if rest.len() != 1 || rest[0] != reserved {
        return Some(exit_code::PROTOCOL_REJECT);
    }
    Some(run())
}

/// 纯同步读者宿主：读一帧、严格解析、分派一个固定操作、写一帧、退出。
fn run() -> i32 {
    if !private_scope_ok() {
        // 无有效私有管道/启动范围：无法可信回帧，直接协议拒绝退出。
        return exit_code::PROTOCOL_REJECT;
    }

    #[cfg(feature = "native-queue-reader-tests")]
    if let Err(error) = check_forbidden_handle() {
        return finish(None, None, &error);
    }

    let payload = match read_request_payload() {
        Ok(payload) => payload,
        Err(error) => return finish(None, None, &error),
    };
    let request = match protocol::parse_request_frame(&payload) {
        Ok(request) => request,
        Err(rejection) => {
            return finish(rejection.id.as_deref(), rejection.op, &rejection.error);
        }
    };

    // `AfterRequestDecoded` 只在严格解析之后、分派之前触发一次。其余停点由绑定
    // 内核在真实阶段触发；`BeforeResponseWrite` 在分派/关闭之后、真实写帧之前
    // 触发**一次**（不得前置预演或重复触发）。
    #[cfg(feature = "native-queue-reader-tests")]
    if let Some(test) = &request.test {
        if test.checkpoint.0 == Some(protocol::ReaderCheckpoint::AfterRequestDecoded) {
            if !protocol::ReaderCheckpoint::AfterRequestDecoded.is_wired() {
                let error = ReaderError::new(
                    protocol::ReaderErrorCode::InvalidRequest,
                    ReaderStage::Request,
                );
                return finish_with_diag(Some(&request.id), Some(request.op), &error, None);
            }
            if let Err(error) = run_checkpoint(protocol::ReaderCheckpoint::AfterRequestDecoded) {
                return finish_with_diag(Some(&request.id), Some(request.op), &error, None);
            }
        }
    }

    let mut diagnostics = ReaderDiagnostics::default();
    let result = dispatch(&request, &mut diagnostics);

    #[cfg(feature = "native-queue-reader-tests")]
    if let Some(test) = &request.test {
        if test.checkpoint.0 == Some(protocol::ReaderCheckpoint::BeforeResponseWrite) {
            if let Err(error) = run_checkpoint(protocol::ReaderCheckpoint::BeforeResponseWrite) {
                return finish_with_diag(
                    Some(&request.id),
                    Some(request.op),
                    &error,
                    produced_diag(&request, &diagnostics).as_ref(),
                );
            }
        }
    }

    #[cfg(feature = "native-queue-reader-tests")]
    let diag = produced_diag(&request, &diagnostics);
    #[cfg(feature = "native-queue-reader-tests")]
    let diag = diag.as_ref();
    #[cfg(not(feature = "native-queue-reader-tests"))]
    let diag: Option<&protocol::DiagnosticCounters> = None;
    match result {
        Ok(success) => match write_success(&request, &success, diag) {
            Ok(()) => exit_code::SUCCESS,
            Err(()) => exit_code::HOST_OR_CLOSE_FAILURE,
        },
        Err(error) => {
            let exit = exit_code_for_error(&error);
            match protocol::encode_error_payload(Some(&request.id), Some(request.op), &error, diag)
            {
                Ok(payload) if payload.len() <= protocol::MAX_RESPONSE_BYTES_RESOLVE => {
                    if write_payload(&payload).is_ok() {
                        exit
                    } else {
                        exit_code::HOST_OR_CLOSE_FAILURE
                    }
                }
                _ => exit_code::HOST_OR_CLOSE_FAILURE,
            }
        }
    }
}

/// 七个固定操作的统一分派：只造 typed 参数与请求级观察器，业务全在绑定内核内。
fn dispatch(
    request: &ValidatedRequest,
    diagnostics: &mut ReaderDiagnostics,
) -> Result<ReaderSuccess, ReaderError> {
    let mut observer = HostObserver::from_request(request);
    execute_reader_operation(
        ReaderScope {
            thread_id: &request.thread_id,
        },
        &request.args,
        &mut observer,
        diagnostics,
    )
}

/// 生产构建：无停点（`test` 字段根本不会进入请求）。
#[cfg(not(feature = "native-queue-reader-tests"))]
struct HostObserver;

#[cfg(not(feature = "native-queue-reader-tests"))]
impl HostObserver {
    fn from_request(_request: &ValidatedRequest) -> Self {
        Self
    }
}

#[cfg(not(feature = "native-queue-reader-tests"))]
impl ReaderObserver for HostObserver {
    fn reached(&mut self, _point: ReaderPoint) -> Result<(), ReaderError> {
        Ok(())
    }
}

/// 测试构建：只驱动请求显式选择的那个有限停点，触发一次后清空。
#[cfg(feature = "native-queue-reader-tests")]
struct HostObserver {
    requested: Option<protocol::ReaderCheckpoint>,
}

#[cfg(feature = "native-queue-reader-tests")]
impl HostObserver {
    fn from_request(request: &ValidatedRequest) -> Self {
        Self {
            requested: request.test.as_ref().and_then(|test| test.checkpoint.0),
        }
    }
}

#[cfg(feature = "native-queue-reader-tests")]
fn wire_point(point: ReaderPoint) -> protocol::ReaderCheckpoint {
    match point {
        ReaderPoint::AfterStateVerified => protocol::ReaderCheckpoint::AfterStateVerified,
        ReaderPoint::AfterHistoryPinned => protocol::ReaderCheckpoint::AfterHistoryPinned,
        ReaderPoint::AfterRolloutVerified => protocol::ReaderCheckpoint::AfterRolloutVerified,
        ReaderPoint::AfterSidecarBaseline => protocol::ReaderCheckpoint::AfterSidecarBaseline,
        ReaderPoint::AfterSqliteOpen => protocol::ReaderCheckpoint::AfterSqliteOpen,
        ReaderPoint::BeforeClose => protocol::ReaderCheckpoint::BeforeClose,
    }
}

#[cfg(feature = "native-queue-reader-tests")]
impl ReaderObserver for HostObserver {
    fn reached(&mut self, point: ReaderPoint) -> Result<(), ReaderError> {
        let wire = wire_point(point);
        if self.requested != Some(wire) {
            return Ok(());
        }
        // 只触发一次：同一停点即使被两个库各经过一次，也只在首次真实阶段停住。
        self.requested = None;
        run_checkpoint(wire)
    }
}

/// 私有启动范围：32 位小写十六进制标记 + stdin/stdout 均为匿名/命名管道。
#[cfg(windows)]
fn private_scope_ok() -> bool {
    let Ok(scope) = std::env::var(protocol::SCOPE_ENV) else {
        return false;
    };
    if !protocol::is_lower_hex(&scope, protocol::HEX_ID_LEN) {
        return false;
    }
    let Ok(stdin) = (unsafe { GetStdHandle(STD_INPUT_HANDLE) }) else {
        return false;
    };
    let Ok(stdout) = (unsafe { GetStdHandle(STD_OUTPUT_HANDLE) }) else {
        return false;
    };
    if stdin.is_invalid() || stdout.is_invalid() {
        return false;
    }
    unsafe { GetFileType(stdin) == FILE_TYPE_PIPE && GetFileType(stdout) == FILE_TYPE_PIPE }
}

/// macOS 私有启动范围：32 位小写十六进制标记 + fd 0/1 均为 FIFO/管道。
#[cfg(target_os = "macos")]
fn private_scope_ok() -> bool {
    let Ok(scope) = std::env::var(protocol::SCOPE_ENV) else {
        return false;
    };
    if !protocol::is_lower_hex(&scope, protocol::HEX_ID_LEN) {
        return false;
    }
    let is_fifo = |fd: libc::c_int| -> bool {
        let mut stat = unsafe { std::mem::zeroed::<libc::stat>() };
        unsafe { libc::fstat(fd, &mut stat) == 0 && (stat.st_mode & libc::S_IFMT) == libc::S_IFIFO }
    };
    is_fifo(0) && is_fifo(1)
}

/// 读 4 字节小端长度 + 恰好该长度的请求体，并要求 stdin 随后立即 EOF。
#[cfg(windows)]
fn read_request_payload() -> Result<Vec<u8>, ReaderError> {
    let stdin = unsafe { GetStdHandle(STD_INPUT_HANDLE) }
        .map_err(|_| ReaderError::new(ReaderErrorCode::ProtocolViolation, ReaderStage::Request))?;
    let mut prefix = [0_u8; FRAME_LENGTH_PREFIX_BYTES];
    if !read_exact(stdin, &mut prefix) {
        // 连长度前缀都不完整：无 id/op 可关联，按协议拒绝（允许无帧退出，
        // 但私有管道可信时仍回一帧固定 id:null/op:null）。
        return Err(ReaderError::new(
            ReaderErrorCode::ProtocolViolation,
            ReaderStage::Request,
        ));
    }
    let length = protocol::decode_length_prefix(prefix) as usize;
    if length > MAX_REQUEST_FRAME_BYTES {
        return Err(ReaderError::new(
            ReaderErrorCode::LimitExceeded,
            ReaderStage::Request,
        ));
    }
    if length == 0 {
        return Err(ReaderError::new(
            ReaderErrorCode::InvalidRequest,
            ReaderStage::Request,
        ));
    }
    let mut payload = vec![0_u8; length];
    if !read_exact(stdin, &mut payload) {
        return Err(ReaderError::new(
            ReaderErrorCode::ProtocolViolation,
            ReaderStage::Request,
        ));
    }
    // 一请求一帧：读完必须 EOF；任何额外字节（含第二帧）都是协议拒绝。
    // Windows 匿名管道在读端遇到写端已关闭时 `ReadFile` 返回 ERROR_BROKEN_PIPE
    //（不是像文件那样返回 0 字节），必须把它视为正常 EOF，而不是协议违例。
    let mut extra = [0_u8; 1];
    let mut read = 0_u32;
    match unsafe { ReadFile(stdin, Some(&mut extra), Some(&mut read), None) } {
        Ok(()) if read == 0 => Ok(payload),
        Err(error)
            if error.code()
                == windows::core::HRESULT::from_win32(
                    windows::Win32::Foundation::ERROR_BROKEN_PIPE.0,
                ) =>
        {
            Ok(payload)
        }
        _ => Err(ReaderError::new(
            ReaderErrorCode::ProtocolViolation,
            ReaderStage::Request,
        )),
    }
}

#[cfg(target_os = "macos")]
fn read_request_payload() -> Result<Vec<u8>, ReaderError> {
    let mut prefix = [0_u8; FRAME_LENGTH_PREFIX_BYTES];
    if !read_exact_fd(0, &mut prefix) {
        return Err(ReaderError::new(
            ReaderErrorCode::ProtocolViolation,
            ReaderStage::Request,
        ));
    }
    let length = protocol::decode_length_prefix(prefix) as usize;
    if length > MAX_REQUEST_FRAME_BYTES {
        return Err(ReaderError::new(
            ReaderErrorCode::LimitExceeded,
            ReaderStage::Request,
        ));
    }
    if length == 0 {
        return Err(ReaderError::new(
            ReaderErrorCode::InvalidRequest,
            ReaderStage::Request,
        ));
    }
    let mut payload = vec![0_u8; length];
    if !read_exact_fd(0, &mut payload) {
        return Err(ReaderError::new(
            ReaderErrorCode::ProtocolViolation,
            ReaderStage::Request,
        ));
    }
    // 一请求一帧：读完必须立即 EOF。
    let mut extra = [0_u8; 1];
    loop {
        let n = unsafe { libc::read(0, extra.as_mut_ptr().cast(), 1) };
        if n < 0 {
            if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return Err(ReaderError::new(
                ReaderErrorCode::ProtocolViolation,
                ReaderStage::Request,
            ));
        }
        return if n == 0 {
            Ok(payload)
        } else {
            Err(ReaderError::new(
                ReaderErrorCode::ProtocolViolation,
                ReaderStage::Request,
            ))
        };
    }
}

#[cfg(target_os = "macos")]
fn read_exact_fd(fd: libc::c_int, buffer: &mut [u8]) -> bool {
    let mut offset = 0_usize;
    while offset < buffer.len() {
        let n = unsafe {
            libc::read(
                fd,
                buffer[offset..].as_mut_ptr().cast(),
                buffer.len() - offset,
            )
        };
        if n < 0 {
            if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return false;
        }
        if n == 0 {
            return false;
        }
        offset += n as usize;
    }
    true
}

#[cfg(windows)]
fn read_exact(handle: HANDLE, buffer: &mut [u8]) -> bool {
    let mut offset = 0_usize;
    while offset < buffer.len() {
        let mut read = 0_u32;
        if unsafe { ReadFile(handle, Some(&mut buffer[offset..]), Some(&mut read), None) }.is_err()
            || read == 0
        {
            return false;
        }
        offset += read as usize;
    }
    true
}

#[cfg(windows)]
fn write_all(handle: HANDLE, bytes: &[u8]) -> bool {
    let mut offset = 0_usize;
    while offset < bytes.len() {
        let mut written = 0_u32;
        if unsafe { WriteFile(handle, Some(&bytes[offset..]), Some(&mut written), None) }.is_err()
            || written == 0
        {
            return false;
        }
        offset += written as usize;
    }
    true
}

fn write_success(
    request: &ValidatedRequest,
    success: &ReaderSuccess,
    diag: Option<&protocol::DiagnosticCounters>,
) -> Result<(), ()> {
    let payload = match success {
        ReaderSuccess::ResolveApprovedA(expected) => {
            let result = protocol::ResolveResult {
                expected: expected.clone(),
            };
            protocol::encode_success_payload(&request.id, request.op, &result, diag)
        }
        ReaderSuccess::VerifyBoundA => protocol::encode_success_payload(
            &request.id,
            request.op,
            &protocol::VerifyResult { verified: true },
            diag,
        ),
        ReaderSuccess::ReadMessagesA(page) => {
            let result = protocol::MessagesResult { page: page.clone() };
            protocol::encode_success_payload(&request.id, request.op, &result, diag)
        }
        ReaderSuccess::ReadBusyA(result) => {
            protocol::encode_success_payload(&request.id, request.op, result, diag)
        }
        ReaderSuccess::CaptureWatermarkA(watermark) => {
            let result = protocol::CaptureResult {
                watermark: watermark.clone(),
            };
            protocol::encode_success_payload(&request.id, request.op, &result, diag)
        }
        ReaderSuccess::VerifyWatermarkA => protocol::encode_success_payload(
            &request.id,
            request.op,
            &protocol::VerifyResult { verified: true },
            diag,
        ),
        ReaderSuccess::CaptureStopProofA(proof) => {
            protocol::encode_success_payload(&request.id, request.op, proof, diag)
        }
        ReaderSuccess::ReadStopProofA(proof) => {
            protocol::encode_success_payload(&request.id, request.op, proof, diag)
        }
        ReaderSuccess::ReadAppendEvidenceA(evidence) => {
            protocol::encode_success_payload(&request.id, request.op, evidence, diag)
        }
    }
    .map_err(|_| ())?;
    if payload.len() > request.op.max_response_bytes() {
        // R6-0 成功路径尚未启用；超限时也绝不能回部分成功帧。
        return Err(());
    }
    write_payload(&payload).map_err(|_| ())
}

fn finish(id: Option<&str>, op: Option<protocol::ReaderOp>, error: &ReaderError) -> i32 {
    finish_with_diag(id, op, error, None)
}

/// 错误帧写出口；测试构建中可携带诊断计数（当前只有未产出形态）。
fn finish_with_diag(
    id: Option<&str>,
    op: Option<protocol::ReaderOp>,
    error: &ReaderError,
    diag: Option<&protocol::DiagnosticCounters>,
) -> i32 {
    let exit = exit_code_for_error(error);
    match protocol::encode_error_payload(id, op, error, diag) {
        Ok(payload) if payload.len() <= protocol::MAX_RESPONSE_BYTES_RESOLVE => {
            if write_payload(&payload).is_ok() {
                exit
            } else {
                exit_code::HOST_OR_CLOSE_FAILURE
            }
        }
        _ => exit_code::HOST_OR_CLOSE_FAILURE,
    }
}

/// `test.counts == true` 时把本次真实计数编码为 `Produced`；覆盖成功与正常业务
/// 错误。请求未进入业务（协议拒绝、未解析出 counts）时保持 `NotProduced`。
#[cfg(feature = "native-queue-reader-tests")]
fn produced_diag(
    request: &ValidatedRequest,
    diagnostics: &ReaderDiagnostics,
) -> Option<protocol::DiagnosticCounters> {
    request
        .test
        .as_ref()
        .filter(|test| test.counts)
        .map(|_| {
            protocol::DiagnosticCounters::Produced(protocol::ReaderDiagnostics {
                reader_pid: std::process::id(),
                state_path_access_attempts: diagnostics.state_path_access_attempts,
                state_index_query_attempts: diagnostics.state_index_query_attempts,
                history_body_query_attempts: diagnostics.history_body_query_attempts,
                history_body_rows: diagnostics.history_body_rows,
                history_status_queries: diagnostics.history_status_queries,
                state_status_queries: diagnostics.state_status_queries,
                rollout_open_count: diagnostics.rollout_open_count,
                rollout_identity_checks: diagnostics.rollout_identity_checks,
                rollout_sample_reads: diagnostics.rollout_sample_reads,
                close_unpin_phases: diagnostics
                    .close_unpin_phases
                    .iter()
                    .map(|phase| match phase {
                        crate::remote::codex_native_queue_identity::ReaderClosePhase::StateReadTransactionEnded => protocol::CloseUnpinPhase::StateReadTransactionEnded,
                        crate::remote::codex_native_queue_identity::ReaderClosePhase::HistoryConnectionClosed => protocol::CloseUnpinPhase::HistoryConnectionClosed,
                        crate::remote::codex_native_queue_identity::ReaderClosePhase::StateConnectionClosed => protocol::CloseUnpinPhase::StateConnectionClosed,
                        crate::remote::codex_native_queue_identity::ReaderClosePhase::MainPinReleased => protocol::CloseUnpinPhase::MainPinReleased,
                        crate::remote::codex_native_queue_identity::ReaderClosePhase::CompanionPinsReleased => protocol::CloseUnpinPhase::CompanionPinsReleased,
                        crate::remote::codex_native_queue_identity::ReaderClosePhase::RolloutHandleReleased => protocol::CloseUnpinPhase::RolloutHandleReleased,
                        crate::remote::codex_native_queue_identity::ReaderClosePhase::SampleBytesDropped => protocol::CloseUnpinPhase::SampleBytesDropped,
                    })
                    .collect(),
            })
        })
}

#[cfg(windows)]
fn write_payload(payload: &[u8]) -> Result<(), ()> {
    let stdout = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) }.map_err(|_| ())?;
    if write_all(stdout, &protocol::encode_frame(payload)) {
        Ok(())
    } else {
        Err(())
    }
}

#[cfg(target_os = "macos")]
fn write_payload(payload: &[u8]) -> Result<(), ()> {
    super::posix_process::write_all_fd(1, &protocol::encode_frame(payload)).map_err(|_| ())
}

// ============================================================
// 测试构建专用：ready/resume 停点与句柄继承探针
// ============================================================

#[cfg(all(windows, feature = "native-queue-reader-tests"))]
fn handle_from_env(name: &str) -> Option<HANDLE> {
    let raw = std::env::var(name).ok()?;
    let value = raw.parse::<i64>().ok()?;
    if value <= 0 {
        return None;
    }
    let handle = HANDLE(value as isize as *mut core::ffi::c_void);
    let mut flags = 0_u32;
    if unsafe { GetHandleInformation(handle, &mut flags) }.is_err() {
        return None;
    }
    if unsafe { GetFileType(handle) } != FILE_TYPE_PIPE {
        return None;
    }
    Some(handle)
}

/// 停点：向 ready 管道写 1 字节，阻塞等 resume 管道 1 字节。
#[cfg(all(windows, feature = "native-queue-reader-tests"))]
fn run_checkpoint(checkpoint: protocol::ReaderCheckpoint) -> Result<(), ReaderError> {
    let _ = checkpoint;
    let Some(ready) = handle_from_env(protocol::READY_HANDLE_ENV) else {
        return Err(ReaderError::new(
            ReaderErrorCode::InvalidRequest,
            ReaderStage::Request,
        ));
    };
    let Some(resume) = handle_from_env(protocol::RESUME_HANDLE_ENV) else {
        return Err(ReaderError::new(
            ReaderErrorCode::InvalidRequest,
            ReaderStage::Request,
        ));
    };
    if !write_all(ready, &[1]) {
        return Err(ReaderError::new(
            ReaderErrorCode::HostUnavailable,
            ReaderStage::Close,
        ));
    }
    let mut byte = [0_u8; 1];
    let mut read = 0_u32;
    if unsafe { ReadFile(resume, Some(&mut byte), Some(&mut read), None) }.is_err() || read != 1 {
        return Err(ReaderError::new(
            ReaderErrorCode::HostUnavailable,
            ReaderStage::Close,
        ));
    }
    Ok(())
}

#[cfg(all(target_os = "macos", feature = "native-queue-reader-tests"))]
fn run_checkpoint(_checkpoint: protocol::ReaderCheckpoint) -> Result<(), ReaderError> {
    let Some(ready) = std::env::var("TUVIS_NQ_READER_V1_READY_FD")
        .ok()
        .and_then(|s| s.parse::<libc::c_int>().ok())
        .filter(|fd| *fd > 2)
    else {
        return Err(ReaderError::new(
            ReaderErrorCode::InvalidRequest,
            ReaderStage::Request,
        ));
    };
    let Some(resume) = std::env::var("TUVIS_NQ_READER_V1_RESUME_FD")
        .ok()
        .and_then(|s| s.parse::<libc::c_int>().ok())
        .filter(|fd| *fd > 2)
    else {
        return Err(ReaderError::new(
            ReaderErrorCode::InvalidRequest,
            ReaderStage::Request,
        ));
    };
    if super::posix_process::write_all_fd(ready, &[1]).is_err() {
        return Err(ReaderError::new(
            ReaderErrorCode::HostUnavailable,
            ReaderStage::Close,
        ));
    }
    let mut byte = [0_u8; 1];
    if !read_exact_fd(resume, &mut byte) {
        return Err(ReaderError::new(
            ReaderErrorCode::HostUnavailable,
            ReaderStage::Close,
        ));
    }
    Ok(())
}

/// 测试构建专用句柄继承探针：父端把「不被继承的文件句柄值」放进环境；
/// 若该句柄在读者进程里有效，说明句柄清单失效，按宿主失败拒绝。
#[cfg(all(windows, feature = "native-queue-reader-tests"))]
fn check_forbidden_handle() -> Result<(), ReaderError> {
    let Ok(raw) = std::env::var(protocol::TEST_FORBID_HANDLE_ENV) else {
        return Ok(());
    };
    let Ok(value) = raw.parse::<i64>() else {
        return Ok(());
    };
    if value <= 0 {
        return Ok(());
    }
    let handle = HANDLE(value as isize as *mut core::ffi::c_void);
    let mut flags = 0_u32;
    // 句柄值可能被读者进程启动期新开的对象复用；父端探针是磁盘文件句柄，
    // 只有「有效 + 文件类型为磁盘」才判定为真的继承（防止值碰撞误报）。
    if unsafe { GetHandleInformation(handle, &mut flags) }.is_ok()
        && unsafe { GetFileType(handle) } == FILE_TYPE_DISK
    {
        return Err(ReaderError::new(
            ReaderErrorCode::HostUnavailable,
            ReaderStage::Close,
        ));
    }
    Ok(())
}

#[cfg(all(target_os = "macos", feature = "native-queue-reader-tests"))]
fn check_forbidden_handle() -> Result<(), ReaderError> {
    let Ok(raw) = std::env::var("TUVIS_NQ_READER_V1_FORBID_HANDLE") else {
        return Ok(());
    };
    let Ok(fd) = raw.parse::<libc::c_int>() else {
        return Ok(());
    };
    if fd <= 2 {
        return Ok(());
    }
    let mut stat = unsafe { std::mem::zeroed::<libc::stat>() };
    if unsafe { libc::fstat(fd, &mut stat) } == 0 && (stat.st_mode & libc::S_IFMT) == libc::S_IFREG
    {
        return Err(ReaderError::new(
            ReaderErrorCode::HostUnavailable,
            ReaderStage::Close,
        ));
    }
    Ok(())
}
