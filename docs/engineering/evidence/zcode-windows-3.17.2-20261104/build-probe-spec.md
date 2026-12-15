# ZCode Windows build 探针规格定案表（P0 · 只读取证）

- 探测日期：2026-11-04（run-id `probe-20261104-124427`）
- 目标：为 Windows 版 `installed_zcode_build()` 选出**最可靠的 build 读取顺序**
- 已知事实：`D:\Program Files\ZCode\ZCode.exe`，FileVersion = **3.17.2.9661**，常驻运行（39 个进程，父/子进程同一 exe 路径）
- 纪律：本阶段全部只读（不启动/不写应用、不写注册表）；证据逐条见 `probe-20261104-124427.log`

## 一、结论摘要（先看这段）

1. **唯一携带 4 段 build 的来源 = 已安装 `ZCode.exe` 的 PE 版本资源**
   （`VersionInfo.FileVersion` = `ProductVersion` = `3.17.2.9661`，`FilePrivatePart` = 9661）。
   其余全部来源最多只有 3 段 semver `3.17.2`，**不足以命中 `MODE_INTERFACE_BUILD = "3.17.2.9661"`**。
2. **注册表卸载项能定位目录，但不能定位版本**：本机 `DisplayVersion` = `3.17.2`（3 段），
   且 `InstallLocation` **为空串**——按 `DisplayVersion` 或 `InstallLocation` 直接取值的实现会
   同时踩「段数不足」与「路径缺失」两个坑。
3. **推荐读取顺序**：运行进程路径 → exe `VersionInfo.FileVersion`；无进程时用卸载表/快捷方式
   /协议处理器**只取路径**再读同一版本资源；全部失败 → `None`（现状语义：未知宿主全关）。
4. **`app.asar` 里的 `package.json` 明确是 3 段**（`"version": "3.17.2"`），且 asar 全量字节扫描
   **不含** `3.17.2.9661` 字面量——所以「从 resources 读 build」这条路在本机**不成立**。
5. `%LOCALAPPDATA%\Programs\ZCode`（用户级安装）本机**不存在**；便携版未观测到，
   但实现必须按「路径来源可配置 + 版本只认 PE 资源」来防。

## 二、来源逐条取证

