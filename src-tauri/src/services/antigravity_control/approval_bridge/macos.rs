//! 只查这条连接、对应进程和返回管道；不枚举历史或读取进程环境。
use super::{directory_key, Identity};
use std::{
    fs::{self, File},
    mem::{size_of, size_of_val, zeroed},
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt},
        io::AsRawFd,
    },
    path::{Path, PathBuf},
};
use tokio::net::{UnixListener, UnixStream};

pub(super) type Server = UnixStream;
pub(super) type Client = UnixStream;

pub(crate) struct Listener {
    socket: UnixListener,
    path: PathBuf,
    inode: u64,
    _lock: File,
}
fn endpoint() -> Option<PathBuf> {
    // 开发目录的摘要只是寻址信息，不能充当凭据。
    let dir = PathBuf::from(format!(
        "/private/tmp/tuvis-ag-{}-{}",
        unsafe { libc::geteuid() },
        directory_key()?
    ));
    match fs::DirBuilder::new().mode(0o700).create(&dir) {
        Ok(()) => (),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
        _ => return None,
    }
    let m = dir.symlink_metadata().ok()?;
    (m.is_dir() && m.uid() == unsafe { libc::geteuid() } && m.mode() & 0o777 == 0o700)
        .then(|| dir.join("ipc"))
}
impl Listener {
    pub(crate) fn bind() -> Option<Self> {
        let path = endpoint()?;
        let lock = File::options()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path.with_extension("lock"))
            .ok()?;
        if !lock.metadata().ok()?.is_file() {
            return None;
        }
        lock.try_lock().ok()?;
        if let Ok(m) = path.symlink_metadata() {
            if !m.file_type().is_socket() || m.uid() != unsafe { libc::geteuid() } {
                return None;
            }
            fs::remove_file(&path).ok()?;
        }
        let socket = UnixListener::bind(&path).ok()?;
        let inode = path.symlink_metadata().ok()?.ino();
        Some(Self {
            socket,
            path,
            inode,
            _lock: lock,
        })
    }
    pub(super) async fn next(&mut self) -> Option<Server> {
        Some(self.socket.accept().await.ok()?.0)
    }
}
impl Drop for Listener {
    fn drop(&mut self) {
        if self
            .path
            .symlink_metadata()
            .is_ok_and(|m| m.file_type().is_socket() && m.ino() == self.inode)
        {
            let _ = fs::remove_file(&self.path);
        }
    }
}
pub(super) async fn connect() -> Option<Client> {
    UnixStream::connect(endpoint()?).await.ok()
}
pub(super) fn peer(socket: &UnixStream) -> Option<u32> {
    let cred = socket.peer_cred().ok()?;
    (cred.uid() == unsafe { libc::geteuid() }).then_some(())?;
    cred.pid()?.try_into().ok()
}

pub(super) fn identify(pid: u32) -> Option<Identity> {
    let pid_i = pid.try_into().ok()?;
    // SAFETY: 固定 ABI 结构与可写缓冲，只有返回长度完整才继续。
    let mut info: libc::proc_bsdinfo = unsafe { zeroed() };
    let n = size_of_val(&info) as i32;
    let count = unsafe {
        libc::proc_pidinfo(
            pid_i,
            libc::PROC_PIDTBSDINFO,
            0,
            (&mut info as *mut libc::proc_bsdinfo).cast(),
            n,
        )
    };
    if count != n
        || info.pbi_pid != pid
        || info.pbi_uid != unsafe { libc::geteuid() }
        || info.pbi_start_tvsec == 0
    {
        return None;
    }
    let mut path = [0u8; 4096];
    let len = unsafe { libc::proc_pidpath(pid_i, path.as_mut_ptr().cast(), path.len() as u32) };
    if len <= 0 || len as usize >= path.len() {
        return None;
    }
    let exe = PathBuf::from(std::ffi::OsStr::from_bytes(&path[..len as usize]));
    let file = exe.symlink_metadata().ok()?;
    if !file.is_file() || file.mode() & 0o022 != 0 || !mapped(pid_i, &file) {
        return None;
    }
    Some(Identity {
        pid,
        born: info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec,
        parent: info.pbi_ppid,
        exe,
        stamp: (file.dev(), file.ino(), file.ctime(), file.ctime_nsec()),
    })
}

