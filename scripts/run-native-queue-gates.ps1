<#
.SYNOPSIS
Windows Codex App 原生队列第一阶段 · 九项工程门禁的独立执行入口（T4）。

.DESCRIPTION
按 `docs/engineering/plans/2026-12-06-codex-windows-native-queue-phase1.md`
T4「REFACTOR / 签收 · 同一指纹跑全门禁」的九项命令块，依次执行九项工程门禁，
逐项输出**命令、退出码、命中数**，并汇总成一份可复核的 JSON 结果。

本脚本**刻意不并入** `scripts/run-windows-uia-candidate.ps1` 的 `-Build` /
`-CheckOnly`：那会改变既有脚本语义（-CheckOnly 的产物是"工程预检"，不是门禁
签收）。门禁是独立入口、单独可跑、单独留痕。

九项门禁（ID 与 `run-windows-uia-candidate.ps1` 的签收校验键逐字一致）：

| 门禁 ID                          | 命令族                                          |
| -------------------------------- | ----------------------------------------------- |
| cargo-lib-codex-native-queue     | `cargo test --lib codex_native_queue`           |
| cargo-lib-codex-actions          | `cargo test --lib codex_actions`                |
| cargo-test-codex-ipc-remote-uia  | `cargo test --features hook-listener --test codex_ipc_remote uia` |
| vitest-mobile-native-queue       | `pnpm exec vitest run <原生队列移动端用例集>`   |
| pnpm-check-i18n                  | `pnpm check:i18n`                               |
| pnpm-format-check                | `pnpm format:check`                             |
| pnpm-build-mobile                | `pnpm build:mobile`                             |
| cargo-fmt-check                  | `cargo fmt --all -- --check`                    |
| git-diff-check                   | `git diff --check`                              |

资源纪律（lib 单元测试目标巨大，默认 profile 会 OOM）：

  * 专用 target 目录 `src-tauri/target/win-native-queue-gates`（默认 profile
    不用；产物不入库，src-tauri/target/ 已被 .gitignore 忽略）；
  * `CARGO_PROFILE_TEST_DEBUG=0` / `CARGO_PROFILE_DEV_DEBUG=0` /
    `CARGO_INCREMENTAL=0` / `CARGO_BUILD_JOBS=1`（保留 debug assertions）；
  * **同一时刻只准一个 cargo**：用 `src-tauri/target/win-native-queue-gates.lock`
    的独占文件句柄做互斥，抢不到锁就等待（不抢跑、不并行）。仓库内另有其它
    代理/会话在跑 cargo，锁等待属正常现象；
  * **reader 真进程门禁必须在带 `--features native-queue-reader-tests` 的构建
    之后跑**：同一 target dir 下不同 feature 变体会互相覆盖 `tuvis.exe`。

失败处置：报告**首个失败检查点**并继续跑**不依赖它**的项（尾部的纯静态检查
如 `cargo fmt --check` / `git diff --check` / `pnpm check:i18n` 与编译产物无关，
继续跑完能给 reviewer 完整视图）。最终退出码非零表示至少一项未过。

安全边界：本脚本不启动候选、不配对、不发送、不读真机 `~/.codex`、不改源码；
只运行门禁命令并落一份结果 JSON。结果 JSON 不含命令行里的凭据（本仓门禁
命令本身不含凭据）。

.EXAMPLE
# 全量跑九项（会真实调用 cargo / pnpm / git，耗时较长）
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/run-native-queue-gates.ps1

