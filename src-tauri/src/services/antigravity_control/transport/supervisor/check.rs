//! 父方的最终慢观察在两次快照之间。只交接固定位置文件的修订，不传可执行路径或环境。
use super::*;
use crate::monitor::{
    antigravity::{statusline, transcript},
    hook_listener,
};
#[derive(serde::Serialize, serde::Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Pins {
    frame: String,
    record: String,
    settings: String,
    install: String,
    stage: String,
}
pub(super) fn pins(window: (u32, u64), root: &str, config: &ConfigRoot) -> Option<Pins> {
    let home = app_data_home();
    let events = hook_listener::default_events_dir();
    let dir = config.config_dir()?;
    let frame = events.join(view::view_slot(window.0, window.1)?);
    if frame.with_extension("blocked").try_exists().ok()? {
        return None;
    }
    let record = transcript::file(&dir, root).ok()??;
    let pin = |path: &std::path::Path| receipt::revision(&home, path);
    Some(Pins {
        frame: pin(&frame)?,
        record: receipt::revision(&dir, &record)?,
        settings: pin(&statusline::statusline_config_path(&home))?,
        install: pin(&view::install_record_file(&events))?,
        stage: pin(&view::window_stage_file(&events, window.0, window.1))?,
    })
}
// 共同内核时基仅在本次父子交接使用，不以系统墙钟或 Rust Instant 的内存表示跨进程推断。
pub(super) fn tick_ms() -> Option<u64> {
    #[cfg(target_os = "macos")]
    {
        let mut t = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut t) } != 0 {
            return None;
        }
        Some(t.tv_sec as u64 * 1000 + t.tv_nsec as u64 / 1_000_000)
    }
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetTickCount64() -> u64;
        }
        Some(unsafe { GetTickCount64() })
    }
}

/// 交接期间所有已连接宿主的当前帧。慢连接查询、内容解码在门外，门内只查身份与文件修订。
pub(super) struct Peers(Vec<(u32, u64, String)>);
impl Peers {
    pub(super) fn observe(req: &Request) -> Option<Self> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .ok()?;
        let clients =
            runtime.block_on(crate::services::antigravity_control::peer::delivery_peers(
                req.endpoint,
                req.service.0,
                req.window.0,
            ))?;
        let mut entries = Vec::new();
        let events = hook_listener::default_events_dir();
        for pid in clients {
            if pid == req.window.0 {
                continue;
            }
            let p = view::process(pid)?;
            let frame = events.join(view::view_slot(pid, p.born)?);
            let revision = receipt::revision(&app_data_home(), &frame)?;
            let value = view::read(&frame)?;
            if value["born"].as_u64()? != p.born
                || value["pid"].as_u64()? != u64::from(pid)
                || value["configRootIdentity"].as_str()? != req.config
                || value["frame"]["conversationId"].as_str()? == req.root
            {
                return None;
            }
            entries.push((pid, p.born, revision));
        }
        Some(Self(entries))
    }
    pub(super) fn current(&self) -> bool {
        self.0.iter().all(|(pid, born, rev)| {
            let Some(name) = view::view_slot(*pid, *born) else {
                return false;
            };
            let path = hook_listener::default_events_dir().join(name);
            view::process(*pid).is_some_and(|p| p.born == *born)
                && matches!(path.with_extension("blocked").try_exists(), Ok(false))
                && receipt::revision(&app_data_home(), &path).as_ref() == Some(rev)
        })
    }
}
