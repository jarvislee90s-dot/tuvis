//! Windows 本机命名管道。权限描述符在创建时传入，禁止远程客户端。
//!
//! 本模块尚需 Windows 实机验证；调用方不得仅凭交叉编译宣称平台已验收。

use super::*;
use std::ffi::c_void;
use std::io;
use std::mem::size_of;
use std::os::windows::io::AsRawHandle;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::windows::named_pipe::{NamedPipeServer, PipeMode, ServerOptions};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, LocalFree, ERROR_FILE_NOT_FOUND, HANDLE, HLOCAL,
};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{
    GetTokenInformation, TokenUser, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY,
    TOKEN_USER,
};
use windows::Win32::System::Pipes::{GetNamedPipeClientProcessId, WaitNamedPipeW};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::System::IO::CancelIoEx;

fn ipc_error(context: &str, error: impl std::fmt::Display) -> DshError {
    DshError::new(codes::IPC_STATE, format!("{context}: {error}"))
}

struct OwnedToken(HANDLE);
impl Drop for OwnedToken {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}
struct Descriptor(PSECURITY_DESCRIPTOR);
impl Drop for Descriptor {
    fn drop(&mut self) {
        unsafe {
            let _ = LocalFree(Some(HLOCAL(self.0 .0)));
        }
    }
}

fn current_sid() -> Result<String, DshError> {
    let mut token = HANDLE::default();
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }
        .map_err(|e| ipc_error("open current process token", e))?;
    let token = OwnedToken(token);
    let mut size = 0u32;
    let _ = unsafe { GetTokenInformation(token.0, TokenUser, None, 0, &mut size) };
    if size < size_of::<TOKEN_USER>() as u32 || size > 1024 * 1024 {
        return Err(DshError::new(
            codes::IPC_STATE,
            "invalid current user token size",
        ));
    }
    let words = (size as usize).div_ceil(size_of::<usize>());
    let mut buffer = vec![0usize; words];
    unsafe {
        GetTokenInformation(
            token.0,
            TokenUser,
            Some(buffer.as_mut_ptr().cast()),
            size,
            &mut size,
        )
    }
    .map_err(|e| ipc_error("read current user token", e))?;
    let user = unsafe { &*(buffer.as_ptr().cast::<TOKEN_USER>()) };
    let mut sid = PWSTR::null();
    unsafe { ConvertSidToStringSidW(user.User.Sid, &mut sid) }
        .map_err(|e| ipc_error("convert current user SID", e))?;
    let result = unsafe { sid.to_string() }.map_err(|e| ipc_error("decode current user SID", e));
    unsafe {
        let _ = LocalFree(Some(HLOCAL(sid.0.cast())));
    }
    result
}

fn create_pipe(address: &str, sid: &str, first: bool) -> Result<NamedPipeServer, DshError> {
    let sddl: Vec<u16> = format!("O:{sid}D:P(D;;GA;;;NU)(A;;GA;;;{sid})")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut raw = PSECURITY_DESCRIPTOR::default();
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(sddl.as_ptr()),
            SDDL_REVISION_1,
            &mut raw,
            None,
        )
    }
    .map_err(|e| ipc_error("create pipe security descriptor", e))?;
    let descriptor = Descriptor(raw);
    let mut attrs = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.0 .0,
        bInheritHandle: false.into(),
    };
    let mut options = ServerOptions::new();
    options
        .pipe_mode(PipeMode::Byte)
        .reject_remote_clients(true)
        .first_pipe_instance(first);
    unsafe {
        options.create_with_security_attributes_raw(
            address,
            (&mut attrs as *mut SECURITY_ATTRIBUTES).cast::<c_void>(),
        )
    }
    .map_err(|e| ipc_error("create private named pipe", e))
}

struct State {
    address: String,
    sid: String,
    pipe: Option<NamedPipeServer>,
    generation: u64,
}

/// 端点发布与停止的唯一提交点。`generation` 单调推进，`exhausted` 后拒绝一切
/// 新绑定，避免代际回绕让旧计划重新生效。
#[derive(Default)]
struct Lifecycle {
    generation: u64,
    exhausted: bool,
    endpoint: Option<String>,
}