| # | 来源 | 键路径 / 文件 | 本机实测取值 | 能否给出 4 段 build | 可靠性 | 失效条件 |
|---|---|---|---|---|---|---|
| S1 | 运行进程镜像路径 | `Get-Process ZCode \| %Path` | `D:\Program Files\ZCode\ZCode.exe`（39 个进程同路径） | 路径（否），配合 S2 可得 | **最高**：这是「正在被远控的那一个」 | 应用未运行；多副本共存时可能有多条路径 |
| S2 | exe PE 版本资源 | `<exe>` → `VersionInfo.FileVersion` / `ProductVersion` / `FileVersionRaw` | `3.17.2.9661` / `3.17.2.9661` / `3.17.2.9661`（`FilePrivatePart=9661`） | **是**（本机唯一） | **最高**：安装包签名有效（CN=北京智谱华章科技股份有限公司），随二进制走 | 文件被替换/损坏；非标准构建可能只有 3 段或为空 |
| S3 | 卸载表（HKLM 64） | `HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\268ce9e6-a30b-5890-ad18-d4b3ebba5377` | `DisplayName=ZCode 3.17.2`、`DisplayVersion=3.17.2`、`InstallLocation=""`（空）、`UninstallString="D:\Program Files\ZCode\Uninstall ZCode.exe" /allusers`、`DisplayIcon=D:\Program Files\ZCode\uninstallerIcon.ico` | 否（3 段；目录需从 UninstallString/DisplayIcon 反推） | 中：可定位安装根 | 手动删目录后残留；`InstallLocation` 本机为空；只保留最近一次安装（多版本共存丢失） |
| S4 | 卸载表（HKLM WOW6432Node） | 同上（32 位视图） | **无 ZCode 条目** | 否 | — | 本机未使用该视图（32 位安装器可能写这里） |
| S5 | 卸载表（HKCU，用户级安装） | `HKCU\SOFTWARE\...\Uninstall` | **无 ZCode 条目** | 否 | — | 用户级安装（`%LOCALAPPDATA%\Programs\ZCode`）时才会出现，本机未走该路径 |
| S6 | App Paths | `HKLM/HKCU/WOW6432Node\...\App Paths` | **无 `ZCode.exe` 子键** | 否 | 无 | 该应用未注册 App Paths（不要指望它） |
| S7 | 开始菜单快捷方式 | `%APPDATA%\...\Start Menu\Programs\ZCode.lnk`、`%ProgramData%\...\Start Menu\Programs\ZCode.lnk`、`Desktop\AGENTS\ZCode.lnk` | 三者 TargetPath 均为 `D:\Program Files\ZCode\ZCode.exe`，WorkingDir `D:\Program Files\ZCode` | 否（只给路径），配合 S2 可得 | 中：可发现「非默认盘符/自定义目录」 | 用户删除快捷方式；快捷方式指向旧副本（升级后未刷新） |
| S8 | 协议处理器 | `HKCU\SOFTWARE\Classes\zcode\shell\open\command` | `"D:\Program Files\ZCode\ZCode.exe" -- "%1"`（`HKLM\SOFTWARE\Classes\zcode` **不存在**） | 否（只给路径） | 中低：写入者可能不是当前安装 | 残留旧路径；命令行带引号/参数需解析；每用户注册 |
| S9 | `app.asar` 内 `package.json` | `resources\app.asar` → `package.json` | `name=@zcode/desktop`、`productName=ZCode`、**`version=3.17.2`**、`zcodeProductFlavor=production` | **否**（3 段） | 低（作为版本来源） | asar 可被替换；`app.getVersion()` 语义 = semver（3 段） |
| S10 | `resources\config\provider\zcode-builtin.json` | 同上 | `schemaVersion=1`、`revision=43` | 否 | 低：是**配置修订号**，与 build 无关 | 每次配置下发都会变 |
| S11 | `resources\config\default.json`、`resources\glm\.node-bundle-meta.json` | 同上 | 仅反馈/社区 URL；bundle 元信息（runtime/entry/platform/source） | 否 | 低 | 与 build 无字段关系 |
| S12 | 安装清单 `.zcode-install-manifest` | 安装根 | 229,680 字节的**文件名列表**（`LICENSE.electron.txt` … `resources\app.asar`） | 否 | 低：只是清单 | 手工改动/残缺安装 |
| S13 | 更新器缓存 | `%LOCALAPPDATA%\@zcodedesktop-updater\pending\update-info.json` + `ZCode-3.17.2-win-x64.exe` | `{"fileName":"ZCode-3.17.2-win-x64.exe","sha512":"…","isAdminRightsRequired":false}` | 否；且这是**待安装版本**，不是已装版本 | **不可作为已装版本** | 升级待装/升级失败时与磁盘 exe 不一致；3 段 |
| S14 | `resources\app-update.yml` | 同上 | `provider: generic`、`url: http://localhost:8081`、`updaterCacheDirName: @zcodedesktop-updater` | 否 | 无 | 无版本字段 |
| S15 | 用户数据目录 `%APPDATA%\ZCode` | `.updaterId`、`session\`、`rum-electron-store\`、`zcode-data-size-telemetry.json` | `.updaterId=b922d38a-…`（设备 id，非版本）；telemetry 只有时间戳 | 否 | 低：运行期状态，与安装版本无稳定映射 | 清理缓存/换机器即变 |
| S16 | 字节扫描（兜底验证「没有别的来源」） | `resources\app.asar`（374,653,670 B）、`resources\glm\zcode.cjs`（15,408,074 B） | `3.17.2.9661`：**0 命中**；`3.17.2`：asar 中 ≥6 命中 | 否 | — | 结论：4 段 build 只存在于 exe 版本资源 |

> 补充事实：`VersionInfo` 里 `OriginalFilename` 为空、`CompanyName=ZCode`、`ProductName=ZCode`、
> `Language=English (United States)`、签名状态 `Valid`。`Get-AuthenticodeSignature` 可作为
> 「这个 exe 是官方 ZCode」的附加判据（但不是版本来源）。

## 三、推荐读取顺序（Windows 实现规格）

实现语义与 macOS 合同保持一致：**只读本机已安装 APP，不启动、不联网、不按显示名/路径猜版本；
读不到 → `None`（未知宿主，能力策略全关），绝不伪造版本**。

```
fn installed_zcode_build() -> Option<String>:
  ① 运行进程：枚举 ZCode 进程（建议按进程名或 exe 文件名 `ZCode.exe` 匹配）
     → 逐个取镜像路径 → read_pe_build(path)；首个成功即返回
     （若多条路径给出不同 build：取「与当前 Hub 正在依附的进程一致」的那条；
       无法判定时返回 None，不猜）
  ② 注册表卸载项（HKLM 64 → HKLM WOW6432Node → HKCU）：
     枚举 Uninstall 子键，按 UninstallString/DisplayIcon/DisplayName 匹配 ZCode
     → 从 UninstallString 的首个引号路径 或 DisplayIcon 去掉 ",<iconIndex>"
       推出安装根 → <root>\ZCode.exe → read_pe_build
     （不读 DisplayVersion 当版本；InstallLocation 允许为空）
  ③ 快捷方式：%ProgramData% / %APPDATA% 开始菜单 + 桌面，名称含 ZCode 的 .lnk
     → TargetPath → read_pe_build
  ④ 协议处理器：HKCU\Software\Classes\zcode\shell\open\command（HKLM 变体同样尝试）
     → 解析命令行首个带引号路径 → read_pe_build
  ⑤ 默认安装路径兜底（**仅路径，不猜版本**）：
     %ProgramFiles%\ZCode\ZCode.exe、%ProgramFiles(x86)%\ZCode\ZCode.exe、
     %LOCALAPPDATA%\Programs\ZCode\ZCode.exe、%LOCALAPPDATA%\ZCode\ZCode.exe
     （不硬编码盘符 D:；上面 S1/S3/S7 已覆盖非默认盘符场景）
  → 全部失败：None
