//! T5/T4 候选回环资源自检（窄集成测试目标）。
//!
//! 启动器 `-CheckOnly` 的最终门禁：在临时回环端口装配与生产同源的
//! `/m` + 静态 fallback（`candidate_selfcheck_app`），逐字节核对实际返回的
//! 入口 HTML / 入口 JS / CSS 与 `artifact.json` 的 `mobile` 表 SHA-256。
//!
//! 两个测试入口共用同一生产解析/装配核，只以环境变量与测试名区分候选：
//! * `candidate_loopback_assets_match_manifest`（UIA 候选，`TUVIS_UIA_CANDIDATE_MANIFEST`）；
//! * `native_queue_candidate_loopback_assets_match_manifest`（原生队列 phase1 候选，
//!   `TUVIS_NQ_CANDIDATE_MANIFEST`）。
//!
//! 这里刻意不编译 `--lib` 测试目标：`cargo test --exact` 只过滤执行，仍会编译
//! 整个 lib 单元测试目标，在 Windows 证据构建上曾两次 OOM。本目标只链接
//! 普通 lib 产物，配合 `CARGO_BUILD_JOBS=1` / `CARGO_PROFILE_*_DEBUG=0`
//! 降低峰值内存。
//!
//! 只在 `candidate-selfcheck` 特性下编译（`[[test]] required-features`）。
//! 缺清单、缺 mobile 文件表、资源被替换（哈希不符）或入口 JS/CSS 被 HTML
//! fallback 顶替都必须让本测试失败；启动器按测试名 `--exact` 分别运行。

use sha2::{Digest, Sha256};

// 断言失败时也关闭监听，避免异步任务继续持有端口。
struct ServerTask(tokio::task::JoinHandle<()>);
impl Drop for ServerTask {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn check_asset(
    client: &reqwest::Client,
    base: &str,
    url: &str,
    path: &str,
    mobile: &serde_json::Map<String, serde_json::Value>,
    content_type: &str,
) -> Vec<u8> {
    let expected = mobile
        .get(path)
        .and_then(|value| value.as_str())
        .unwrap_or_else(|| panic!("manifest mobile 缺少 SHA-256: {path}"));
    let response = client
        .get(format!("{base}{url}"))
        .send()
        .await
        .expect("HTTP 请求失败");
    assert_eq!(response.status(), reqwest::StatusCode::OK, "{url}");
    let actual_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_owned();
    assert!(
        actual_type.contains(content_type),
        "{url} Content-Type={actual_type}"
    );
    let bytes = response.bytes().await.expect("读取 HTTP 正文失败").to_vec();
    assert!(!bytes.is_empty(), "{url} 返回空正文");
    let digest: String = Sha256::digest(&bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    println!(
        "SELF_CHECK_URL={base}{url} BYTES={} SHA256={digest}",
        bytes.len()
    );
    assert_eq!(
        digest,
        expected.to_ascii_lowercase(),
        "{url} SHA-256 不匹配 {path}"
    );
    bytes
}

/// 同一生产装配核：读清单 → 回环 serve → 逐字节核对 /m、入口 JS 与 CSS。
async fn assert_assets_match_manifest(manifest_env: &str) {
    let manifest_path = std::env::var_os(manifest_env)
        .unwrap_or_else(|| panic!("必须设置 {manifest_env} 指向 artifact.json"));
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(manifest_path).expect("无法读取候选 artifact.json"))
            .expect("候选 artifact.json 不是有效 JSON");
    let mobile = manifest
        .get("mobile")
        .and_then(|value| value.as_object())
        .expect("候选 artifact.json 缺少 mobile 文件表");
    println!(
        "SELF_CHECK_BUILD_ID={} PROPOSED_PORT={} MANIFEST_ENV={manifest_env}",
        manifest["buildId"], manifest["proposedPort"]
    );

    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .expect("无法绑定回环临时端口");
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = multi_agents_manager_lib::remote::server::candidate_selfcheck_app();
    let _server = ServerTask(tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .expect("回环服务失败");
    }));
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let html = check_asset(&client, &base, "/m", "mobile.html", mobile, "text/html").await;
    let html_text = std::str::from_utf8(&html).expect("mobile.html 不是 UTF-8");
    let references: Vec<&str> = html_text
        .split(['"', '\''])
        .filter(|part| part.starts_with("/m/assets/"))
        .collect();
    let js = references
        .iter()
        .copied()
        .find(|url| url.ends_with(".js"))
        .expect("mobile.html 缺少 /m/assets/ 入口 JS 引用");
    let js_body = check_asset(&client, &base, js, &js[3..], mobile, "javascript").await;
    assert_ne!(html, js_body, "入口 JS 返回了 HTML fallback");
    let css = references
        .iter()
        .copied()
        .find(|url| url.ends_with(".css"))
        .expect("mobile.html 缺少 /m/assets/ CSS 引用");
    let css_body = check_asset(&client, &base, css, &css[3..], mobile, "text/css").await;
    assert_ne!(html, css_body, "CSS 返回了 HTML fallback");
}

#[tokio::test]
async fn candidate_loopback_assets_match_manifest() {
    assert_assets_match_manifest("TUVIS_UIA_CANDIDATE_MANIFEST").await;
}

/// 原生队列 phase1 候选的同一回环核对；启动器只按这个名字 `--exact` 运行。
/// 与 UIA 候选共用资产装配核，但清单环境变量、启动器判定与 check 记录独立，
/// 不得用旧 UIA 自检记录代签。
#[tokio::test]
async fn native_queue_candidate_loopback_assets_match_manifest() {
    assert_assets_match_manifest("TUVIS_NQ_CANDIDATE_MANIFEST").await;
}