pub struct WinPipeListener {
    state_dir: std::path::PathBuf,
    name: Option<String>,
    bind_identity: Arc<()>,
    state: Arc<tokio::sync::Mutex<Option<State>>>,
    tracked_peers: tokio::sync::Mutex<Vec<PipeTasks>>,
    lifecycle: Mutex<Lifecycle>,
    stopped: watch::Sender<bool>,
}

pub(crate) struct WinPipeBindPlan {
    sid: String,
    address: String,
    generation: u64,
    owner: std::sync::Weak<()>,
}

impl WinPipeBindPlan {
    pub(crate) fn endpoint(&self) -> &str {
        &self.address
    }
}

impl WinPipeListener {
    pub fn new(state_dir: std::path::PathBuf, name: Option<String>) -> Self {
        let (stopped, _) = watch::channel(false);
        Self {
            state_dir,
            name,
            bind_identity: Arc::new(()),
            state: Arc::new(tokio::sync::Mutex::new(None)),
            tracked_peers: tokio::sync::Mutex::new(Vec::new()),
            lifecycle: Mutex::new(Lifecycle::default()),
            stopped,
        }
    }

    fn lifecycle(&self) -> std::sync::MutexGuard<'_, Lifecycle> {
        self.lifecycle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 当前代际；已耗尽则拒绝继续绑定。
    fn current_generation(&self) -> Result<u64, DshError> {
        let lifecycle = self.lifecycle();
        if lifecycle.exhausted {
            return Err(DshError::new(
                codes::IPC_STATE,
                "named pipe lifecycle exhausted",
            ));
        }
        Ok(lifecycle.generation)
    }

    /// 只推导 SID 与实际管道名，不创建或打开管道。
    fn plan_parts(&self) -> Result<(String, String), DshError> {
        use sha2::{Digest, Sha256};
        use std::os::windows::ffi::OsStrExt;
        let sid = current_sid()?;
        let mut hash = Sha256::new();
        hash.update(sid.as_bytes());
        for c in self.state_dir.as_os_str().encode_wide() {
            hash.update(c.to_le_bytes());
        }
        if let Some(name) = &self.name {
            hash.update(name.as_bytes());
        }
        let digest = hash.finalize();
        let suffix: String = digest[..16]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        Ok((sid, format!(r"\\.\pipe\tuvis-dsh-{suffix}")))
    }

    /// 记录当前代际；stop 推进代际后，该计划即失效。
    pub(crate) fn prepare_bind(&self) -> Result<WinPipeBindPlan, DshError> {
        let generation = self.current_generation()?;
        let (sid, address) = self.plan_parts()?;
        Ok(WinPipeBindPlan {
            sid,
            address,
            generation,
            owner: Arc::downgrade(&self.bind_identity),
        })
    }

    pub(crate) async fn bind_prepared(&self, plan: &WinPipeBindPlan) -> Result<String, DshError> {
        if !std::sync::Weak::ptr_eq(&plan.owner, &Arc::downgrade(&self.bind_identity)) {
            return Err(DshError::new(
                codes::IPC_STATE,
                "bind plan belongs to another listener",
            ));
        }
        let mut guard = self.state.lock().await;
        self.commit_bind(&mut guard, plan)
    }

