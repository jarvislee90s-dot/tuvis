//! 测试专用合成 OpenCode 服务，不能用于真实会话。
mod data;
mod modes;
mod protocol;

#[tokio::main(flavor = "multi_thread", worker_threads = 4)]
async fn main() {
    let mut args = std::env::args().skip(1);
    let mode = args.next().expect("fixture mode");
    let root = std::env::current_dir().unwrap().canonicalize().unwrap();
    match mode.as_str() {
        modes::SCOPE_SERVE_MODE => {
            assert!(args.next().is_none());
            protocol::service(root).await;
        }
        modes::SCOPE_REPLACE_MODE => {
            let version = match args.next().as_deref() {
                Some("2.6.6") => "2.6.6",
                Some("different") => "different",
                _ => panic!("unsupported replacement fixture version"),
            };
            assert!(args.next().is_none());
            protocol::replacement_service(root, version).await;
        }
        _ => panic!("unsupported fixture mode"),
    }
}