// sys/proc_info.h 的 proc_regionwithpathinfo。首个可执行映射必须是该文件本身。
// 只取内核报告的映射和 vnode，不读取目标进程内存。
#[repr(C)]
struct Region {
    protection: u32,
    _head: [u32; 3],
    offset: u64,
    _fields: [u32; 14],
    address: u64,
    size: u64,
    vnode: libc::vnode_info_path,
}
fn mapped(pid: i32, file: &fs::Metadata) -> bool {
    let mut start = 0;
    for _ in 0..32 {
        let mut r: Region = unsafe { zeroed() };
        let n = size_of_val(&r) as i32;
        // SAFETY: PROC_PIDREGIONPATHINFO=8，结构、长度均按系统头文件定义。
        if unsafe { libc::proc_pidinfo(pid, 8, start, (&mut r as *mut Region).cast(), n) } != n {
            return false;
        }
        if r.protection & 4 != 0 {
            let st = r.vnode.vip_vi.vi_stat;
            return st.vst_ino == file.ino() && u64::from(st.vst_dev) == file.dev();
        }
        start = r.address.saturating_add(r.size);
    }
    false
}

#[repr(C)]
struct Pipe {
    _file_info: [u64; 3],
    _stat: libc::vinfo_stat,
    handle: u64,
    other: u64,
    _status: [i32; 2],
}
fn pipe(pid: i32, fd: i32) -> Option<Pipe> {
    let mut p: Pipe = unsafe { zeroed() };
    let n = size_of_val(&p) as i32;
    // SAFETY: PROC_PIDFDPIPEINFO=6，检查精确大小，不读取管道内容。
    let got = unsafe { libc::proc_pidfdinfo(pid, fd, 6, (&mut p as *mut Pipe).cast(), n) };
    (got == n && p.handle != 0).then_some(p)
}
pub(super) fn returns_to(helper: u32, source: u32) -> bool {
    let Some(out) = pipe(helper as i32, 1) else {
        return false;
    };
    let mut fds = vec![
        libc::proc_fdinfo {
            proc_fd: 0,
            proc_fdtype: 0
        };
        4096
    ];
    let n = size_of_val(fds.as_slice()) as i32;
    // SAFETY: 固定上限，溢出或条目不完整不接受。
    let got = unsafe {
        libc::proc_pidinfo(
            source as i32,
            libc::PROC_PIDLISTFDS,
            0,
            fds.as_mut_ptr().cast(),
            n,
        )
    };
    let size = size_of::<libc::proc_fdinfo>();
    if got <= 0 || got >= n || !(got as usize).is_multiple_of(size) {
        return false;
    }
    fds[..got as usize / size].iter().any(|fd| {
        fd.proc_fdtype == libc::PROX_FDTYPE_PIPE as u32
            && pipe(source as i32, fd.proc_fd)
                .is_some_and(|p| out.other != 0 && p.other == out.handle && p.handle == out.other)
    })
}
pub(super) fn shell(path: &Path) -> bool {
    path == Path::new("/bin/sh")
}
pub(super) fn pipe_input() -> bool {
    std::io::stdin().as_raw_fd() == 0 && pipe(std::process::id() as i32, 0).is_some()
}
pub(super) use peer as client_pid;
pub(super) use peer as server_pid;
// 小于 PIPE_BUF 的单次非阻塞写。避免已过期的决定滞留在 stdout 用户态缓冲。
pub(super) fn write_output(bytes: &[u8]) -> Option<()> {
    // SAFETY: 只操作本进程的标准输出描述符，写入长度取自活切片。
    unsafe {
        let flags = libc::fcntl(1, libc::F_GETFL);
        if flags < 0 || libc::fcntl(1, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
            return None;
        }
        (libc::write(1, bytes.as_ptr().cast(), bytes.len()) == bytes.len() as isize).then_some(())
    }
}
