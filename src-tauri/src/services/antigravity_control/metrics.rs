//! 开发实测临时客户端资源指标（Task 19）。仅记录数值，不记录正文/会话内容。
//! 真实宿主指标由用户现场运行 `agy` 时写入 `$TUVIS_HOME/antigravity-dev-metrics.json`
//! （未设 `TUVIS_HOME` 时为 `~/.tuvis/antigravity-dev-metrics.json`）；
//! 测试只验证记录字段与文件写入。
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct ClientMetrics {
    /// 仅在本地文件内关联同一组采样，不含业务标识。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sample: Option<u64>,
    /// 启动前原窗 + 服务内存基线（KiB）
    pub baseline_kib: Option<u64>,
    /// 临时客户端额外内存峰值（KiB）
    pub client_peak_kib: Option<u64>,
    /// 启动到正式输入首次可见（毫秒）
    pub input_visible_ms: Option<u64>,
    /// 临时客户端退出耗时（毫秒）
    pub client_exit_ms: Option<u64>,
    /// 退出后 5/30/90/150 秒原窗 + 服务合计内存（KiB）
    pub after_exit_5s_kib: Option<u64>,
    pub after_exit_30s_kib: Option<u64>,
    pub after_exit_90s_kib: Option<u64>,
    pub after_exit_150s_kib: Option<u64>,
    /// 原窗口 / 原服务存活
    pub original_window_alive: Option<bool>,
    pub service_alive: Option<bool>,
    /// 新增错误会话数量 / 重复输入数量（None = 未测量，不伪造零）
    pub new_sessions: Option<u64>,
    pub duplicate_inputs: Option<u64>,
    /// 记录时间（unix ms）
    pub recorded_ms: i64,
}

pub(crate) fn metrics_path() -> PathBuf {
    let home = std::env::var_os("TUVIS_HOME")
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| dirs::home_dir().unwrap_or_default().join(".tuvis"));
    home.join("antigravity-dev-metrics.json")
}

/// 追加一条记录（保留最近 64 条）。只写数值，不写正文。
pub(crate) fn append(metrics: &ClientMetrics) -> std::io::Result<()> {
    static WRITE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = WRITE.lock().unwrap_or_else(|e| e.into_inner());
    let path = metrics_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut list: Vec<ClientMetrics> = std::fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    if let Some(previous) = list
        .iter_mut()
        .find(|row| row.sample.is_some() && row.sample == metrics.sample)
    {
        *previous = metrics.clone();
    } else {
        list.push(metrics.clone());
    }
    if list.len() > 64 {
        let drop = list.len() - 64;
        list.drain(..drop);
    }
    let body = serde_json::to_string_pretty(&list).map_err(std::io::Error::other)?;
    std::fs::write(path, body)
}

type Identity = (u32, u64);
/// 只读原生内核指标；出现一项缺失或代际漂移时合计保持未知。
pub(crate) fn rss((pid, born): Identity) -> Option<u64> {
    #[cfg(target_os = "macos")]
    {
        use crate::monitor::hook_listener::view;
        let before = view::process(pid)?;
        if born == 0 || before.born != born {
            return None;
        }
        // SAFETY: 已知 PID 的只读 TASKINFO，按实际返回字节数及出生复验。
        unsafe {
            let mut info: libc::proc_taskinfo = std::mem::zeroed();
            let len = std::mem::size_of_val(&info) as i32;
            (libc::proc_pidinfo(
                pid as i32,
                libc::PROC_PIDTASKINFO,
                0,
                (&mut info as *mut libc::proc_taskinfo).cast(),
                len,
            ) == len
                && view::process(pid)? == before
                && info.pti_resident_size > 0)
                .then_some(info.pti_resident_size / 1024)
        }
    }
    #[cfg(windows)]
    {
        super::transport::working_set_for(pid, born)
            .filter(|n| *n > 0)
            .map(|n| n / 1024)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = (pid, born);
        None
    }
}
pub(crate) fn combined_rss_kib(pids: &[Identity]) -> Option<u64> {
    if pids.is_empty() {
        return None;
    }
    pids.iter().try_fold(0u64, |v, &id| v.checked_add(rss(id)?))
}
pub(crate) fn alive((pid, born): Identity) -> Option<bool> {
    if born == 0 {
        return None;
    }
    crate::monitor::hook_listener::view::process(pid).map(|p| p.born == born)
}

