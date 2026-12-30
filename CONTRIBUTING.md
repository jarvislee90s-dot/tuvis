# 贡献指南

## 开发环境

### 前置要求
- Node.js ≥ 22.22.2、pnpm 11、Rust ≥ 1.89
  （下限不是拍脑袋写的：Node 由 `jsdom 30` 的 engines 决定、Rust 由代码实际用到的
  `File::unlock`(1.89) 决定，声明在 `package.json` 的 `engines` 与 `src-tauri/Cargo.toml`
  的 `rust-version`；来源与门禁说明见 `docs/operations/DEPENDENCY-UPDATES.md` §6）

### 搭建步骤
```bash
git clone https://github.com/jarvislee90s-dot/tuvis.git
cd tuvis
pnpm install
pnpm tauri:dev
```

## 代码规范
- Rust: rustfmt + cargo clippy 无警告
- TypeScript: Prettier + ESLint
- 提交信息: Conventional Commits (feat/fix/docs/refactor/test/chore)

## PR 流程
> 处理依赖升级（dependabot）PR 前请先读 `docs/operations/DEPENDENCY-UPDATES.md`：那里有月度批处理
> 流程、`Tauri version parity` 门禁的含义、以及各类红灯的处置表。

1. Fork 并创建分支: `git checkout -b feat/your-feature`
2. 确保测试通过: `bash scripts/ci-backend-local.sh && pnpm test`
3. 提交 PR，填写 PR 模板

## 本地测试
```bash
pnpm check          # format + lint + build
pnpm test           # vitest
bash scripts/ci-backend-local.sh   # 后端门禁：与 CI backend job 同口径（含 --features
                                   # marker-helper 与 Windows 交叉编译覆盖，见 #127/#128
                                   # ——本机 `cargo check && cargo test && cargo clippy`
                                   # 不带 feature，全绿推不出 CI 会绿）
```

## 如何证明旧标识符已退役

新计划按[计划模板](docs/engineering/plans/plan-template.md)逐条写明作用域、覆盖理由与失败值。在仓库根运行：

```bash
node --test scripts/check-identifiers-gone.test.mjs  # 临时仓库反例，不包含在 pnpm test 中
node scripts/check-identifiers-gone.mjs --worktree  # Git 索引中的路径，读本地工作树内容
node scripts/check-identifiers-gone.mjs --ref HEAD  # 精确提交的路径、blob 和规则，与 CI 同口径
```

- 新文件先 `git add <路径>` 再跑工作树检查。未暂存的已跟踪文件修改会被检查；删除但未暂存的受检文件报读错，暂存删除后才退出范围。工作树不是提交证明。
- 精确提交证明忽略本地 Git replace refs；若从 hook/其他仓库继承 `GIT_DIR`、`GIT_WORK_TREE`、`GIT_INDEX_FILE` 等重定向环境，检查器会报错而非扫描别的仓库。请在正常目标 checkout 中重跑。
- 检查范围是本仓库根下所有 Git 跟踪的普通源码文件：`.rs .js .jsx .mjs .cjs .ts .tsx .mts .cts`（不区分大小写）。不按目录过滤，版本化的生成源码也在内。不声称检查未跟踪的构建产物、输入模板、依赖仓库、子模块内容或 Markdown；涉及其他语言、模板/宏生成符号等，须添加对应证明与编译检查。
- 规则为 `scripts/retired-identifiers.json`：逐行检查区分大小写的字面子串，包括注释。默认用目标版本自己的规则；比对规则尚不存在的旧提交时可显式指定 **本地** `--rules scripts/retired-identifiers.json`，并记录规则来源 SHA。不要用另一版本的规则冒充 CI 结果。
- `EXEMPT` 只豁免一个精确路径内、与完整历史注释逐字相同的一行（含缩进），必须有原因且次数为 1；重复行、活代码、换路径均为 `HIT`。删除历史注释时同时移除不再需要的例外。
- 退出码 **0** = 无未豁免命中，**1** = 有未豁免行（带路径与行号），**2** = 输入、Git、读取等错误或没有候选文件。保留报告中的 SHA、模式、文件数与两个计数；若显示 3 条例外，不能写“全仓零命中”。
- CI 的 `Retired identifiers (full source tree)` 独立检查 checkout 的提交，不依赖前后端路径过滤。另保留现有 Windows `--all-targets` 门禁：一个查字面引用，一个查编译，不互相替代。