    /// 在持有 `state` 后以生命周期锁完成「复核代际 → 建管道 → 发布端点」一次提交。
    fn commit_bind(
        &self,
        guard: &mut Option<State>,
        plan: &WinPipeBindPlan,
    ) -> Result<String, DshError> {
        let mut lifecycle = self.lifecycle();
        if lifecycle.exhausted || plan.generation != lifecycle.generation {
            return Err(DshError::new(
                codes::IPC_STATE,
                "bind plan was invalidated by stop",
            ));
        }
        if let Some(state) = guard.as_ref() {
            if state.generation == lifecycle.generation {
                if state.address != plan.address || state.sid != plan.sid {
                    return Err(DshError::new(
                        codes::IPC_STATE,
                        "bind plan does not match the active endpoint",
                    ));
                }
                return Ok(state.address.clone());
            }
            // 停止前遗留、尚未被清理的旧代状态由本次提交替换。
            *guard = None;
        }
        let pipe = create_pipe(&plan.address, &plan.sid, true)?;
        self.stopped.send_replace(false);
        lifecycle.endpoint = Some(plan.address.clone());
        *guard = Some(State {
            address: plan.address.clone(),
            sid: plan.sid.clone(),
            pipe: Some(pipe),
            generation: lifecycle.generation,
        });
        Ok(plan.address.clone())
    }

    /// 推进代际、清空端点并唤醒等待者。返回新代际与「代际已耗尽」标记，作为清理分界。
    fn advance_stop(&self) -> (u64, bool) {
        let mut lifecycle = self.lifecycle();
        Self::advance_locked(&self.stopped, &mut lifecycle);
        (lifecycle.generation, lifecycle.exhausted)
    }

    /// 仅当当前代际仍是 `expected` 时推进；旧 accept/旧失败不得作废停止后的新计划。
    fn advance_stop_if(&self, expected: u64) -> bool {
        let mut lifecycle = self.lifecycle();
        if lifecycle.generation != expected {
            return false;
        }
        Self::advance_locked(&self.stopped, &mut lifecycle);
        true
    }

    /// 通知与代际在同一把锁内提交：旧 `true` 不可能盖过新代 `false`。
    fn advance_locked(stopped: &watch::Sender<bool>, lifecycle: &mut Lifecycle) {
        if lifecycle.generation == u64::MAX {
            lifecycle.exhausted = true;
        } else {
            lifecycle.generation += 1;
        }
        lifecycle.endpoint = None;
        stopped.send_replace(true);
    }

    /// 停止提交应清理该状态：通常严格早于分界；代际耗尽时最后一代也必须回收。
    fn retired_by_stop(state_generation: u64, cutoff: u64, exhausted: bool) -> bool {
        state_generation < cutoff || (exhausted && state_generation == cutoff)
    }
}

impl IpcListener for WinPipeListener {
    fn bind(&self) -> IpcFut<'_, Result<String, DshError>> {
        // 在调用时取代际：停止前创建、停止后才轮询的 future 不能重启监听。
        let prepared = self
            .current_generation()
            .and_then(|generation| Ok((generation, self.plan_parts()?)));
        Box::pin(async move {
            let (generation, (sid, address)) = prepared?;
            let plan = WinPipeBindPlan {
                sid,
                address,
                generation,
                owner: Arc::downgrade(&self.bind_identity),
            };
            let mut guard = self.state.lock().await;
            self.commit_bind(&mut guard, &plan)
        })
    }

    fn accept(&self) -> IpcFut<'_, Result<Box<dyn IpcClientConnection>, DshError>> {
        self.accept_pipe(false)
    }

    fn stop(&self) {
        let (cutoff, exhausted) = self.advance_stop();
        // 只清理早于本次停止的状态；清除必须与清理分界绑定，不能读可重绑的布尔量。
        if let Ok(mut state) = self.state.try_lock() {
            if state
                .as_ref()
                .is_some_and(|state| Self::retired_by_stop(state.generation, cutoff, exhausted))
            {
                *state = None;
            }
        } else if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let state = Arc::clone(&self.state);
            runtime.spawn(async move {
                let mut state = state.lock().await;
                if state
                    .as_ref()
                    .is_some_and(|state| Self::retired_by_stop(state.generation, cutoff, exhausted))
                {
                    *state = None;
                }
            });
        }
    }

    fn endpoint(&self) -> Option<String> {
        self.lifecycle().endpoint.clone()
    }
}

