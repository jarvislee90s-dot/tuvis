fn main() {
    tauri_build::build();

    emit_candidate_asset_protocol_proof();
    compile_macos_libproc();

    #[cfg(windows)]
    {
        // tauri-build 只把应用清单（含 Common-Controls v6）链到 bins；lib 测试会经
        // 托盘代码导入 comctl32!TaskDialogIndirect，没有清单时裸 `cargo test --lib`
        // 会在加载期以 0xc0000139 失败。
        //
        // 注意：cargo 的 `rustc-link-arg-tests` 只作用于 tests/ 下的集成测试目标，
        // 不覆盖 `cargo test --lib` 的单元测试二进制（实测 cargo 1.100），所以这里
        // 必须用对所有目标生效的 `rustc-link-arg`。为避免 bins 上与应用清单在
        // 同一资源 type/name 上重复（cvtres CVT1100），这份副本使用语言中性
        // 的 LANGUAGE 0x00, 0x00：内容与应用清单逐字节一致，Windows 加载器按
        // 语言回退同样能取到它。
        let out_dir =
            std::path::PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR is set by cargo"));
        let resource = out_dir.join("resource.rc");
        if resource.exists() {
            let mut neutral_rc = b"LANGUAGE 0x00, 0x00\n".to_vec();
            neutral_rc
                .extend(std::fs::read(&resource).expect("read tauri-build generated resource.rc"));
            let neutral = out_dir.join("resource-neutral.rc");
            std::fs::write(&neutral, neutral_rc).expect("write neutral-language resource.rc");
            embed_resource::compile_for_everything(neutral, embed_resource::NONE)
                .manifest_required()
                .expect("compile Windows test manifest resource");
        }
    }
}

/// 两个受控 Windows 候选的 identifier（与 `candidate_guard` 中的运行时常量同值）。
///
/// 这里刻意写字面值而不是引用 `crate::`：build script 与 lib 是两个独立 crate，
/// 无法共享常量；两侧同一字面值由 `candidate_asset_protocol_tests` 交叉断言。
const CANDIDATE_IDENTIFIERS: [&str; 2] = [
    "com.jarvis.tuvis.windows-uia-candidate",
    "com.jarvis.tuvis.windows-codex-native-dev",
];

/// 为受控候选生成 **构建期** asset-protocol 装配证明。
///
/// ## 为什么需要这份证明
///
/// `tauri-utils` 的 `Config::features()` 把 `assetProtocol.enable` 当作**构建输入**
/// （`enable == true` → 要求 Cargo feature `protocol-asset`）。但同一版本
/// `tauri-codegen` 的 `impl ToTokens for AssetProtocolConfig` 只发出 `scope`，
/// 其余字段走 `..Default::default()`——因此 `generate_context!()` 嵌进运行时的
/// `assetProtocol.enable` **恒为 `false`**。运行时守卫若断言该字段，必然永远拒绝。
///
/// 裁决（2026-12-10）：把 `enable` 的证明移到**构建期**（此处，读的是本次有效合并
/// 配置，含 `TAURI_CONFIG` overlay），运行时只核对「本候选身份 + 实际 Context 的
/// scope 为字面空数组」。
///
/// ## 产物
///
/// `OUT_DIR/candidate_asset_protocol_proof.rs`，仅含一个常量：
/// `Some("<identifier>")` 表示本构建正是该候选；`None` 表示不是这两个候选之一。
/// 每次构建都重写，**不沿用上一轮文件**。
///
/// ## 失败处置
///
/// 已识别的候选若配置不合格（`enable != true` 或 `scope` 非字面空数组）→
/// `panic!` 让构建失败，**不生成 `None` 延到运行时**：错误候选不应产出一个
/// 看似构建成功、启动后才暴露的 PE。`None` 专门表示「不是这两个候选之一」。
fn emit_candidate_asset_protocol_proof() {
    use std::path::PathBuf;

    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR is set by cargo"));
    let proof_path = out_dir.join("candidate_asset_protocol_proof.rs");

    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os != "windows" {
        write_proof(&proof_path, None);
        return;
    }

    let manifest_dir = PathBuf::from(
        std::env::var_os("CARGO_MANIFEST_DIR").expect("Cargo must set CARGO_MANIFEST_DIR"),
    );
    let config_path = manifest_dir.join("tauri.conf.json");

    // 与两处 `generate_context!()` 相同的配置加载入口：同一基础文件、同一平台覆盖、
    // 同一份 `TAURI_CONFIG` 合并输入。注意这与「代码生成后的 Context 字段」不同，
    // 后者正是会丢 `enable` 的那一层。
    let (config, _config_parent) = tauri_codegen::get_config(&config_path)
        .unwrap_or_else(|error| panic!("candidate asset proof: cannot load Tauri config: {error}"));

    let identifier = config.identifier.clone();
    let is_candidate = CANDIDATE_IDENTIFIERS.contains(&identifier.as_str());
    if !is_candidate {
        write_proof(&proof_path, None);
        return;
    }

    let asset = &config.app.security.asset_protocol;
    // `scope` 必须恰为 `AllowedPaths([])`：对象形式（`{"allow":[]}`）反序列化成
    // `FsScope::Scope { .. }`，与 `Default` 不相等，因此会被这里拒掉。
    let scope_is_empty_list = asset.scope == Default::default();
    if !asset.enable || !scope_is_empty_list {
        panic!(
            "candidate asset proof: identifier {identifier} requires assetProtocol.enable == true \
             and scope == [] (got enable={}, scope={:?})",
            asset.enable, asset.scope
        );
    }

    // 只写两个固定字面值之一，绝不把任意配置字符串插进 Rust 源码。
    write_proof(&proof_path, Some(&identifier));
}

/// 写证明文件（`None` 也写，确保每次构建都刷新，不沿用陈旧产物）。
fn write_proof(path: &std::path::Path, identifier: Option<&str>) {
    let value = match identifier {
        Some(id) => format!("Some({id:?})"),
        None => "None".to_owned(),
    };
    let source = format!(
        "// 由 build.rs 生成，勿手改。\n\
         // 本构建是否为受控 Windows 候选：`Some(identifier)` = 是，`None` = 否。\n\
         #[allow(dead_code)]\n\
         pub(crate) const CANDIDATE_ASSET_PROTOCOL_PROOF: Option<&str> = {value};\n"
    );
    std::fs::write(path, source).expect("write candidate asset protocol proof");
}

/// 仅在目标平台为 macOS 时编译薄 C 封装 `macos_libproc.c`（直引官方 SDK 头文件）。
fn compile_macos_libproc() {
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os != "macos" {
        return;
    }
    println!("cargo:rerun-if-changed=src/services/opencode_native/macos_libproc.c");
    // `cc` 声明在 macOS target build-dependencies 下，此处以宿主 cfg 保护非 macOS 编译 `build.rs`；
    // 运行时 `CARGO_CFG_TARGET_OS` 检查同时防止在 macOS 上交叉编译非 macOS 目标时误编 C 封装。
    #[cfg(target_os = "macos")]
    cc::Build::new()
        .file("src/services/opencode_native/macos_libproc.c")
        .warnings(true)
        .compile("tuvis_macos_libproc");
}
