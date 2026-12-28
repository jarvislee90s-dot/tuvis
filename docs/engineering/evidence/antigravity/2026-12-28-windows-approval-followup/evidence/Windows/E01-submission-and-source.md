# E01 · 提交获取、源码基线与工作区状态

## 对象

- 仓库：`jarvislee90s-dot/tuvis`
- PR：`#231`（分支 `docs/antigravity-integration-spec`）
- 本批指定提交：`45268a869734577e77b76d51f6f7ff4979535e08`（提交说明：`docs(antigravity): scope Windows CLI approval follow-up evidence for PR #231`）
- 首批产品基线：`8b97a1f4f4620dcb415409a4ac86f56d23b4eff1`
- 首批证据提交：`019c37bd22a8b5b44aee54ad1431802adc236086`
- 本批实际 HEAD：`45268a869734577e77b76d51f6f7ff4979535e08`（与指定提交一致）

## 获取方式与工作区

- 通过本机 Git 拉取 PR #231 `refs/pull/231/head`，在现有仓库建立本地分支 `docs/antigravity-integration-spec` 并检出到指定提交；未使用 GitHub API 归档回退。
- 仓库原工作区中的既有未跟踪文件保持不变；未提交、未推送、未合并、未改动分支历史。
- 本次只检出 PR 代码与文档用于核对；没有修改产品代码。所有测试、取证与报告均写入仓库外独立目录。

## 与首批基线差异

- `8b97a1f4..45268a86` 共 12 个文件变化、473 行新增；全部位于文档与证据路径：
  - 新增本批任务书 `docs/engineering/acceptance/2026-12-28-antigravity-cli-windows-approval-followup.md`。
  - 追加上批报告与 E01–E06、脱敏截图、观察器脚本与事件日志。
- `src/` 与 `src-tauri/` 相对 `8b97a1f4` 无任何文件差异（`git diff --name-only 8b97a1f4..HEAD -- src src-tauri` 为空）。
- 结论：本批实测的 CLI 行为与源码核对基线等同于首批产品基线；首轮静态审阅结论仍适用（见 E05 与首轮勘误 M1 对旧路径的更正）。

## 工作区状态记录

- `git rev-parse HEAD`：`45268a869734577e77b76d51f6f7ff4979535e08`。
- `git status --short`：仅有本批之前已存在的未跟踪目录/文件；本批未向仓库写入任何文件。
- 未构建、未运行 Tuvis；未触碰仓库内 `docs/MASTER-PLAN.md`、用量采集或既有证据文件。