impl WinPipeListener {
    pub(crate) fn accept_tracked(
        &self,
    ) -> IpcFut<'_, Result<Box<dyn IpcClientConnection>, DshError>> {
        self.accept_pipe(true)
    }

    /// 在停止接收后等待所有受管连接，包含尚未完成 hello 和已换代的连接。
    pub(crate) async fn close_peers_and_wait(&self) {
        self.advance_stop();
        // 拿过 accept 的锁，确保已经越过 stopped 检查的 accept 也完成了登记。
        drop(self.state.lock().await);
        let mut peers = self.tracked_peers.lock().await;
        for peer in peers.iter() {
            peer.stop.send_replace(true);
        }
        for peer in peers.iter_mut() {
            peer.wait().await;
        }
        peers.clear();
    }

    /// 清空监听状态并验证内核已删除管道名，不创建新的管道实例。
    pub(crate) async fn close_and_wait(&self, endpoint: &str) -> bool {
        // 迟到清理只处理早于本次停止的一代，不能无条件清空重绑后的新状态。
        let (cutoff, exhausted) = self.advance_stop();
        {
            let mut state = self.state.lock().await;
            if state
                .as_ref()
                .is_some_and(|state| Self::retired_by_stop(state.generation, cutoff, exhausted))
            {
                *state = None;
            }
        }
        let name: Vec<u16> = endpoint.encode_utf16().chain(std::iter::once(0)).collect();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        loop {
            // SAFETY: name 是有效的 NUL 结尾 UTF-16，调用期间指针保持有效。
            let available = unsafe { WaitNamedPipeW(PCWSTR(name.as_ptr()), 1) }.as_bool();
            let error = if available {
                None
            } else {
                // SAFETY: 读取本线程上紧邻的 WaitNamedPipeW 失败码。
                Some(unsafe { GetLastError() })
            };
            if error == Some(ERROR_FILE_NOT_FOUND) {
                return true;
            }
            if tokio::time::Instant::now() >= deadline {
                log::error!(
                    "named pipe {endpoint} still visible after shutdown (WaitNamedPipeW: {})",
                    error.map_or(0, |code| code.0),
                );
                return false;
            }
            // Mio 最后一个 OVERLAPPED 回调可能仍持有内核句柄。让 IOCP 推进，
            // 直到管道名确实不存在。有空闲实例或者实例忙都不算释放。
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }

    fn accept_pipe(
        &self,
        track: bool,
    ) -> IpcFut<'_, Result<Box<dyn IpcClientConnection>, DshError>> {
        // 在调用时绑定代际：停止前创建、停止后才轮询的 accept 不能接住重绑后的客户端。
        let generation = self.current_generation();
        Box::pin(async move {
            let generation = generation?;
            let mut guard = self.state.lock().await;
            let mut stopped = self.stopped.subscribe();
            let state = guard
                .as_mut()
                .filter(|state| state.generation == generation)
                .ok_or_else(|| DshError::new(codes::IPC_STATE, "named pipe is not bound"))?;
            if *stopped.borrow() {
                return Err(DshError::new(codes::IPC_STATE, "named pipe stopped"));
            }
            let listener = state
                .pipe
                .as_ref()
                .ok_or_else(|| DshError::new(codes::IPC_STATE, "named pipe has no listener"))?;
            tokio::select! {
                biased;
                _ = stopped.changed() => {
                    state.pipe = None;
                    return Err(DshError::new(codes::IPC_STATE, "named pipe stopped"));
                },
                result = listener.connect() => result.map_err(|e| ipc_error("accept named pipe", e))?,
            }
            if *stopped.borrow() || self.current_generation()? != generation {
                state.pipe = None;
                return Err(DshError::new(codes::IPC_STATE, "named pipe stopped"));
            }
            let pipe = state
                .pipe
                .take()
                .ok_or_else(|| DshError::new(codes::IPC_STATE, "named pipe has no listener"))?;
            state.pipe = match create_pipe(&state.address, &state.sid, false) {
                Ok(next) => Some(next),
                Err(error) => {
                    // 补建失败走统一停止迁移，不能只清端点而留下可接收状态。
                    // 只作废自己这一代；停止后新建的绑定不得被旧 accept 的失败连坐。
                    self.advance_stop_if(generation);
                    return Err(error);
                }
            };
            let mut pid = 0u32;
            unsafe { GetNamedPipeClientProcessId(HANDLE(pipe.as_raw_handle()), &mut pid) }
                .map_err(|e| ipc_error("obtain named pipe peer", e))?;
            if pid == 0 {
                return Err(DshError::new(
                    codes::PEER_MISMATCH,
                    "named pipe peer PID unavailable",
                ));
            }
            let mut peers = if track {
                Some(self.tracked_peers.lock().await)
            } else {
                None
            };
            // 取得登记锁后再做最终复核：停止先提交时旧连接不得交付。
            if *stopped.borrow() || self.current_generation()? != generation {
                drop(peers);
                drop(pipe);
                return Err(DshError::new(codes::IPC_STATE, "named pipe stopped"));
            }
            let (connection, tasks) = PipeConnection::start(pipe, pid, track);
            if let Some(peers) = &mut peers {
                peers.retain(|peer| !peer.is_finished());
                peers.push(tasks);
            }
            Ok(Box::new(connection) as Box<dyn IpcClientConnection>)
        })
    }
}

