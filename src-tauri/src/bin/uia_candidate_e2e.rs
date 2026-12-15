//! T5 5.4 同候选回环宿主（测试专用 bin）。
//!
//! 由 `--features uia-e2e` 门控构建；真实候选 exe 与发行构建都不会包含它。
//! 启动后打印一行 `E2E_READY {...}` 并保持运行，直到进程被终止。
//!
//! 必需环境：
//! * `TUVIS_HOME`：临时数据根（必须与真实主目录隔离）；
//! * `TUVIS_UIA_E2E_SCENARIO`：`w4` / `w1` / `w2`（缺省 `w1`）；
//! * `TUVIS_UIA_E2E_PORT`：回环端口（缺省 19500）。
//!
//! 本进程不启动真实 Codex、不读 `~/.codex`、不碰真实配对库。

#[cfg(all(windows, feature = "uia-e2e"))]
#[tokio::main]
async fn main() {
    if let Err(error) = multi_agents_manager_lib::remote::e2e_host::run().await {
        eprintln!("E2E_FATAL {error}");
        std::process::exit(1);
    }
}

#[cfg(not(all(windows, feature = "uia-e2e")))]
fn main() {
    eprintln!("uia_candidate_e2e requires Windows and --features uia-e2e");
    std::process::exit(2);
}
