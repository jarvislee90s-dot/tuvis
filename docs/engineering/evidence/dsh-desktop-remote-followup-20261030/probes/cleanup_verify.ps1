[Console]::OutputEncoding = [Text.Encoding]::UTF8
$ErrorActionPreference = 'Continue'
Write-Output "NOW=$([DateTime]::Now.ToString('o'))"
Write-Output "TEST_ROOT_EXISTS=$(Test-Path -LiteralPath 'E:\LLMproject\dsh-followup-20261030')"
Write-Output "JUNCTION_EXISTS=$(Test-Path -LiteralPath 'E:\LLMproject\dsh-followup-20261030\中文 安装 路径')"
Write-Output "INSTALL_EXE_EXISTS=$(Test-Path -LiteralPath 'D:\Program Files\Deepseek-Harness\DeepSeek Harness.exe')"
Write-Output "SHADOW_EXISTS=$(Test-Path -LiteralPath 'E:\LLMproject\dsh-followup-20261030\影子 Home 空格')"

$procs = Get-CimInstance Win32_Process | Where-Object {
    ($_.ExecutablePath -and $_.ExecutablePath -match 'Deepseek-Harness|dsh-desktop-host') -or
    ($_.Name -eq 'DeepSeek Harness.exe')
}
Write-Output "DSH_PROCESSES=$(@($procs).Count)"
$dshPids = @($procs | ForEach-Object { $_.ProcessId })
$listen = Get-NetTCPConnection -State Listen -ErrorAction SilentlyContinue | Where-Object { $dshPids -contains $_.OwningProcess }
Write-Output "DSH_LISTENERS=$(@($listen).Count)"
$pipes = @([IO.Directory]::GetFiles('\\.\pipe\') | Where-Object { $_ -match 'tuvis_pipe' })
Write-Output "TUVIS_PIPES=$($pipes.Count)"

$profile = Join-Path $env:USERPROFILE '.dsh\profiles\desktop'
foreach ($name in @('package.json','cordis.patch.yml','cordis.yml','pnpm-workspace.yaml')) {
    $p = Join-Path $profile $name
    if (Test-Path -LiteralPath $p) {
        $i = Get-Item -LiteralPath $p
        Write-Output ("REAL_PROFILE {0} len={1} mtime={2} sha256={3}" -f $name,$i.Length,$i.LastWriteTime.ToString('yyyy-MM-dd HH:mm:ss'),(Get-FileHash -LiteralPath $p -Algorithm SHA256).Hash)
    }
}
Write-Output "DSH_HOME_ENV=${env:DSH_HOME} TUVIS_HOME_ENV=${env:TUVIS_HOME}"