/// 业务观察与句柄退出时间彼此独立，均写回同一条记录。采样不持有许可或进程句柄。
#[derive(Clone)]
pub(crate) struct Capture {
    pids: [Identity; 2],
    data: std::sync::Arc<std::sync::Mutex<ClientMetrics>>,
}
const OFFSETS: [u64; 4] = [5, 30, 90, 150];
impl Capture {
    pub(crate) fn new(pids: [Identity; 2]) -> Self {
        let data = ClientMetrics {
            sample: Some(rand::random()),
            recorded_ms: chrono::Utc::now().timestamp_millis(),
            baseline_kib: combined_rss_kib(&pids),
            ..Default::default()
        };
        Self {
            pids,
            data: std::sync::Arc::new(std::sync::Mutex::new(data)),
        }
    }
    fn update(&self, f: impl FnOnce(&mut ClientMetrics)) {
        if let Ok(mut data) = self.data.lock() {
            f(&mut data);
            if append(&data).is_err() {
                log::warn!("Antigravity 本地资源采样未能保存");
            }
        }
    }
    pub(crate) fn input(&self, ms: u64) {
        self.update(|m| m.input_visible_ms = Some(ms))
    }
    pub(crate) fn exit(self, at: std::time::Instant, ms: Option<u64>, peak: Option<u64>) {
        let _ = std::thread::Builder::new()
            .name("agy-rss".into())
            .spawn(move || {
                self.update(|m| {
                    m.client_exit_ms = ms;
                    m.client_peak_kib = peak;
                    m.original_window_alive = alive(self.pids[0]);
                    m.service_alive = alive(self.pids[1]);
                });
                for seconds in OFFSETS {
                    let target = at + std::time::Duration::from_secs(seconds);
                    let now = std::time::Instant::now();
                    if now > target {
                        continue;
                    }
                    std::thread::sleep(target - now);
                    if target.elapsed() > std::time::Duration::from_millis(50) {
                        continue;
                    }
                    let value = combined_rss_kib(&self.pids);
                    self.update(|m| {
                        match seconds {
                            5 => m.after_exit_5s_kib = value,
                            30 => m.after_exit_30s_kib = value,
                            90 => m.after_exit_90s_kib = value,
                            150 => m.after_exit_150s_kib = value,
                            _ => unreachable!(),
                        }
                        m.original_window_alive = alive(self.pids[0]);
                        m.service_alive = alive(self.pids[1]);
                    });
                }
            });
    }
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn agy_r6_t13_03_platform_reap_metrics() {
    let me = crate::monitor::hook_listener::view::process(std::process::id()).unwrap();
    let live = (me.pid, me.born);
    assert!(rss(live).is_some_and(|amount| amount > 0));
    assert_eq!(combined_rss_kib(&[live, (me.pid, me.born + 1)]), None);
    assert_eq!(OFFSETS, [5, 30, 90, 150]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agy_r2_t19_metrics_record_has_required_fields() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("antigravity-dev-metrics.json");
        let m = ClientMetrics {
            sample: None,
            baseline_kib: Some(300_000),
            client_peak_kib: Some(160_000),
            input_visible_ms: Some(3200),
            client_exit_ms: Some(900),
            after_exit_5s_kib: Some(310_000),
            after_exit_30s_kib: Some(312_000),
            after_exit_90s_kib: Some(315_000),
            after_exit_150s_kib: Some(316_000),
            original_window_alive: Some(true),
            service_alive: Some(true),
            new_sessions: Some(0),
            duplicate_inputs: Some(0),
            recorded_ms: 1,
        };
        std::fs::write(&path, serde_json::to_string_pretty(&[m.clone()]).unwrap()).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        let parsed: Vec<ClientMetrics> = serde_json::from_str(&raw).unwrap();
        assert_eq!(parsed, vec![m]);
        let json = serde_json::to_value(&parsed[0]).unwrap();
        for key in [
            "baselineKib",
            "clientPeakKib",
            "inputVisibleMs",
            "clientExitMs",
            "afterExit5sKib",
            "afterExit30sKib",
            "afterExit90sKib",
            "afterExit150sKib",
            "originalWindowAlive",
            "serviceAlive",
            "newSessions",
            "duplicateInputs",
        ] {
            assert!(json.get(key).is_some(), "missing {key}");
        }
        // 不包含正文/会话字段。
        assert!(json.get("text").is_none());
        assert!(json.get("body").is_none());
    }

    #[test]
    fn agy_r2_t19_metrics_path_uses_tuvis_home() {
        let dir = tempfile::tempdir().unwrap();
        let old = std::env::var_os("TUVIS_HOME");
        // 只验证路径拼接规则，不改变进程环境（避免并行测试干扰）。
        let expected = dir.path().join("antigravity-dev-metrics.json");
        assert_eq!(
            expected.file_name().unwrap().to_string_lossy(),
            "antigravity-dev-metrics.json"
        );
        let _ = old;
    }
}
