//! 共享 CLI 程序定位器（`linker::program_locator`）的独立契约回归。
//!
//! 这是一份**消费方视角**的契约测试：只使用模块公开面（`resolve_program` /
//! `LocatorInput` / `ResolvedProgram` / `ProgramSource` / 结构化错误码），
//! 不 `include!` 生产源码、不触碰真实 home / PATH / DB / 进程环境，全部经
//! `LocatorInput` 注入（临时目录 + 人造 PATH 串）。
//!
//! 锁定的行为（手机不暴露路径、桌面显式配置只影响解析、非法指认不降级）：
//! 1. 显式选择合法即权威，覆盖 PATH；
//! 2. 显式选择非法（相对路径 / 不存在 / 含无法安全传参字符 / Windows 非可执行
//!    扩展名如 `.txt`）→ 结构化失败，**绝不静默回落 PATH**（回落等于替用户换
//!    了另一份二进制）；
//! 3. 混合 PATH：逐目录按序扫描（首目录无命中→次目录命中，空段跳过）；
//!    **相对 PATH 段一律忽略**（不得借助进程 cwd 解析）；
//! 4. OpenCode 专属顺位：规范安装位 → `OPENCODE_BINARY` → PATH → npm 布局；
//!    规范安装位存在但不可执行 = 安装面破损，同样不回落；
//! 5. OpenCode Windows npm 垫片（`opencode.cmd`）只作线索，解析结果必须是
//!    `node_modules/@opencode/cli/bin/opencode.exe` 真实 exe；
//! 6. 其它工具在 Windows 接受 `.cmd` 包装器并如实标 `wrapper = true`；
//! 7. 未知工具 → `CLI_UNSUPPORTED`；全搜索面缺席 → `CLI_NOT_FOUND`；
//! 8. 版本解析纯函数：只认含数字 token，`dev`/空串 → None（调用方按未知展示）。
//!
//! 平台差异：Windows 候选名带 `.exe`/`.cmd`，Unix 为裸名；平台专属用例在
//! 非目标平台提前返回（保持 Linux/macOS CI 可编译可跑）。
//!
//! 本文件不验证「桌面设置页只提示不启动」这类 GUI 行为：那需要写全局 DB /
//! 拉起窗口，超出定位层职责且会污染真实 `~/.tuvis`。定位层只承诺「显式值
//! 非法即结构化失败」，UI 出路由桌面设置页契约测试覆盖。

use std::path::{Path, PathBuf};

use multi_agents_manager_lib::linker::program_locator::{
    parse_version_output, resolve_program, LocatorInput, ProgramSource, CLI_NOT_EXECUTABLE,
    CLI_NOT_FOUND, CLI_OVERRIDE_INVALID, CLI_UNSUPPORTED, LOCATOR_TOOLS,
};

/// 平台 PATH 分隔符（与生产 `path_dirs` 同口径）。
fn path_sep() -> char {
    if cfg!(windows) {
        ';'
    } else {
        ':'
    }
}

/// 拼接含空段的 PATH 串（空段 = 两个相邻分隔符或首/尾分隔符）。专项用例
/// 需要精确控制「空段」位置，`join_paths` 不接受空项，故这里单独提供；
/// 常规路径串一律走 [`join_path`]（标准库分隔符）。
fn join_with_empty_segments(absolute: &[&Path], empty_slots: usize) -> String {
    let sep = path_sep();
    let mut out = String::new();
    for _ in 0..empty_slots {
        out.push(sep);
    }
    for dir in absolute {
        out.push_str(&dir.to_string_lossy());
        out.push(sep);
    }
    out
}

/// 在目录内写一个「可执行」桩文件（Unix 置 0o755；Windows 存在即可）。
fn write_exec_stub(dir: &Path, name: &str) -> PathBuf {
    std::fs::create_dir_all(dir).expect("建桩目录");
    let path = dir.join(name);
    std::fs::write(&path, "stub").expect("写桩文件");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("置执行位");
    }
    path
}

/// 平台候选名（与生产 `candidate_names` 的常规形态一致；opencode 见专属用例）。
fn platform_tool_name(tool: &str) -> String {
    if cfg!(windows) {
        format!("{tool}.exe")
    } else {
        tool.to_string()
    }
}

