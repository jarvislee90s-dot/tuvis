//! 临时客户端私有终端。输入端只持有，排空与关闭分属两个短时线程。
use std::{
    ffi::c_void,
    fs::File,
    io,
    mem::size_of,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    sync::mpsc,
    thread,
};
use windows::{
    core::{s, w, HRESULT},
    Win32::{
        Foundation::HANDLE,
        System::{
            Console::{COORD, HPCON},
            LibraryLoader::{GetModuleHandleW, GetProcAddress},
            Pipes::CreatePipe,
            Threading::*,
        },
    },
};

type Create = unsafe extern "system" fn(COORD, HANDLE, HANDLE, u32, *mut HPCON) -> HRESULT;
type Close = unsafe extern "system" fn(HPCON);

fn api() -> io::Result<(Create, Close)> {
    let unavailable = || io::Error::new(io::ErrorKind::Unsupported, "ConPTY unavailable");
    // SAFETY: kernel32 在进程全程保持加载。按 SDK 的确切 ABI 解析，老系统无导出即关闭能力。
    unsafe {
        let module = GetModuleHandleW(w!("kernel32.dll")).map_err(|_| unavailable())?;
        let create = GetProcAddress(module, s!("CreatePseudoConsole")).ok_or_else(unavailable)?;
        let close = GetProcAddress(module, s!("ClosePseudoConsole")).ok_or_else(unavailable)?;
        Ok((
            std::mem::transmute::<unsafe extern "system" fn() -> isize, Create>(create),
            std::mem::transmute::<unsafe extern "system" fn() -> isize, Close>(close),
        ))
    }
}

fn pipe() -> io::Result<(OwnedHandle, OwnedHandle)> {
    let (mut read, mut write) = (HANDLE::default(), HANDLE::default());
    // SAFETY: 无继承权限，成功时两端各交给一个 OwnedHandle。
    unsafe {
        CreatePipe(&mut read, &mut write, None, 0)?;
        Ok((
            OwnedHandle::from_raw_handle(read.0),
            OwnedHandle::from_raw_handle(write.0),
        ))
    }
}

// ConPTY 侧的本地副本只保留到 CreateProcessW 返回，取消准备也会自动释放。
pub(super) struct StartupPipes {
    _reader: OwnedHandle,
    _writer: OwnedHandle,
    #[cfg(test)]
    pub(super) lifetime: std::sync::Arc<()>,
}

pub(super) struct Console {
    handle: HPCON,
    _input: OwnedHandle,
    _lifetime: mpsc::Sender<()>,
    #[cfg(test)]
    pub(super) threads: std::sync::Weak<()>,
}

impl Console {
    pub(super) fn new() -> io::Result<(Self, StartupPipes)> {
        let (create, close) = api()?;
        let (reader, input) = pipe()?;
        let (output, writer) = pipe()?;
        #[cfg(test)]
        let closing = std::sync::Arc::new(());
        #[cfg(test)]
        let draining = closing.clone();
        #[cfg(test)]
        let threads = std::sync::Arc::downgrade(&closing);
        thread::Builder::new()
            .name("agy-output".into())
            .spawn(move || {
                #[cfg(test)]
                let _thread = draining;
                let _ = io::copy(&mut File::from(output), &mut io::sink());
            })?;
        let mut handle = HPCON::default();
        // SAFETY: 同步管道两端在调用期间有效，flags=0 不继承光标。
        unsafe {
            create(
                COORD { X: 120, Y: 40 },
                HANDLE(reader.as_raw_handle()),
                HANDLE(writer.as_raw_handle()),
                0,
                &mut handle,
            )
            .ok()?;
        }
        let (lifetime, done) = mpsc::channel::<()>();
        // 旧版系统关闭可能阻塞。门外即创建独立的关闭责任者，所有错误路径同样收尾。
        if let Err(err) = thread::Builder::new()
            .name("agy-console".into())
            .spawn(move || {
                #[cfg(test)]
                let _thread = closing;
                let _ = done.recv();
                // SAFETY: 发送端只有一个，释放后不会再创建使用此终端的进程。
                unsafe {
                    close(handle);
                }
            })
        {
            // SAFETY: 关闭线程创建失败，尚未交出所有权。
            unsafe {
                close(handle);
            }
            return Err(err);
        }
        Ok((
            Self {
                handle,
                _input: input,
                _lifetime: lifetime,
                #[cfg(test)]
                threads,
            },
            StartupPipes {
                _reader: reader,
                _writer: writer,
                #[cfg(test)]
                lifetime: Default::default(),
            },
        ))
    }
}

// 用 usize 数组保证指针对齐。启动属性的借用不能跨过 CreateProcessW。
pub(super) struct Attributes(Vec<usize>);
impl Attributes {
    pub(super) fn new(console: &Console) -> io::Result<Self> {
        let mut bytes = 0;
        // SAFETY: 先查询长度，再初始化，只有成功后才取得需 Delete 的资源。
        unsafe {
            let _ = InitializeProcThreadAttributeList(None, 1, None, &mut bytes);
            if bytes == 0 {
                return Err(io::Error::last_os_error());
            }
            let mut storage = vec![0usize; bytes.div_ceil(size_of::<usize>())];
            let ptr = LPPROC_THREAD_ATTRIBUTE_LIST(storage.as_mut_ptr().cast());
            InitializeProcThreadAttributeList(Some(ptr), 1, None, &mut bytes)?;
            let attrs = Self(storage);
            UpdateProcThreadAttribute(
                ptr,
                0,
                PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
                Some(console.handle.0 as *const c_void),
                size_of::<HPCON>(),
                None,
                None,
            )?;
            Ok(attrs)
        }
    }
    pub(super) fn startup(&mut self) -> STARTUPINFOEXW {
        let mut startup = STARTUPINFOEXW::default();
        startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        startup.lpAttributeList = LPPROC_THREAD_ATTRIBUTE_LIST(self.0.as_mut_ptr().cast());
        startup
    }
}
impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: 成功初始化后缓冲不再扩容，唯一一次销毁。
        unsafe {
            DeleteProcThreadAttributeList(LPPROC_THREAD_ATTRIBUTE_LIST(self.0.as_mut_ptr().cast()))
        }
    }
}