struct PipeTasks {
    stop: watch::Sender<bool>,
    io: [Option<JoinHandle<()>>; 2],
}

impl PipeTasks {
    fn is_finished(&self) -> bool {
        self.io.iter().flatten().all(JoinHandle::is_finished)
    }

    async fn wait(&mut self) {
        for task in &mut self.io {
            if let Some(join) = task.as_mut() {
                // 以可变借用等待，若关闭 future 被取消，仍保留未完成的句柄。
                let _ = join.await;
                *task = None;
            }
        }
    }
}

struct PipeForTasks {
    pipe: NamedPipeServer,
    cancel_pending_io: bool,
}

impl Drop for PipeForTasks {
    fn drop(&mut self) {
        if self.cancel_pending_io {
            // SAFETY: 两个 split half 都已释放，句柄仍由 self.pipe 持有。Mio 的
            // Drop 会取消 read/connect，但不会取消可能被客户端阻塞的 write。
            let _ = unsafe { CancelIoEx(HANDLE(self.pipe.as_raw_handle()), None) };
        }
    }
}

impl AsyncRead for PipeForTasks {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.pipe).poll_read(cx, buf)
    }
}

impl AsyncWrite for PipeForTasks {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.pipe).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.pipe).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.pipe).poll_shutdown(cx)
    }
}

type WriteRequest = (String, oneshot::Sender<Result<(), DshError>>);
struct PipeConnection {
    peer: PeerOsIdentity,
    incoming: tokio::sync::Mutex<mpsc::Receiver<Result<String, DshError>>>,
    outgoing: mpsc::Sender<WriteRequest>,
    stop: watch::Sender<bool>,
    closed: Arc<AtomicBool>,
}