/// 任意名字的平台可执行文件名（显式选择可以是任意名字，但 Windows 仍需 `.exe`
/// 才是可执行文件；Unix 无扩展名 + 执行位）。
fn platform_exec_name(stem: &str) -> String {
    platform_tool_name(stem)
}

/// PATH 串拼接：分隔符交给标准库（Windows `;`、Unix `:`），不手写分号；
/// 空 `Path::new("")` 项会形成空段（用于「空段必须跳过」的用例）。
fn join_path(dirs: &[&Path]) -> String {
    std::env::join_paths(dirs.iter().map(|dir| dir.as_os_str()))
        .expect("PATH 段不含平台分隔符")
        .to_string_lossy()
        .to_string()
}

fn input<'a>(home: &'a Path, path_env: &'a str) -> LocatorInput<'a> {
    LocatorInput {
        home: Some(home),
        path_env,
        explicit: None,
        opencode_binary_env: None,
        npm_bin_dir: None,
    }
}

/// 相对 PATH 段用目录夹具：**建在进程 cwd 之下**，因此 `strip_prefix(cwd)` 必然
/// 成功，相对段可确定构造（无 chdir、无跨盘、无静默跳过）。优先用 cargo 必然
/// 存在的 `<cwd>/target/`，否则在 cwd 下直接建临时子目录；Drop 时递归删除。
/// 不 canonicalize：Windows canonicalize 会产出 `\\?\` verbatim 前缀，与
/// `current_dir()` 的形态不可比，直接以原始拼接保证前缀逐字一致。
struct RelativeSegmentProject {
    path: PathBuf,
}

