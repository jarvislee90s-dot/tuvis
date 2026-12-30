# Release 发布指南

## 一次性配置（首次发布前，只做一次）

### 1. 生成签名密钥
```bash
mkdir -p ~/.tuvis
pnpm tauri signer generate -w ~/.tuvis/tauri.key   # 密码直接回车留空
```
把打印的 `public key:` 公钥填入 `src-tauri/tauri.conf.json` 的 `plugins.updater.pubkey`。

### 2. 配置 GitHub Secrets
仓库 Settings → Secrets and variables → Actions → New repository secret：
- `TAURI_SIGNING_PRIVATE_KEY`：`~/.tuvis/tauri.key` 文件内容（base64）→ 填之前先 base64 编码：
  ```bash
  base64 < ~/.tuvis/tauri.key | tr -d '\n' | pbcopy
  ```
- `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`：仅当生成时设了密码才需要

（Apple 签名 Secrets 暂不需要；见下文"Apple 签名"）

## 发版前：逐章核对英文手册

在仓库根目录运行 `pnpm check:manual`（`pnpm check` 也会运行）。普通 PR 中，`DRIFTED` 表示同名中文章的内容与已核对的快照不同，`UNVERIFIED` 表示还没登记译审；两者都会列出，但不阻断日常开发。缺章、损坏或错误来源则直接失败。检查读取**当前工作区**，包括尚未提交的中文修改。

发版前先获取完整 Git 历史及最新 `origin/main`（浅克隆须先 `git fetch --unshallow origin`），逐节对照 `docs/product/manual/zh/` 与 `en/`，以 `src/i18n/locales/en.json` 核对 UI 术语。发现差异可运行报告中的 `git diff` 命令；只有完成译审、中文原文已进入主线后，才在英文页第一行标题的**下一行**记录：

```markdown
# Chapter title
[tuvis-manual-source]: # (<!-- synced-with: <完整的主线中文源提交 SHA> -->)
```

保留整行引用定义：官网会把裸 HTML 注释显示为正文，而未使用的 Markdown 引用定义不会显示。当前 13 个已发布的章节入口不得成对误删，新增章节自动参与核对。

选择同时是当前 HEAD 与 `origin/main` 祖先、且含对应中文内容的 commit。不要填 PR 分支的临时提交，不要为消除提示而批量换戳。中文同文恢复或无关文件变更无需换戳；首次刷新的 01 / 08 / 13 章还请维护者抽查。脚本核对的是源内容，**不替代翻译审阅**。

`node scripts/check-manual-sync.mjs --strict` 必须逐章通过；`pnpm release:version` 在询问版本、写文件或建 tag **之前**执行同一严格检查。请在项目根目录的普通 shell 中执行，不要从继承了其他仓库、工作区或暂存区的 Git hook 中发版。手工直接推 tag 或另行运行发布工作流并不会执行这个本地前置门，需自行先运行严格检查。

## 每次发版步骤

能力矩阵只维护 `docs/capabilities.json`，修改后运行 `pnpm sync:capabilities`，将生成的中英 README 一并提交；`pnpm check:capabilities` 校验产物漂移。官网按与自身 tag 对应的应用 tag 同步该 JSON，勿手改官网同步产物或 README 生成区。

0. **发版文档两轮检查**：按 `AGENTS.md`「发版文档纪律」——先 diff 上一版 tag 做**变更覆盖
   检查**（CHANGELOG / release notes / README 是否全覆盖本版变更，梳理清单先交用户确认），
   再做**中英对照检查**（前端 locale、双语 README、用户手册 zh/en、更新日志
   `CHANGELOG.md` ↔ `CHANGELOG.en.md`），两轮过关才进入下面步骤
1. 写更新说明：`docs/release-notes/vX.Y.Z.md`（只写更新内容）
2. 提交：`git add docs/release-notes/vX.Y.Z.md && git commit -m "docs: add release notes vX.Y.Z"`
3. 发版：`pnpm release:version` → 选择同一版本号 → 确认后自动提交版本文件、打 tag、push
4. 到 GitHub 仓库 Actions 页看 Release 流水线进度（构建 → 发布 → latest.json 三段）
5. 完成后到 Releases 页核对：正文含更新内容 + 下载清单，产物全部挂载

## 用户如何下载/更新
- GitHub Releases 页面（`https://github.com/jarvislee90s-dot/tuvis/releases`）：下载对应平台的 dmg / exe
- 已安装旧版的应用：启动时自动检测更新并提示（自动更新走 `latest.json`，无需手动下载）
- 自动更新端点：`https://github.com/jarvislee90s-dot/tuvis/releases/latest/download/latest.json`

## 手动补挂产物（个别平台构建失败时）
```bash
gh release upload vX.Y.Z ./path/to/installer.exe --repo jarvislee90s-dot/tuvis
```

## 失败恢复
- 构建/发布失败：修复后**打一个新 tag**（如 v0.2.4），不要重打同 tag
- `latest.json` 没生成或要重跑：Actions 页对 `assemble-latest-json` job 点 "Re-run"

## Apple 签名（将来启用）
当前发布的是未签名 DMG，macOS 首次打开有 Gatekeeper 安全提示（预期）。
启用完整签名需要 Apple Developer Program（$99/年）。启用时参考 cc-switch 的 release.yml：
1. 在 `release.yml` 的 macOS job 加入：把 `APPLE_CERTIFICATE`（.p12 base64）导入临时 keychain → `security set-key-partition-list` → 导出 `APPLE_SIGNING_IDENTITY`
2. `pnpm tauri build` 的 macOS 分支用 `--config src-tauri/tauri.conf.json`（保持签名环境变量），对 `universal-apple-darwin` 产物签名
3. `xcrun notarytool submit` 公证 DMG → `xcrun stapler staple`
4. 验证：`codesign --verify --deep --strict` + `spctl -a -t exec`
配置 Secrets：`APPLE_CERTIFICATE`、`APPLE_CERTIFICATE_PASSWORD`、`APPLE_ID`、`APPLE_PASSWORD`（App-specific password）、`APPLE_TEAM_ID`、`KEYCHAIN_PASSWORD`。
建议启用时作为独立任务并在真实 release 上实测。
