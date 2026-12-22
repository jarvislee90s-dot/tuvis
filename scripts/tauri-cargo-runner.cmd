@echo off
rem Tauri build.runner shim (Windows).
rem
rem Tauri v2 invokes: [cmd] [cargo-subcommand] [runner.args...] [cargo-flags...]
rem i.e. the cargo subcommand is inserted BETWEEN cmd and args. Putting a
rem script into args yields `bash.exe run <script> --flags`, which makes bash
rem try to execute a file named "run" (2026-12-12 observed failure).
rem So this shim is used as cmd with NO args; it forwards everything to
rem scripts/tauri-cargo-runner.sh -> .tmp-cargo-lock/run.sh (serialized).
rem
rem ASCII only: cmd.exe reads .cmd as ANSI, so non-ASCII comments corrupt it.
rem
rem HARD RULE: never fall back to a bare "bash". On Windows a bare `bash`
rem resolves to C:\Windows\System32\bash.exe (the WSL relay), which dies with
rem "execvpe(/bin/bash) failed" when no WSL distro is installed. We therefore
rem probe known Git Bash locations, then PATH, and finally try `git --exec-path`
rem to derive the install root. If none exists we fail loudly.
setlocal EnableDelayedExpansion

set "GIT_BASH=%TUVIS_GIT_BASH%"
if defined GIT_BASH if not exist "%GIT_BASH%" set "GIT_BASH="
for %%P in (
  "D:\Program Files\Git\usr\bin\bash.exe"
  "C:\Program Files\Git\usr\bin\bash.exe"
  "D:\Program Files (x86)\Git\usr\bin\bash.exe"
  "C:\Program Files (x86)\Git\usr\bin\bash.exe"
  "%LOCALAPPDATA%\Programs\Git\usr\bin\bash.exe"
) do (
  if not defined GIT_BASH if exist "%%~P" set "GIT_BASH=%%~P"
)

rem Fall back to `git` on PATH: derive <root>/usr/bin/bash.exe from its libexec.
if not defined GIT_BASH (
  for /f "usebackq delims=" %%G in (`git --exec-path 2^>nul`) do (
    if not defined GIT_BASH if exist "%%~G\..\..\usr\bin\bash.exe" set "GIT_BASH=%%~fG\..\..\usr\bin\bash.exe"
  )
)

rem Last resort: a PATH entry literally named bash.exe, but only if it is NOT
rem the WSL relay under System32.
if not defined GIT_BASH (
  for /f "usebackq delims=" %%B in (`where bash.exe 2^>nul`) do (
    if not defined GIT_BASH (
      echo %%~B | find /i "\Windows\System32\bash.exe" >nul || set "GIT_BASH=%%~B"
    )
  )
)

if not defined GIT_BASH (
  echo [tauri-cargo-runner] Git Bash not found; refusing to fall back to WSL bash.>&2
  echo [tauri-cargo-runner] Install Git for Windows or set TUVIS_GIT_BASH to bash.exe.>&2
  exit /b 3
)

rem Pass the workspace root (<root>\scripts\ parent) to the .sh: cmd already
rem resolved %~dp0, so bash does not need dirname/cd (its PATH may lack usr/bin).
for %%R in ("%~dp0..") do set "TUVIS_WORKSPACE_ROOT=%%~fR"
set "RUNNER_SH=%~dp0tauri-cargo-runner.sh"
if defined TUVIS_RUNNER_SH set "RUNNER_SH=%TUVIS_RUNNER_SH%"
if not exist "%RUNNER_SH%" (
  echo [tauri-cargo-runner] runner script missing: %RUNNER_SH%>&2
  exit /b 4
)

"%GIT_BASH%" "%RUNNER_SH%" %*
exit /b %ERRORLEVEL%
