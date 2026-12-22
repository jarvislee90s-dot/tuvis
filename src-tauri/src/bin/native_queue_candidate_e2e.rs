//! 原生队列隔离回环测试宿主，不连接真实 Codex。

#[cfg(all(not(debug_assertions), feature = "native-queue-e2e"))]
compile_error!("native-queue-e2e 仅允许 debug 测试宿主");

#[cfg(all(windows, feature = "native-queue-e2e", debug_assertions))]
#[tokio::main]
async fn main() {
    if let Err(error) = multi_agents_manager_lib::remote::native_queue_e2e_host::run().await {
        eprintln!("NQ_E2E_FATAL {error}");
        std::process::exit(1);
    }
}

#[cfg(not(all(windows, feature = "native-queue-e2e", debug_assertions)))]
#[cfg(not(all(not(debug_assertions), feature = "native-queue-e2e")))]
fn main() {
    eprintln!("native_queue_candidate_e2e requires Windows debug and --features native-queue-e2e");
    std::process::exit(2);
}