impl RelativeSegmentProject {
    fn new(tag: &str) -> Self {
        let cwd = std::env::current_dir().expect("读取进程 cwd");
        let base = if cwd.join("target").is_dir() {
            cwd.join("target")
        } else {
            cwd
        };
        let unique = format!(
            "{tag}-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let path = base.join(unique);
        std::fs::create_dir_all(&path).expect("建相对路径段夹具目录");
        Self { path }
    }

    /// 从进程 cwd 到本夹具目录的相对路径。夹具建在 cwd 之下 ⇒ 必然可构造
    /// （不是 Option：不允许静默跳过本用例）。
    fn relative_from_cwd(&self) -> PathBuf {
        let cwd = std::env::current_dir().expect("读取进程 cwd");
        self.path
            .strip_prefix(&cwd)
            .expect("夹具必须建在 cwd 之下，相对段才可构造")
            .to_path_buf()
    }
}

impl Drop for RelativeSegmentProject {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

#[test]
fn explicit_setting_wins_over_path_and_reports_its_source() {
    let home = tempfile::tempdir().unwrap();
    let chosen_dir = tempfile::tempdir().unwrap();
    let chosen = write_exec_stub(chosen_dir.path(), &platform_exec_name("my-claude"));
    let path_dir = tempfile::tempdir().unwrap();
    let path_hit = write_exec_stub(path_dir.path(), &platform_tool_name("claude"));
    let path_env = join_path(&[path_dir.path()]);

    let mut i = input(home.path(), &path_env);
    i.explicit = Some(chosen.as_path());
    let resolved = resolve_program("claude", &i).expect("显式选择合法时必须解析成功");

    assert_eq!(resolved.launch_entry, chosen, "显式选择必须压过 PATH");
    assert_ne!(resolved.launch_entry, path_hit, "不得回落到 PATH 命中");
    assert_eq!(resolved.source, ProgramSource::ExplicitSetting);
    assert_eq!(resolved.tool_id, "claude");
    assert!(
        resolved.launch_entry.is_absolute(),
        "起窗入口必须是绝对路径"
    );
    assert_eq!(
        resolved.binary, resolved.launch_entry,
        "普通文件场景 binary 与 launch_entry 同指"
    );
}

#[test]
fn explicit_relative_path_is_rejected_without_falling_back_to_path() {
    let home = tempfile::tempdir().unwrap();
    let path_dir = tempfile::tempdir().unwrap();
    write_exec_stub(path_dir.path(), &platform_tool_name("claude"));
    let path_env = join_path(&[path_dir.path()]);

    let mut i = input(home.path(), &path_env);
    i.explicit = Some(Path::new("relative/claude"));
    let error = resolve_program("claude", &i).expect_err("相对显式路径必须拒绝");

    assert_eq!(error.code, CLI_OVERRIDE_INVALID, "{}", error.message);
    assert!(
        error.message.contains("绝对路径"),
        "错误必须说明原因：{}",
        error.message
    );
}

#[test]
fn explicit_missing_file_is_rejected_without_falling_back_to_path() {
    let home = tempfile::tempdir().unwrap();
    let path_dir = tempfile::tempdir().unwrap();
    write_exec_stub(path_dir.path(), &platform_tool_name("codex"));
    let path_env = join_path(&[path_dir.path()]);
    let missing = home
        .path()
        .join("no-such-dir")
        .join(platform_tool_name("codex"));

    let mut i = input(home.path(), &path_env);
    i.explicit = Some(missing.as_path());
    let error = resolve_program("codex", &i).expect_err("显式指向缺失文件必须拒绝");

    assert_eq!(error.code, CLI_NOT_EXECUTABLE, "{}", error.message);
    // 不回落：错误正文不得把 PATH 命中当结果（source 面已无合法返回值）。
    assert!(
        !error
            .message
            .contains(&path_dir.path().to_string_lossy().to_string()),
        "错误不得暗指 PATH 命中：{}",
        error.message
    );
}

#[test]
fn explicit_path_with_unrepresentable_characters_is_rejected() {
    // 平台合法的文件名、但无法安全传参的字符：Windows `%`（cmd 变量展开）、
    // Unix `"`。两平台都必须在 stat 之前拒绝。
    let bad_char = if cfg!(windows) { '%' } else { '"' };
    let home = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let weird = dir.path().join(format!("bad{bad_char}name"));
    std::fs::write(&weird, "stub").unwrap();

    let mut i = input(home.path(), "");
    i.explicit = Some(weird.as_path());
    let error = resolve_program("claude", &i).expect_err("不可安全传参的路径必须拒绝");

    assert_eq!(error.code, CLI_OVERRIDE_INVALID, "{}", error.message);
    assert!(
        error.message.contains(bad_char),
        "错误必须披露问题字符：{}",
        error.message
    );
}

#[cfg(windows)]
#[test]
fn windows_plain_txt_is_never_a_launch_entry() {
    // 规格复审：Windows 手选的普通 `.txt` 文件即使存在、甚至带了执行位语义，
    // 也不得成为启动入口（CreateProcess 只会把它们交给关联程序）；显式选择
    // 必须结构化失败且不回落 PATH。自动 PATH 侧同样不得把 `<tool>.txt` 当候选。
    let home = tempfile::tempdir().unwrap();
    let chosen_dir = tempfile::tempdir().unwrap();
    let txt = write_exec_stub(chosen_dir.path(), "claude.txt");
    let path_dir = tempfile::tempdir().unwrap();
    write_exec_stub(path_dir.path(), "claude.exe"); // PATH 诱饵：拒绝后不得被采用
    let path_env = join_path(&[path_dir.path()]);

    let mut i = input(home.path(), &path_env);
    i.explicit = Some(txt.as_path());
    let error = resolve_program("claude", &i).expect_err("Windows 手选 .txt 必须拒绝启动");

    assert_eq!(error.code, CLI_OVERRIDE_INVALID, "{}", error.message);
    assert!(
        error.message.contains("exe"),
        "错误必须说明可执行扩展名要求：{}",
        error.message
    );
    assert!(
        !error
            .message
            .contains(&path_dir.path().to_string_lossy().to_string()),
        "拒绝不得暗指已回落到 PATH：{}",
        error.message
    );

    // 自动 PATH：目录里只有 claude.txt（无 exe/cmd/bat）→ 视为未找到，
    // 不得把 .txt 当命中。
    let txt_only_dir = tempfile::tempdir().unwrap();
    write_exec_stub(txt_only_dir.path(), "claude.txt");
    let txt_only_env = join_path(&[txt_only_dir.path()]);
    let auto = resolve_program("claude", &input(home.path(), &txt_only_env))
        .expect_err("PATH 中的 .txt 不得被当作可启动候选");
    assert_eq!(auto.code, CLI_NOT_FOUND, "{}", auto.message);

    // 对照：同目录的 claude.exe 必须正常命中（证明失败原因是扩展名）。
    let exe_dir = tempfile::tempdir().unwrap();
    let exe = write_exec_stub(exe_dir.path(), "claude.exe");
    let exe_env = join_path(&[exe_dir.path()]);
    let resolved =
        resolve_program("claude", &input(home.path(), &exe_env)).expect("同目录 .exe 必须命中");
    assert_eq!(resolved.launch_entry, exe);
}

#[test]
fn mixed_path_scans_directories_in_order_and_skips_empty_segments() {
    let home = tempfile::tempdir().unwrap();
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    let first_empty_dir = first.path().join("empty");
    std::fs::create_dir_all(&first_empty_dir).unwrap();
    let hit = write_exec_stub(second.path(), &platform_tool_name("kimi"));

    // 空段（未展开的环境变量）必须跳过；只有第二个目录有命中。空段位置由
    // join_with_empty_segments 精确放入（首段与末段各一个），不依赖手写分号。
    let path_env = join_with_empty_segments(&[first_empty_dir.as_path(), second.path()], 1);
    let resolved = resolve_program("kimi", &input(home.path(), &path_env))
        .expect("混合 PATH 必须命中第二个目录");

    assert_eq!(resolved.launch_entry, hit);
    assert_eq!(resolved.source, ProgramSource::Path);
    assert!(!resolved.wrapper, "裸可执行文件不得伪标为包装器");
}

#[test]
fn relative_path_segments_are_ignored_without_cwd_lookup() {
    // 规格复审：自动解析的 PATH 段只认绝对目录，相对段一律忽略（不得借进程
    // cwd 解析，否则结果随启动目录漂移）。夹具建在进程 cwd 之下 ⇒ 相对段
    // 必然可构造（无静默跳过），且若实现按 cwd 解析就必然命中所放二进制。
    // 全程**不修改进程 cwd**。
    let fixture = RelativeSegmentProject::new("relative-path-segment");
    let hit = write_exec_stub(&fixture.path, &platform_tool_name("kimi"));
    let relative = fixture.relative_from_cwd();
    assert!(
        !relative.is_absolute(),
        "构造产物必须是相对段：{relative:?}"
    );

    let path_env = relative.to_string_lossy().to_string();
    let home = tempfile::tempdir().unwrap();
    let error = resolve_program("kimi", &input(home.path(), &path_env))
        .expect_err("相对 PATH 段必须被忽略，不得经 cwd 命中");
    assert_eq!(error.code, CLI_NOT_FOUND, "{}", error.message);
    assert_ne!(
        error.code, CLI_UNSUPPORTED,
        "被忽略不等于工具不支持：{}",
        error.message
    );

    // 对照：同一目录以绝对段出现时必须能命中——证明夹具本身有效，
    // 上面失败的原因是「相对」而非「文件不存在/不可执行」。
    let absolute_env = join_path(&[fixture.path.as_path()]);
    let resolved = resolve_program("kimi", &input(home.path(), &absolute_env))
        .expect("同一目录的绝对段必须命中");
    assert_eq!(resolved.launch_entry, hit);
    assert_eq!(resolved.source, ProgramSource::Path);
}

#[test]
fn tool_not_on_path_is_not_found() {
    let home = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    write_exec_stub(elsewhere.path(), &platform_tool_name("claude"));

    // GUI 允许包管理器固定安装位兜底；空 PATH 仍不得命中任意临时目录。
    match resolve_program("claude", &input(home.path(), "")) {
        Ok(found) => {
            assert_eq!(found.source, ProgramSource::KnownPath);
            assert!(!found.launch_entry.starts_with(elsewhere.path()));
            assert!(matches!(
                found.launch_entry.to_str(),
                Some("/opt/homebrew/bin/claude" | "/usr/local/bin/claude")
            ));
        }
        Err(error) => {
            assert_eq!(error.code, CLI_NOT_FOUND, "{}", error.message);
            assert!(
                error.message.contains("PATH") || error.message.contains("安装"),
                "错误必须披露搜索面：{}",
                error.message
            );
        }
    }
}

#[test]
fn opencode_canonical_install_beats_env_and_path() {
    let home = tempfile::tempdir().unwrap();
    let canonical = write_exec_stub(
        &home.path().join(".opencode").join("bin"),
        &platform_tool_name("opencode"),
    );
    let env_dir = tempfile::tempdir().unwrap();
    let env_bin = write_exec_stub(env_dir.path(), &platform_exec_name("env-opencode"));
    let path_dir = tempfile::tempdir().unwrap();
    write_exec_stub(path_dir.path(), &platform_tool_name("opencode"));
    let path_env = join_path(&[path_dir.path()]);

    let mut i = input(home.path(), &path_env);
    i.opencode_binary_env = Some(env_bin.as_os_str());
    let resolved = resolve_program("opencode", &i).expect("规范安装位在场必须解析成功");

    assert_eq!(resolved.launch_entry, canonical, "规范安装位是权威候选");
    assert_eq!(resolved.source, ProgramSource::KnownPath);
}

#[test]
fn opencode_env_override_is_used_when_canonical_missing() {
    let home = tempfile::tempdir().unwrap(); // 空 home：无规范安装位
    let env_dir = tempfile::tempdir().unwrap();
    let env_bin = write_exec_stub(env_dir.path(), &platform_tool_name("opencode"));
    let path_dir = tempfile::tempdir().unwrap();
    write_exec_stub(path_dir.path(), &platform_tool_name("opencode"));
    let path_env = join_path(&[path_dir.path()]);

    let mut i = input(home.path(), &path_env);
    i.opencode_binary_env = Some(env_bin.as_os_str());
    let resolved = resolve_program("opencode", &i).expect("OPENCODE_BINARY 在场必须解析成功");

    assert_eq!(resolved.launch_entry, env_bin, "环境覆盖点必须压过 PATH");
    assert_eq!(resolved.source, ProgramSource::OpencodeBinaryEnv);
}

#[test]
fn opencode_env_override_missing_is_honest_without_path_fallthrough() {
    let home = tempfile::tempdir().unwrap();
    let path_dir = tempfile::tempdir().unwrap();
    write_exec_stub(path_dir.path(), &platform_tool_name("opencode"));
    let path_env = join_path(&[path_dir.path()]);
    let missing = home.path().join(platform_tool_name("opencode"));

    let mut i = input(home.path(), &path_env);
    i.opencode_binary_env = Some(missing.as_os_str());
    let error = resolve_program("opencode", &i).expect_err("环境覆盖点缺失必须结构化失败");

    assert_eq!(error.code, CLI_NOT_EXECUTABLE, "{}", error.message);
    assert!(
        error.message.contains("OPENCODE_BINARY"),
        "错误必须披露覆盖点名称：{}",
        error.message
    );
    assert!(
        !error
            .message
            .contains(&path_dir.path().to_string_lossy().to_string()),
        "错误不得暗指 PATH 命中：{}",
        error.message
    );
}

#[test]
fn opencode_broken_canonical_install_does_not_fall_through_to_path() {
    // 规范安装位「存在但不可执行」= 安装面破损（这里用同名目录模拟：存在但
    // 不是普通文件，两平台同判）。必须结构化失败，不回落 PATH 诱饵。
    let home = tempfile::tempdir().unwrap();
    let canonical_dir = home.path().join(".opencode").join("bin");
    std::fs::create_dir_all(canonical_dir.join("opencode")).unwrap();
    let path_dir = tempfile::tempdir().unwrap();
    write_exec_stub(path_dir.path(), &platform_tool_name("opencode"));
    let path_env = join_path(&[path_dir.path()]);

    let error = resolve_program("opencode", &input(home.path(), &path_env))
        .expect_err("破损安装位必须结构化失败");
    assert_eq!(error.code, CLI_NOT_EXECUTABLE, "{}", error.message);
    assert!(
        !error
            .message
            .contains(&path_dir.path().to_string_lossy().to_string()),
        "错误不得把 PATH 诱饵当候选：{}",
        error.message
    );
}

#[test]
fn opencode_binary_env_is_not_consumed_for_other_tools() {
    let home = tempfile::tempdir().unwrap();
    let path_dir = tempfile::tempdir().unwrap();
    let hit = write_exec_stub(path_dir.path(), &platform_tool_name("claude"));
    let path_env = join_path(&[path_dir.path()]);

    let mut i = input(home.path(), &path_env);
    let foreign_override = PathBuf::from("/definitely/missing/opencode");
    i.opencode_binary_env = Some(foreign_override.as_os_str());
    let resolved = resolve_program("claude", &i).expect("非 opencode 工具必须忽略该覆盖点");

    assert_eq!(resolved.launch_entry, hit);
    assert_eq!(resolved.source, ProgramSource::Path);
}

#[cfg(windows)]
#[test]
fn opencode_npm_cmd_explicit_resolves_real_exe_not_wrapper() {
    let home = tempfile::tempdir().unwrap();
    let npm = tempfile::tempdir().unwrap();
    let shim = write_exec_stub(npm.path(), "opencode.cmd");
    let exe = write_exec_stub(
        &npm.path()
            .join("node_modules")
            .join("@opencode")
            .join("cli")
            .join("bin"),
        "opencode.exe",
    );

    let mut i = input(home.path(), "");
    i.explicit = Some(shim.as_path());
    let resolved = resolve_program("opencode", &i).expect("npm 布局下垫片应解析到真实 exe");

    assert_eq!(resolved.launch_entry, exe, "起窗入口必须是真实 exe");
    assert_eq!(resolved.binary, exe);
    assert!(!resolved.wrapper, "真实 exe 不得标为包装器");
}

#[cfg(windows)]
#[test]
fn opencode_cmd_in_path_without_real_exe_is_skipped_until_real_hit() {
    let home = tempfile::tempdir().unwrap();
    let decoy_dir = tempfile::tempdir().unwrap();
    write_exec_stub(decoy_dir.path(), "opencode.cmd"); // 只有垫片，没有 exe
    let real_dir = tempfile::tempdir().unwrap();
    let real = write_exec_stub(real_dir.path(), "opencode.exe");
    let path_env = join_path(&[decoy_dir.path(), real_dir.path()]);

    let resolved = resolve_program("opencode", &input(home.path(), &path_env))
        .expect("垫片目录无真实 exe 时必须继续扫描");

    assert_eq!(resolved.launch_entry, real);
    assert_eq!(resolved.source, ProgramSource::Path);
}

#[cfg(windows)]
#[test]
fn other_tool_cmd_wrapper_is_accepted_and_marked_wrapper() {
    let home = tempfile::tempdir().unwrap();
    let npm = tempfile::tempdir().unwrap();
    let shim = write_exec_stub(npm.path(), "claude.cmd");

    let mut i = input(home.path(), "");
    i.explicit = Some(shim.as_path());
    let resolved = resolve_program("claude", &i).expect("Windows 其它工具接受 .cmd 包装器");

    assert_eq!(resolved.launch_entry, shim);
    assert!(resolved.wrapper, "包装器必须如实标记 wrapper=true");
    assert_eq!(
        resolved.binary, resolved.launch_entry,
        "不得伪称解析到内部 node 进程"
    );
}

#[cfg(windows)]
#[test]
fn windows_app_execution_alias_directory_is_skipped() {
    let home = tempfile::tempdir().unwrap();
    let alias_root = tempfile::tempdir().unwrap();
    let alias_dir = alias_root.path().join("Microsoft").join("WindowsApps");
    let alias_hit = write_exec_stub(&alias_dir, "claude.exe");
    let real_dir = tempfile::tempdir().unwrap();
    let real_hit = write_exec_stub(real_dir.path(), "claude.exe");
    let path_env = join_path(&[alias_dir.as_path(), real_dir.path()]);

    let resolved = resolve_program("claude", &input(home.path(), &path_env))
        .expect("应跳过 App Execution Alias 目录并命中真实目录");

    assert_ne!(
        resolved.launch_entry, alias_hit,
        "0 字节 reparse point 不可执行"
    );
    assert_eq!(resolved.launch_entry, real_hit);
}

#[test]
fn unknown_tool_is_unsupported_without_touching_filesystem() {
    let home = tempfile::tempdir().unwrap();
    let error =
        resolve_program("not-a-cli", &input(home.path(), "")).expect_err("未知工具必须结构化拒绝");
    assert_eq!(error.code, CLI_UNSUPPORTED, "{}", error.message);
}

#[test]
fn locator_tool_list_matches_create_whitelist() {
    assert_eq!(
        LOCATOR_TOOLS,
        &["claude", "codex", "kimi", "opencode"],
        "定位器工具面必须与新建会话白名单同序同集"
    );
}

#[test]
fn version_parsing_only_accepts_numeric_tokens() {
    assert_eq!(
        parse_version_output("opencode v2.4.3").as_deref(),
        Some("2.4.3")
    );
    assert_eq!(
        parse_version_output("claude 2.1.251").as_deref(),
        Some("2.1.251")
    );
    assert_eq!(
        parse_version_output("codex v0.156.1 (npm)").as_deref(),
        Some("0.156.1")
    );
    assert_eq!(parse_version_output("opencode dev"), None);
    assert_eq!(parse_version_output(""), None);
}
