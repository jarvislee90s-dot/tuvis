# 提交获取与源码核对快照

- 仓库：`jarvislee90s-dot/tuvis`
- PR：`#231`（OPEN，未合并）
- 分支：`docs/antigravity-integration-spec`
- 指定提交：`8b97a1f4f4620dcb415409a4ac86f56d23b4eff1`（父提交 `3a019c53c341b01df588e26288b6396f91f92d06`）
- GitHub API 核验：commit SHA 一致；tree SHA `48e97fae48bb125e48fdd123ea8c26cb3692a91a`；commit message 为 `feat(antigravity): integrate R6 CLI controls and Windows validation notes`。
- 获取方式：通过 `gh api repos/jarvislee90s-dot/tuvis/tarball/8b97a1f4...` 下载归档（69,396,488 字节）并解压到独立目录 `<独立解压目录>`。归档不带 `.git` 元数据；本机 `git ls-remote https://github.com/...` 连接 github.com 超时，改用 GitHub API 的提交/tree 元数据与归档绑定核对。
- 文件数核对：解压文件 3005 个；GitHub tree 的 blob 文件数 3005 个（`truncated=false`），数量一致。
- 与之前 R6 交接源码包的差异：`src/` 与 `src-tauri/` 无任何文件差异；仅有文档差异（10 个既有文档内容变化 + 新增本批任务书 `docs/engineering/acceptance/2026-12-28-antigravity-cli-windows-approval.md`）。本报告以该独立快照为源码基线。
- 现有工作区 `E:\LLMproject\Github\tuvis`：未切换分支、未提交、未推送、未合并；原有未提交/未跟踪文件保持不变。测试早期曾按用户初次指示在该目录短暂建立合成探针，用户更正为隔离测试项目后已立即删除，最终该仓库无探针文件残留。