impl PipeConnection {
    fn start(pipe: NamedPipeServer, pid: u32, cancel_pending_io: bool) -> (Self, PipeTasks) {
        let (in_tx, incoming) = mpsc::channel(32);
        let (outgoing, mut out_rx) = mpsc::channel::<WriteRequest>(32);
        let (stop, mut read_stop) = watch::channel(false);
        let mut write_stop = stop.subscribe();
        let write_abort = stop.clone();
        let (ended, mut peer_ended) = watch::channel(false);
        let closed = Arc::new(AtomicBool::new(false));
        let read_closed = Arc::clone(&closed);
        let write_closed = Arc::clone(&closed);
        let (mut reader, mut writer) = tokio::io::split(PipeForTasks {
            pipe,
            cancel_pending_io,
        });
        let read = tokio::spawn(async move {
            let mut pending = Vec::<u8>::new();
            let mut chunk = [0u8; 8192];
            'read: loop {
                let result = tokio::select! {
                    _ = read_stop.changed() => break,
                    result = reader.read(&mut chunk) => result,
                };
                match result {
                    Ok(0) => break,
                    Ok(n) => {
                        pending.extend_from_slice(&chunk[..n]);
                        while let Some(end) = pending.iter().position(|b| *b == b'\n') {
                            let mut line: Vec<u8> = pending.drain(..=end).collect();
                            line.pop();
                            if line.last() == Some(&b'\r') {
                                line.pop();
                            }
                            if line.len() > MAX_FRAME_BYTES {
                                break 'read;
                            }
                            if line.is_empty() {
                                continue;
                            }
                            let frame = String::from_utf8(line)
                                .map_err(|e| ipc_error("decode named pipe frame", e));
                            let sent = tokio::select! {
                                result = in_tx.send(frame) => result.is_ok(),
                                _ = read_stop.changed() => false,
                            };
                            if !sent {
                                break 'read;
                            }
                        }
                        if pending.len() > MAX_FRAME_BYTES + 1 {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            read_closed.store(true, Ordering::Release);
            ended.send_replace(true);
        });
        let write = tokio::spawn(async move {
            loop {
                let message = tokio::select! {
                    _ = write_stop.changed() => break,
                    _ = peer_ended.changed() => break,
                    message = out_rx.recv() => message,
                };
                let Some((line, reply)) = message else { break };
                let mut bytes = line.into_bytes();
                bytes.push(b'\n');
                let result = tokio::select! {
                    result = writer.write_all(&bytes) => result.map_err(|e| ipc_error("write named pipe", e)),
                    _ = write_stop.changed() => Err(DshError::new(codes::IPC_STATE, "named pipe closed")),
                    _ = peer_ended.changed() => Err(DshError::new(codes::IPC_STATE, "named pipe peer closed")),
                };
                let failed = result.is_err();
                let _ = reply.send(result);
                if failed {
                    break;
                }
            }
            write_closed.store(true, Ordering::Release);
            if !*peer_ended.borrow() {
                write_abort.send_replace(true);
            }
        });
        let tasks = PipeTasks {
            stop: stop.clone(),
            io: [Some(read), Some(write)],
        };
        (
            Self {
                peer: PeerOsIdentity { pid, uid: None },
                incoming: tokio::sync::Mutex::new(incoming),
                outgoing,
                stop,
                closed,
            },
            tasks,
        )
    }
}

impl IpcClientConnection for PipeConnection {
    fn peer_os(&self) -> PeerOsIdentity {
        self.peer.clone()
    }
    fn recv(&self) -> IpcFut<'_, Result<String, DshError>> {
        Box::pin(async move {
            let mut stop = self.stop.subscribe();
            let mut incoming = self.incoming.lock().await;
            if *stop.borrow() {
                return Err(DshError::new(codes::IPC_STATE, "named pipe closed"));
            }
            if let Ok(frame) = incoming.try_recv() {
                return frame;
            }
            if self.is_closed() {
                return Err(DshError::new(codes::IPC_STATE, "named pipe closed"));
            }
            tokio::select! {
                frame = incoming.recv() => frame.unwrap_or_else(|| Err(DshError::new(codes::IPC_STATE, "named pipe closed"))),
                _ = stop.changed() => Err(DshError::new(codes::IPC_STATE, "named pipe closed")),
            }
        })
    }
    fn send(&self, frame: &str) -> IpcFut<'_, Result<(), DshError>> {
        if frame.len() > MAX_FRAME_BYTES || frame.contains('\n') {
            return Box::pin(async {
                Err(DshError::new(codes::IPC_STATE, "invalid named pipe frame"))
            });
        }
        let frame = frame.to_owned();
        Box::pin(async move {
            if self.is_closed() {
                return Err(DshError::new(codes::IPC_STATE, "named pipe closed"));
            }
            let (reply, wait) = oneshot::channel();
            self.outgoing
                .send((frame, reply))
                .await
                .map_err(|e| ipc_error("queue named pipe frame", e))?;
            wait.await
                .map_err(|e| ipc_error("await named pipe write", e))?
        })
    }
    fn close(self: Arc<Self>) {
        self.closed.store(true, Ordering::Release);
        self.stop.send_replace(true);
    }
    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }
}