.EXAMPLE
# 只跑前两项 cargo 门禁并干跑（-DryRun 只打印命令与命中数解析口径，不执行）
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/run-native-queue-gates.ps1 -Gate cargo-lib-codex-native-queue -DryRun
#>
[CmdletBinding()]
param(
    # 只跑指定门禁（可重复）；不指定则跑全部九项。
    [string[]]$Gate = @(),
    # 只打印将要执行的命令与门禁 ID，不真正执行。
    [switch]$DryRun,
    # 结果 JSON 输出路径；相对路径按仓库根解析。默认写到专用结果目录。
    [string]$Output = '',
    # 等待 cargo 互斥锁的最长秒数（默认 1800）。
    [int]$LockTimeoutSeconds = 1800
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
# 子进程输出里的中文按 UTF-8 解码；控制台也切到 UTF-8，避免门禁输出里的中文
# 变成乱码（乱码会让 reviewer 无法核对命中数与失败原因）。
try {
    [Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
    $OutputEncoding = [System.Text.UTF8Encoding]::new($false)
} catch {
    # 某些宿主不支持改控制台编码；不影响门禁判定。
}

# ---------------------------------------------------------------- 门禁定义

# 每项门禁：ID、标签、可执行文件、参数、命中数解析正则、是否依赖 cargo 编译产物。
# 命中数口径：cargo 取 `test result: ok. N passed` 的 N；vitest 取 `Tests  N passed`
# 的 N；pnpm/git 类无"命中数"概念的用 1（表示该项确实执行过且退出码为 0）。
$script:Gates = @(
    [pscustomobject]@{
        Id = 'cargo-lib-codex-native-queue'
        Label = 'cargo test --lib codex_native_queue'
        Exe = 'cargo'
        Args = @('test', '--manifest-path', 'src-tauri/Cargo.toml', '--locked', '--offline',
            '--target', 'x86_64-pc-windows-msvc', '--lib', 'codex_native_queue', '-j', '1')
        HitPattern = 'test result:\s*\w+\.\s*(\d+)\s+passed'
        NeedsCargo = $true
        DependsOnCargoBuild = $false
    },
    [pscustomobject]@{
        Id = 'cargo-lib-codex-actions'
        Label = 'cargo test --lib codex_actions'
        Exe = 'cargo'
        Args = @('test', '--manifest-path', 'src-tauri/Cargo.toml', '--locked', '--offline',
            '--target', 'x86_64-pc-windows-msvc', '--lib', 'codex_actions', '-j', '1')
        HitPattern = 'test result:\s*\w+\.\s*(\d+)\s+passed'
        NeedsCargo = $true
        DependsOnCargoBuild = $false
    },
    [pscustomobject]@{
        Id = 'cargo-test-codex-ipc-remote-uia'
        Label = 'cargo test --features hook-listener --test codex_ipc_remote uia'
        Exe = 'cargo'
        Args = @('test', '--manifest-path', 'src-tauri/Cargo.toml', '--locked', '--offline',
            '--target', 'x86_64-pc-windows-msvc', '--features', 'hook-listener',
            '--test', 'codex_ipc_remote', 'uia', '-j', '1')
        HitPattern = 'test result:\s*\w+\.\s*(\d+)\s+passed'
        NeedsCargo = $true
        DependsOnCargoBuild = $false
    },
    [pscustomobject]@{
        Id = 'vitest-mobile-native-queue'
        Label = 'pnpm exec vitest run <原生队列移动端用例集>'
        Exe = 'pnpm'
        Args = @('exec', 'vitest', 'run',
            'tests/mobile/CodexNativeQueueFlow.test.tsx',
            'tests/mobile/CodexSendFlow.test.tsx',
            'tests/mobile/MessageComposer.test.tsx',
            'tests/mobile/SessionDetailCodex.test.tsx',
            'tests/mobile/CodexUiaObserved.test.tsx',
            'tests/mobile/CodexUiaRecovery.test.tsx',
            'tests/mobile/CodexAdaptSheet.test.tsx')
        HitPattern = 'Tests\s+(\d+)\s+passed'
        NeedsCargo = $false
        DependsOnCargoBuild = $false
    },
    [pscustomobject]@{
        Id = 'pnpm-check-i18n'
        Label = 'pnpm check:i18n'
        Exe = 'pnpm'
        Args = @('check:i18n')
        HitPattern = ''
        NeedsCargo = $false
        DependsOnCargoBuild = $false
    },
    [pscustomobject]@{
        Id = 'pnpm-format-check'
        Label = 'pnpm format:check'
        Exe = 'pnpm'
        Args = @('format:check')
        HitPattern = ''
        NeedsCargo = $false
        DependsOnCargoBuild = $false
    },
    [pscustomobject]@{
        Id = 'pnpm-build-mobile'
        Label = 'pnpm build:mobile'
        Exe = 'pnpm'
        Args = @('build:mobile')
        HitPattern = ''
        NeedsCargo = $false
        DependsOnCargoBuild = $false
    },
    [pscustomobject]@{
        Id = 'cargo-fmt-check'
        Label = 'cargo fmt --all -- --check'
        Exe = 'cargo'
        Args = @('fmt', '--manifest-path', 'src-tauri/Cargo.toml', '--all', '--', '--check')
        HitPattern = ''
        NeedsCargo = $false
        DependsOnCargoBuild = $false
    },
    [pscustomobject]@{
        Id = 'git-diff-check'
        Label = 'git diff --check'
        Exe = 'git'
        Args = @('diff', '--check')
        HitPattern = ''
        NeedsCargo = $false
        DependsOnCargoBuild = $false
    }
)

# reader 真进程门禁（R6 §8）：必须在带 `--features native-queue-reader-tests`
# 的构建**之后**跑。同 target dir 下不同 feature 变体会互相覆盖 tuvis.exe，
# 因此本脚本单独为它准备一次带该 feature 的构建，并把它排在 lib 门禁之后。
$script:ReaderProcessGate = [pscustomobject]@{
    Id = 'cargo-test-native-queue-reader-process'
    Label = 'cargo test --features native-queue-reader-tests --test native_queue_reader_process'
    Exe = 'cargo'
    Args = @('test', '--manifest-path', 'src-tauri/Cargo.toml', '--locked', '--offline',
        '--target', 'x86_64-pc-windows-msvc', '--features', 'native-queue-reader-tests',
        '--test', 'native_queue_reader_process', '-j', '1')
    HitPattern = 'test result:\s*\w+\.\s*(\d+)\s+passed'
    NeedsCargo = $true
    DependsOnCargoBuild = $false
}

# ---------------------------------------------------------------- 路径与常量

$script:RepoRoot = Split-Path -Parent $PSScriptRoot
$script:TauriRoot = Join-Path $script:RepoRoot 'src-tauri'
$script:GateTargetDir = Join-Path $script:TauriRoot 'target\win-native-queue-gates'
$script:GateBuildDir = Join-Path $script:TauriRoot 'target\win-native-queue-gates-build'
$script:GateLockPath = Join-Path $script:TauriRoot 'target\win-native-queue-gates.lock'
$script:ResultDir = Join-Path $script:TauriRoot 'target\win-native-queue-artifacts\records'

# ---------------------------------------------------------------- 小工具

$script:GateLog = New-Object System.Collections.ArrayList

function Write-GateLine([string]$Text) {
    # 写进脚本级日志缓冲而不是函数返回管道：Invoke-GateCommand 的返回值必须
    # 只有结果对象，否则日志行会被当成结果混进汇总。
    [void]$script:GateLog.Add($Text)
}

function Resolve-GateExecutable([string]$Name) {
    # Windows 上 pnpm/cargo 是 .cmd；直接用 Get-Command 解析，避免依赖 PATHEXT。
    $command = Get-Command $Name -CommandType Application -ErrorAction SilentlyContinue |
        Select-Object -First 1
    if ($null -eq $command) {
        $command = Get-Command ($Name + '.cmd') -CommandType Application -ErrorAction SilentlyContinue |
            Select-Object -First 1
    }
    if ($null -eq $command) {
        return $null
    }
    return $command.Source
}

function Get-HitCount([string]$Output, [string]$Pattern) {
    if ([string]::IsNullOrWhiteSpace($Pattern)) { return 1 }
    $matches = [regex]::Matches($Output, $Pattern)
    if ($matches.Count -eq 0) { return 0 }
    # 取最后一次汇总行（cargo 会在结尾再打一次 test result）。
    $last = $matches[$matches.Count - 1]
    $value = 0
    if ([int]::TryParse($last.Groups[1].Value, [ref]$value)) {
        return $value
    }
    return 0
}

function Get-Sha256Text([string]$Text) {
    $sha = [System.Security.Cryptography.SHA256]::Create()
    try {
        $bytes = $sha.ComputeHash([System.Text.Encoding]::UTF8.GetBytes($Text))
    } finally {
        $sha.Dispose()
    }
    return (($bytes | ForEach-Object { $_.ToString('x2') }) -join '')
}

# ---------------------------------------------------------------- 门禁执行

function Invoke-GateCommand($GateDefinition) {
    $exePath = Resolve-GateExecutable $GateDefinition.Exe
    if ($null -eq $exePath) {
        return [pscustomobject]@{
            ExitCode = 127
            Output = ("未找到可执行文件: {0}" -f $GateDefinition.Exe)
            HitCount = 0
            Command = ($GateDefinition.Label)
            Executable = $null
        }
    }
    $argList = @($GateDefinition.Args)
    Write-GateLine ("GATE_RUN={0}" -f $GateDefinition.Id)
    Write-GateLine ("GATE_CMD={0} {1}" -f $GateDefinition.Exe, ($argList -join ' '))
    $previousLocation = Get-Location
    $global:LASTEXITCODE = 0
    # 子进程把普通进度行写到 stderr（pnpm/cargo 都会）。在
    # $ErrorActionPreference='Stop' 下，2>&1 会把 stderr 行变成终止性错误，
    # 因此这里显式把原生命令的错误偏好调成 Continue，按真实退出码判定成败。
    $previousErrorAction = $ErrorActionPreference
    try {
        Set-Location -LiteralPath $script:RepoRoot
        $ErrorActionPreference = 'Continue'
        $output = & $exePath @argList 2>&1 | Out-String
        $exitCode = $LASTEXITCODE
    } catch {
        $output = ("命令执行异常: {0}" -f $_.Exception.Message)
        $exitCode = 1
    } finally {
        $ErrorActionPreference = $previousErrorAction
        Set-Location -LiteralPath $previousLocation
    }
    $hitCount = Get-HitCount $output $GateDefinition.HitPattern
    Write-GateLine ("GATE_EXIT={0} code={1}" -f $GateDefinition.Id, $exitCode)
    Write-GateLine ("GATE_HITS={0} count={1}" -f $GateDefinition.Id, $hitCount)
    return [pscustomobject]@{
        ExitCode = [int]$exitCode
        Output = $output
        HitCount = [int]$hitCount
        Command = ($GateDefinition.Label + ' ' + ($argList -join ' '))
        Executable = $exePath
    }
}

# ---------------------------------------------------------------- 主流程

$exitCode = 1
$results = New-Object System.Collections.ArrayList
$firstFailure = $null
$startedAt = (Get-Date).ToUniversalTime()

try {
    $selected = @($script:Gates)
    if ($Gate.Count -gt 0) {
        $selected = @($script:Gates | Where-Object { $Gate -contains $_.Id })
        foreach ($requested in $Gate) {
            if (@($script:Gates | Where-Object { $_.Id -eq $requested }).Count -eq 0) {
                throw "未知门禁 ID: $requested（可用: $(@($script:Gates | ForEach-Object { $_.Id }) -join ', ')）"
            }
        }
    }

    Write-GateLine ("GATES_TOTAL={0}" -f $selected.Count)
    Write-GateLine ("GATE_TARGET_DIR={0}" -f $script:GateTargetDir)
    Write-GateLine ("GATES_STARTED_AT={0}" -f $startedAt.ToString('yyyy-MM-ddTHH:mm:ssZ'))

    if ($DryRun) {
        foreach ($gateDefinition in $selected) {
            Write-GateLine ("GATE_DRYRUN={0}" -f $gateDefinition.Id)
            Write-GateLine ("GATE_CMD={0} {1}" -f $gateDefinition.Exe, (@($gateDefinition.Args) -join ' '))
            Write-GateLine ("GATE_HITS={0} count=0" -f $gateDefinition.Id)
        }
        Write-GateLine 'GATES_RESULT=DRYRUN'
        $exitCode = 0
    } else {
        # 专用 target + 低资源配置。lib 单元测试目标巨大，默认 profile 会 OOM。
        $previousEnv = @{}
        $envOverrides = [ordered]@{
            CARGO_TARGET_DIR = $script:GateTargetDir
            CARGO_BUILD_BUILD_DIR = $script:GateBuildDir
            CARGO_BUILD_JOBS = '1'
            CARGO_INCREMENTAL = '0'
            CARGO_PROFILE_DEV_DEBUG = '0'
            CARGO_PROFILE_TEST_DEBUG = '0'
            CARGO_PROFILE_DEV_DEBUG_ASSERTIONS = 'true'
            CARGO_PROFILE_TEST_DEBUG_ASSERTIONS = 'true'
        }
        foreach ($name in $envOverrides.Keys) {
            $previousEnv[$name] = [Environment]::GetEnvironmentVariable($name, 'Process')
            [Environment]::SetEnvironmentVariable($name, $envOverrides[$name], 'Process')
        }
        $lockHandle = $null
        try {
            [IO.Directory]::CreateDirectory((Split-Path -Parent $script:GateLockPath)) | Out-Null
            # 同一时刻只准一个 cargo：独占文件句柄做互斥，抢不到就等待。
            $deadline = (Get-Date).AddSeconds($LockTimeoutSeconds)
            $waiting = $false
            while ($true) {
                try {
                    $lockHandle = [IO.File]::Open($script:GateLockPath, [IO.FileMode]::OpenOrCreate,
                        [IO.FileAccess]::ReadWrite, [IO.FileShare]::None)
                    break
                } catch [IO.IOException] {
                    if ((Get-Date) -ge $deadline) {
                        throw ("等待 cargo 互斥锁超时（{0} 秒）；可能有其它 cargo 仍在运行" -f $LockTimeoutSeconds)
                    }
                    if (-not $waiting) {
                        Write-GateLine ("GATE_LOCK_WAIT={0}" -f $script:GateLockPath)
                        $waiting = $true
                    }
                    Start-Sleep -Milliseconds 1000
                }
            }
            Write-GateLine 'GATE_LOCK=ACQUIRED'

            foreach ($gateDefinition in $selected) {
                $outcome = Invoke-GateCommand $gateDefinition
                [void]$results.Add([pscustomobject]@{
                    id = $gateDefinition.Id
                    label = $gateDefinition.Label
                    command = $outcome.Command
                    exitCode = $outcome.ExitCode
                    hitCount = $outcome.HitCount
                    outputSha256 = Get-Sha256Text $outcome.Output
                    outputTail = ($outcome.Output -split "`r?`n" | Select-Object -Last 20) -join "`n"
                })
                if ($outcome.ExitCode -ne 0 -and $null -eq $firstFailure) {
                    $firstFailure = $gateDefinition.Id
                    Write-GateLine ("GATE_FIRST_FAILURE={0}" -f $gateDefinition.Id)
                }
            }

            # reader 真进程门禁：必须在带 --features native-queue-reader-tests 的
            # 构建之后跑，且不能与 lib 门禁的 tuvis.exe 变体互相覆盖。
            if ($Gate.Count -eq 0 -or $Gate -contains $script:ReaderProcessGate.Id) {
                $buildGate = [pscustomobject]@{
                    Id = 'cargo-build-native-queue-reader-tests'
                    Label = 'cargo build --features native-queue-reader-tests'
                    Exe = 'cargo'
                    Args = @('build', '--manifest-path', 'src-tauri/Cargo.toml', '--locked', '--offline',
                        '--target', 'x86_64-pc-windows-msvc', '--features', 'native-queue-reader-tests',
                        '--bin', 'tuvis', '-j', '1')
                    HitPattern = ''
                }
                $buildOutcome = Invoke-GateCommand $buildGate
                [void]$results.Add([pscustomobject]@{
                    id = $buildGate.Id
                    label = $buildGate.Label
                    command = $buildOutcome.Command
                    exitCode = $buildOutcome.ExitCode
                    hitCount = $buildOutcome.HitCount
                    outputSha256 = Get-Sha256Text $buildOutcome.Output
                    outputTail = ($buildOutcome.Output -split "`r?`n" | Select-Object -Last 20) -join "`n"
                })
                if ($buildOutcome.ExitCode -eq 0) {
                    $readerOutcome = Invoke-GateCommand $script:ReaderProcessGate
                    [void]$results.Add([pscustomobject]@{
                        id = $script:ReaderProcessGate.Id
                        label = $script:ReaderProcessGate.Label
                        command = $readerOutcome.Command
                        exitCode = $readerOutcome.ExitCode
                        hitCount = $readerOutcome.HitCount
                        outputSha256 = Get-Sha256Text $readerOutcome.Output
                        outputTail = ($readerOutcome.Output -split "`r?`n" | Select-Object -Last 20) -join "`n"
                    })
                    if ($readerOutcome.ExitCode -ne 0 -and $null -eq $firstFailure) {
                        $firstFailure = $script:ReaderProcessGate.Id
                        Write-GateLine ("GATE_FIRST_FAILURE={0}" -f $script:ReaderProcessGate.Id)
                    }
                } elseif ($null -eq $firstFailure) {
                    $firstFailure = $buildGate.Id
                    Write-GateLine ("GATE_FIRST_FAILURE={0}" -f $buildGate.Id)
                }
            }

            Write-GateLine ("GATE_LOCK=RELEASED")
        } finally {
            if ($null -ne $lockHandle) { $lockHandle.Dispose() }
            foreach ($name in $previousEnv.Keys) {
                [Environment]::SetEnvironmentVariable($name, $previousEnv[$name], 'Process')
            }
        }

        $failed = @($results | Where-Object { $_.exitCode -ne 0 })
        if ($failed.Count -eq 0) {
            Write-GateLine 'GATES_RESULT=PASS'
            $exitCode = 0
        } else {
            Write-GateLine ("GATES_RESULT=FAIL failed={0}" -f $failed.Count)
            Write-GateLine ("GATES_FIRST_FAILURE={0}" -f $(if ($null -eq $firstFailure) { 'unknown' } else { $firstFailure }))
            $exitCode = 1
        }
    }
} catch {
    Write-GateLine ('GATES_FAILED=' + $_.Exception.Message)
    $exitCode = 1
} finally {
    $finishedAt = (Get-Date).ToUniversalTime()
    $summary = [ordered]@{
        schema = 'tuvis.nq.phase1-gates.v1'
        startedAt = $startedAt.ToString('yyyy-MM-ddTHH:mm:ssZ')
        finishedAt = $finishedAt.ToString('yyyy-MM-ddTHH:mm:ssZ')
        durationSeconds = [math]::Round(($finishedAt - $startedAt).TotalSeconds, 1)
        targetDir = $script:GateTargetDir
        buildDir = $script:GateBuildDir
        dryRun = [bool]$DryRun
        firstFailure = $firstFailure
        gates = @($results | ForEach-Object {
                [ordered]@{
                    id = $_.id
                    label = $_.label
                    command = $_.command
                    exitCode = $_.exitCode
                    hitCount = $_.hitCount
                    outputSha256 = $_.outputSha256
                    outputTail = $_.outputTail
                }
            })
    }
    $json = ConvertTo-Json -InputObject $summary -Depth 8
    $outputPath = $Output
    if ([string]::IsNullOrWhiteSpace($outputPath)) {
        [IO.Directory]::CreateDirectory($script:ResultDir) | Out-Null
        $outputPath = Join-Path $script:ResultDir (
            'nq-phase1-gates-' + $startedAt.ToString('yyyyMMdd-HHmmss') + '.json')
    } elseif (-not [IO.Path]::IsPathRooted($outputPath)) {
        $outputPath = Join-Path $script:RepoRoot $outputPath
    }
    try {
        [IO.Directory]::CreateDirectory((Split-Path -Parent $outputPath)) | Out-Null
        [IO.File]::WriteAllText($outputPath, $json, [System.Text.UTF8Encoding]::new($false))
        Write-GateLine ("GATES_REPORT={0}" -f $outputPath)
    } catch {
        Write-GateLine ('GATES_REPORT_FAILED=' + $_.Exception.Message)
    }
    # 日志最后统一输出（缓冲是为了不污染 Invoke-GateCommand 的返回值）。
    foreach ($line in $script:GateLog) {
        Write-Output $line
    }
}

exit $exitCode