```

`read_pe_build(path)`：

1. 取 `VS_FIXEDFILEINFO` 的四个数值段（`FileMajorPart.FileMinorPart.FileBuildPart.FilePrivatePart`），
   拼成 `major.minor.build.revision`。**用数值段而不是字符串**，以免本地化/格式差异导致假值；
2. 若任一数值段缺失或全 0 → 回退 `FileVersion` 字符串，并**严格校验**形如
   `^\d+\.\d+\.\d+\.\d+$`；
3. 段数 ≠ 4（例如只有 `3.17.2`）→ **`None`**（不能拿 3 段去匹配 4 段 known build，
   否则会与 `MODE_INTERFACE_BUILD` 永不命中，却让人误以为探针已工作）；
4. 不读 `ProductVersion` 作主来源（本机一致，但语义上是产品版本；`FileVersion` 才是二进制 build），
   两者不一致时可记录日志但**不得**取「较大的那个」。

推荐置信度：S1+S2 = **高**；S3/S7/S8 只作**定位**（版本仍来自 S2）= 中；S9~S15 = 不可作为版本来源。

## 四、明确「不可信 / 会误导」的来源

| 来源 | 会怎么误导 |
|---|---|
| 卸载表 `DisplayVersion`（S3/S5） | 只有 `3.17.2`（3 段）。若直接当 build 用：`app_build="3.17.2"` 既不命中 `3.16.2.8769` 也不命中 `3.17.2.9661`，且**账本 key 与未来正确探针不一致**，写下的证据行全部作废 |
| 卸载表 `InstallLocation`（S3） | 本机为空串；electron-builder NSIS 在部分安装模式下不写该值。按它拼路径 → 探针恒 `None` |
| `app.asar` 的 `package.json`（S9） | 3 段 semver；且 asar 可被替换/降级，与磁盘 exe 可能不同源 |
| `updater\pending\*`（S13） | 反映**待安装**版本（升级弹窗点「稍后」时磁盘仍是旧版），把 `ZCode-3.17.2-win-x64.exe` 当已装版本会提前开闸 |
| 快捷方式 / 协议处理器（S7/S8） | 升级或换盘后可能残留旧副本路径；指向的 exe 版本可能≠用户实际在用的实例 |
| 进程路径（S1，单看路径） | 路径本身不含版本；硬编码默认路径（`C:\Program Files`、`D:\Program Files`）在自定义安装目录下必失 |
| 应用内「关于」文案 | 展示的是 3 段 `app.getVersion()`（见 S9），不能当 build |

## 五、边界与已知风险

1. **多副本共存**（安装版 + 便携版）：本机未观测到便携版（`%LOCALAPPDATA%\Programs\ZCode` 不存在，
   全盘常见的三处 Program Files 只有 `D:\Program Files\ZCode`）。实现应「以运行进程为准」，
   找不到进程时保守 `None`，不要拿卸载表里「最后安装的那份」当作正在被远控的实例。
2. **升级中**：`ZCode.exe` 在升级写入期间可能短暂不可读/版本混合（uninstaller 先删后写）。
   实现必须容错（读取失败 → 重试一次 → 仍失败 `None`），且 `None` 是**安全方向**（能力全关）。
3. **Windows on ARM / 32 位视图**：`WOW6432Node` 变体必须查（本机为空，但 32 位安装器会写）。
4. **权限**：读 `HKLM` 与 Program Files 下的 exe 版本资源只需普通用户读权限；不需要提权。
5. **性能**：进程枚举 + 一次 PE 资源读取，成本毫秒级；但**不要**在状态锁内做文件 IO
   （既有合同见 `bridge.rs` 的 `host_build` 每次现读、锁外读取约定）。
6. **与 macOS 的语义对齐**：macOS 侧 `CFBundleVersion` 优先、`CFBundleShortVersionString` 回退、
   两者皆空 → `None`。Windows 侧对应关系：`FileVersion`（4 段，等价 `CFBundleVersion`）；
   **不要**用 `package.json version`（3 段，语义更接近 `CFBundleShortVersionString`，
   回退它反而会产出永远不命中的 build）。
7. **失败即未知**：任何解析异常都必须落到 `None`，并且**不得**把「上次读到的版本」缓存复用
   （用户可能刚升级/换盘），除非显式设计失效条件。

## 六、对能力体系的影响（供 P3 结论引用）

- 修复探针后 key 才会变成 `windows|3.17.2.9661|3|<schema_fingerprint>|0`；
  当前实测 key = `windows||3|224d3d7a78e99d7b|0`（第二段空 → shipped 表永不命中 → 协作模式恒关）。
- 该 key 是**账本失效单元**：探针修好后旧账本行（`windows||…`）自然失配，需要重新积累实测证据
  （P2 的目的就是先在本机把证据跑出来）。
