"""在仓库根用系统 /usr/bin/python3 -I -B 调用。--list 只列出允许的单例。

前提是受信 checkout、已构建的 dist-mobile、已安装的标准 stable Rust 和离线
Cargo 缓存。显式提供本机已核实的 OpenCode 2.6.6，浏览器另需已核实的 Node、
Playwright 和 Chromium 缓存。路径检查无法证明第三方软件来源或代码可信度。
"""
import json
import os
from pathlib import Path
from contextlib import contextmanager
import pwd
import re
import secrets
import shutil
import signal
import stat
import string
import subprocess
import sys
import time

FIXTURE = Path(__file__).absolute().parent
REPO = FIXTURE.parents[3]
RUST = REPO/"src-tauri"
TMP = Path("/private/tmp")
SHARED = Path("/Users/Shared")
MARKER = b"isolated-r3-only\n"
PROJECTS = {"create", "sentence", "restore"}
# 固定审批范围，不从命令行、环境或测试发现结果扩权。
CASES = {
    "managed": "remote::opencode_r3::r3_product_lifecycle_managed_bare",
    "install": "remote::opencode_r3::r3_product_lifecycle_install_eof",
    "extra": "remote::opencode_r3::boundary::r3_product_lifecycle_extra_loopback",
    "cold": "remote::opencode_r3::windows::r3_product_lifecycle_cold_windows",
    "service": "remote::opencode_r3::restart::r3_product_lifecycle_native_service_restart",
    "http": "remote::opencode_r3::restart::r3_product_lifecycle_control_bridge_http",
    "plain": "remote::opencode_r3::windows::shared::r3_product_lifecycle_shared_plain",
    "txt": "remote::opencode_r3::windows::shared::r3_product_lifecycle_shared_txt",
    "png": "remote::opencode_r3::windows::shared::r3_product_lifecycle_shared_png",
    "create": "remote::opencode_r3::windows::launch::r3_product_lifecycle_create_empty",
    "sentence": "remote::opencode_r3::windows::launch::r3_product_lifecycle_create_sentence",
    "restore": "remote::opencode_r3::windows::launch::r3_product_lifecycle_restore_archived",
    "fifo": "remote::opencode_r3::windows::shared::fifo::r3_product_lifecycle_shared_fifo",
    "modes": "remote::opencode_r3::windows::shared::fifo::modes::r3_product_lifecycle_shared_modes",
    "stop": "remote::opencode_r3::windows::shared::fifo::modes::r3_product_lifecycle_shared_stop",
    "controls": "remote::opencode_r3::windows::shared::fifo::controls::r3_product_lifecycle_shared_controls",
    "rebind": "remote::opencode_r3::windows::shared::fifo::controls::r3_product_lifecycle_single_rebind",
    "form": "remote::opencode_r3::windows::shared::fifo::interactions::r3_product_lifecycle_shared_form",
    "once": "remote::opencode_r3::windows::shared::fifo::interactions::r3_product_lifecycle_shared_once",
    "reject": "remote::opencode_r3::windows::shared::fifo::interactions::r3_product_lifecycle_shared_reject",
    "browser": "remote::opencode_r3::windows::shared::browser::r3_product_lifecycle_browser",
}


class Unsafe(Exception):
    pass


def require(value):
    if not value:
        raise Unsafe()


def canonical(path):
    require(path.is_absolute() and path.resolve(strict=True) == path)
    return path.lstat()


def identity(info):
    return info.st_dev, info.st_ino, info.st_birthtime


def owned(path, directory):
    info = canonical(path)
    require(info.st_uid == os.getuid())
    if directory:
        require(stat.S_ISDIR(info.st_mode) and stat.S_IMODE(info.st_mode) == 0o700)
    else:
        require(stat.S_ISREG(info.st_mode) and stat.S_IMODE(info.st_mode) == 0o600
                and info.st_nlink == 1)
    return identity(info)


def private(path, limit):
    before = owned(path, False)
    with os.fdopen(os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK), "rb") as f:
        require(identity(os.fstat(f.fileno())) == before)
        data = f.read(limit+1)
    require(len(data) <= limit and owned(path, False) == before)
    return data


def create(path, data):
    flags = os.O_CREAT | os.O_EXCL | os.O_WRONLY | os.O_NOFOLLOW
    with os.fdopen(os.open(path, flags, 0o600), "wb") as f:
        f.write(data)
    require(private(path, len(data)) == data)


# 只在登记自有资源的几个指令之间延迟响应中断。子进程不继承屏蔽信号。
SIGNALS = (signal.SIGINT, signal.SIGHUP, signal.SIGTERM)


@contextmanager
def registering():
    pending = []
    previous = {sig: signal.getsignal(sig) for sig in SIGNALS}
    try:
        for sig in SIGNALS:
            signal.signal(sig, lambda *_: pending.append(True))
        yield
    finally:
        for sig, handler in previous.items():
            signal.signal(sig, handler)
    if pending:
        raise InterruptedError()


class Root:
    def __init__(self, parent, prefix, length, registry=None):
        canonical(parent)
        suffix = "".join(secrets.choice(string.ascii_letters + string.digits) for _ in range(length))
        self.path = parent / (prefix+suffix)
        with registering():
            self.path.mkdir(mode=0o700)
            if registry is not None:
                registry.append(self)
        self.key = owned(self.path, True)
        self.dirs = {}
        self.marker = self.path/".r3-owner"
        if parent != SHARED:
            create(self.marker, MARKER)
            self.stamp = owned(self.marker, False)

    def directory(self, name):
        path = self.path/name
        path.mkdir(mode=0o700)
        self.dirs[path] = owned(path, True)
        return path

    def verify(self):
        require(owned(self.path, True) == self.key)
        for path, key in self.dirs.items():
            require(owned(path, True) == key)
        if self.path.parent == SHARED:
            project = self.path/"p"
            require(list(self.path.iterdir()) == [project] and not list(project.iterdir()))
        else:
            require(owned(self.marker, False) == self.stamp and private(self.marker, 32) == MARKER)


def inactive(path):
    check = subprocess.run(["/usr/sbin/lsof", "-nP", "+D", path], capture_output=True,
                           stdin=subprocess.DEVNULL, env={"LANG": "C"}, timeout=20)
    return check.returncode == 1 and not check.stdout and not check.stderr


def inventory(path, device):
    for item in path.iterdir():
        info = item.lstat()
        require(info.st_uid == os.getuid() and info.st_dev == device)
        if stat.S_ISDIR(info.st_mode):
            inventory(item, device)


def release(roots):
    require(shutil.rmtree.avoids_symlink_attacks)
    for project in (r for r in roots if r.path.parent == SHARED):
        live, = [r for r in roots if r.path.name.startswith("r3oc.")]
        require(json.loads(private(live.path/".r3-project.json", 2048)) == project_manifest(project))
    for root in roots:
        root.verify()
        require(inactive(root.path))
        inventory(root.path, root.key[0])
    for root in reversed(roots):
        root.verify()
        if root.path.parent == SHARED:
            (root.path/"p").rmdir()
            root.path.rmdir()
        else:
            shutil.rmtree(root.path)
        require(not os.path.lexists(root.path))


def paths(root, output):
    keys = set()
    for row in output.splitlines():
        if "/" in row:
            key, value = row.split(None, 1)
            path = Path(value.strip())
            require(path.is_absolute() and path.resolve() == path and path.is_relative_to(root))
            keys.add(key)
    require(len(keys) == 10 and sum("/" in row for row in output.splitlines()) == 10)


def result(name, output):
    lines = [line for line in output.splitlines() if line.strip()]
    require(len(lines) == 3 and lines[:2] == ["running 1 test", f"test {name} ... ok"])
    require(re.fullmatch(r"test result: ok\. 1 passed; 0 failed; 0 ignored; 0 measured; "
                         r"\d+ filtered out; finished in [0-9.]+s", lines[2]))


def evidence(slot, report):
    # 只投影可穷举的计数，其他业务细节由同树 Rust 正式断言核验。
    require(isinstance(report, dict))
    expected = {"install": 0, "managed": 2, "http": 2, "service": 3, "cold": 3,
                "extra": 3, "create": 3, "sentence": 3, "restore": 3}.get(slot, 4)
    count = "collected" if slot in {"install", "http", "service", "extra"} else "ownedCollected"
    checks = {count: expected}
    if slot == "install":
        checks.update(uncollected=0, installUncollected=0, installCollected=1,
                      terminalFailures=0, serviceFailures=0)
        require(set(report) == set(checks) | {"installObservation"})
    else:
        checks["revoked"] = 2 if slot == "browser" else 1
    if slot in PROJECTS:
        checks["deliveries"] = 1
    for key, value in checks.items():
        require(type(report.get(key)) is int and report[key] == value)
    observed = report.get("installCollected")
    require(type(observed) is int and observed in (0, 1))
    require(report.get("installObservation") ==
            ("registration_observed" if observed else "registration_not_observed"))
    checks["installCollected"] = observed
    if slot == "browser":
        ui = report.get("browser")
        fixed = dict(cards=3, visiblePair=2, pairs=1, detailReads=2, wrongOriginOrWrite=0, errors=0)
        require(isinstance(ui, dict) and set(ui) == set(fixed) | {"staticOk", "sse"})
        require(all(type(n) is int for n in ui.values()) and ui["sse"] > 0 and ui["staticOk"] >= 2)
        require(all(ui[k] == v for k, v in fixed.items()))
        checks.update(fixed)
    return checks


# 不拼接不受信字符串。正式程序只能读指定映像、夹具、移动包和自己的目录。
PROFILE = """
(version 1)
(allow default)
(deny network-outbound (remote ip "*:*"))
(allow network-outbound (remote ip "localhost:*"))
(deny network-bind (local ip "*:*"))
(allow network-bind (local ip "localhost:*"))
(deny file-write*)
(allow file-write* (subpath (param "ROOT")) (literal "/dev/null")
       (literal "/dev/ptmx") (literal "/dev/tty") (regex #"^/dev/ttys[0-9]+$"))
(deny file-read-data (subpath "/Users") (subpath (param "ACCOUNT"))
      (subpath "/private/tmp") (subpath "/Volumes"))
(allow file-read-data (subpath (param "ROOT")) (subpath (param "FIXTURE"))
      (subpath (param "MOBILE")) (literal (param "BIN")) (literal (param "TEST")))
(deny process-exec)
(allow process-exec (literal (param "BIN")) (literal (param "TEST"))
      (literal "/usr/bin/python3") (literal (param "PYTHON")) (literal (param "PYTHON_APP"))
      (literal "/usr/bin/xcrun") (literal "/usr/bin/xcode-select")
      (literal "/usr/bin/env") (literal "/bin/sh")
      (literal "/usr/sbin/lsof") (literal "/usr/bin/git") (literal "/usr/bin/stat")
      (literal "/usr/bin/xargs") (literal "/usr/bin/cut") (literal "/usr/bin/shasum")
      (regex #"^/(Library/Developer/CommandLineTools|Applications/Xcode[.]app/Contents/Developer)/usr/bin/(python3([.][0-9]+)?|git)$"))
(deny process-exec (literal "/usr/bin/open") (literal "/usr/bin/osascript"))
"""
PROJECT_PROFILE = """
; D21 的 /bin/sh 在部分 macOS 上会选择系统 bash 映像。
(allow process-exec (literal "/bin/bash"))
(allow file-read-data (subpath (param "PROJECT")))
(deny file-write* (subpath (param "PROJECT")))
"""
# 与交付相同的固定 shell 转交形式，终点仅打印空环境，不接受外部命令。
PROJECT_PROBE = ("/usr/bin/env", "-i", "PATH=/usr/bin:/bin", "/bin/sh", "-c",
                 'exec "$@"', "sh", "/usr/bin/env", "-i")
BLOCKED = "http://127.0.0.1:1"
DIRECT = "127.0.0.1,localhost,::1"
COMMON = dict(LANG="en_US.UTF-8", HTTP_PROXY=BLOCKED, HTTPS_PROXY=BLOCKED,
              ALL_PROXY=BLOCKED, http_proxy=BLOCKED, https_proxy=BLOCKED,
              NO_PROXY=DIRECT, no_proxy=DIRECT)
ENV_DIRS = dict(HOME="h", TUVIS_HOME="h/.tuvis", TMPDIR="t", TMUX_TMPDIR="t",
                XDG_CONFIG_HOME="h/.config", XDG_CACHE_HOME="h/.cache",
                XDG_DATA_HOME="h/.local/share", XDG_STATE_HOME="h/.local/state")


def trusted(path, directory=False):
    info = canonical(path)
    require(info.st_uid in (0, os.getuid()) and not info.st_mode & 0o022)
    if directory:
        require(stat.S_ISDIR(info.st_mode))
    else:
        require(stat.S_ISREG(info.st_mode) and os.access(path, os.X_OK))
    return identity(info)


def system_parent(path):
    info = canonical(path)
    require(info.st_uid == 0 and stat.S_ISDIR(info.st_mode) and info.st_mode & stat.S_ISVTX)


def ancestry(path):
    for parent in (path, *path.parents):
        for name in (".git", ".opencode", "opencode.json", "opencode.jsonc", "AGENTS.md",
                     ".env", ".env.local", ".npmrc", ".gitconfig"):
            require(not os.path.lexists(parent/name))


def project_manifest(project):
    project.verify()
    p = project.path/"p"
    return dict(path=str(p), device=project.dirs[p][0], inode=project.dirs[p][1],
                parentDevice=project.key[0], parentInode=project.key[1])


def live_env(root, binary, user, project, browser):
    require(not (project and browser))
    for name in ("p", "t", "bin", "h", "h/.local", "h/.local/share", "h/.local/state",
                 "h/.config", "h/.cache", "h/.tuvis"):
        root.directory(name)
    (root.path/"bin/opencode").symlink_to(binary)
    for tool in ("/usr/bin/python3", "/usr/bin/env", "/usr/bin/git", "/bin/sh",
                 "/usr/sbin/lsof", "/usr/bin/stat", "/usr/bin/xargs", "/usr/bin/cut"):
        (root.path/"bin"/Path(tool).name).symlink_to(tool)
    env = dict(COMMON, USER=user, PATH=str(root.path/"bin"), R3_LIVE_ROOT=str(root.path),
               OPENCODE_BINARY=str(binary), OPENCODE_BIN=str(binary), RUST_BACKTRACE="0",
               SHELL="/bin/sh", TERM="xterm-256color", OPENCODE_DISABLE_AUTOUPDATE="1",
               OPENCODE_DISABLE_MODELS_FETCH="1", GIT_CONFIG_NOSYSTEM="1", GIT_TERMINAL_PROMPT="0")
    env.update({k: str(root.path/v) for k, v in ENV_DIRS.items()})
    if project:
        project.directory("p")
        create(root.path/".r3-project.json", json.dumps(project_manifest(project)).encode())
        env.update(R3_LIVE_PROJECT=str(project.path/"p"), GIT_CEILING_DIRECTORIES=str(project.path))
    if browser:
        env["R3_BROWSER_PROOF"] = "1"
    return env


def python_app():
    # 系统 Python 启动器会再 exec 同版本框架内的真实映像，不能放行整个开发工具目录。
    version = f"{sys.version_info.major}.{sys.version_info.minor}"
    prefix = Path(sys.base_prefix)
    require(prefix in {Path(base)/"Library/Frameworks/Python3.framework/Versions"/version for base in
                       ("/Library/Developer/CommandLineTools", "/Applications/Xcode.app/Contents/Developer")})
    image = prefix/"Resources/Python.app/Contents/MacOS/Python"
    info = canonical(image)
    require(info.st_uid == 0 and stat.S_ISREG(info.st_mode) and not info.st_mode & 0o022
            and os.access(image, os.X_OK) and not os.access(image, os.W_OK))
    return image


def sandbox(root, account, binary, test, project):
    params = dict(ROOT=root.path, ACCOUNT=account, BIN=binary, TEST=test,
                  PYTHON=Path(sys.executable).resolve(strict=True), PYTHON_APP=python_app(),
                  MOBILE=REPO/"dist-mobile", FIXTURE=FIXTURE)
    if project:
        params["PROJECT"] = project.path
    argv = ["/usr/bin/sandbox-exec"]
    for key, path in params.items():
        argv.extend(["-D", f"{key}={path}"])
    return argv + ["-p", PROFILE + (PROJECT_PROFILE if project else "")]


def failure_counts(output):
    # 只投影同树夹具固定格式中的有限枚举和有界整数，不返回原始行或动态命令。
    modules = {"": "host", "/boundary": "boundary", "/restart": "restart",
               "/windows": "windows", "/windows/launch": "launch", "/windows/shared": "shared",
               "/windows/shared/browser": "browser", "/windows/shared/fifo": "fifo",
               "/windows/shared/fifo/controls": "controls", "/windows/shared/fifo/modes": "modes",
               "/windows/shared/fifo/interactions": "interactions"}
    counts = {}
    for line in output.decode("utf-8", "replace").splitlines():
        match = re.fullmatch(r"thread '[^']+'(?: \([0-9]+\))? panicked at src/remote/opencode_r3"
                             r"([a-z/]*)[.]rs:([1-9][0-9]{0,3}):[0-9]+:", line)
        if match and match[1] in modules:
            counts.update(module=modules[match[1]], line=int(match[2]))
        match = re.fullmatch(r"fixture failure phase=[^ ]* cold=Some\((true|false)\) "
                             r"at Some\(([1-9][0-9]{0,3})\)", line)
        if match:
            counts.update(cold=match[1] == "true", errorLine=int(match[2]))
        match = re.fullmatch(r"fixture teardown success=(?:true|false) installation=\(.*\) "
                             r"collected=Some\(([0-4])\) uncollected=Some\(([0-4])\)", line)
        if match:
            counts.update(collected=int(match[1]), uncollected=int(match[2]))
        match = re.fullmatch(r"fixture (?:cleanup incomplete collected=Some\([0-4]\) "
                             r"uncollected=Some\([0-4]\) )?terminalFailures=Some\(([0-4])\) "
                             r"serviceFailures=Some\(([0-4])\)", line)
        if match:
            counts.update(terminalFailures=int(match[1]), serviceFailures=int(match[2]))
    return counts


class Children:
    """只等待本轮直接子进程。保留尚未退出者的根，不凭 PID 杀进程。"""
    def __init__(self):
        self.active = []

    def launch(self, argv, cwd, env):
        with registering():
            child = subprocess.Popen(argv, cwd=cwd, env=env, stdin=subprocess.DEVNULL,
                                     stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                                     start_new_session=True)
            self.active.append(child)
        return child

    def finish(self, child, seconds, *, exact_test=False):
        output, _ = child.communicate(timeout=seconds)
        self.active.remove(child)
        if exact_test and child.returncode != 0:
            print(json.dumps({"fixtureFailure": failure_counts(output)}), file=sys.stderr)
        require(child.returncode == 0)
        return output.decode()

    def run(self, argv, cwd, env, seconds):
        return self.finish(self.launch(argv, cwd, env), seconds)

    def drain(self):
        for child in self.active:
            child.communicate(timeout=100)
            require(child.poll() is not None)


def artifact(output):
    candidates = []
    for line in output.splitlines():
        row = json.loads(line)
        if row.get("reason") == "compiler-artifact" and row.get("executable"):
            require(row["target"]["name"] == "multi_agents_manager_lib"
                    and row["profile"]["test"] is True
                    and Path(row["manifest_path"]) == RUST/"Cargo.toml")
            candidates.append(Path(row["executable"]))
    require(len(candidates) == 1)
    test = candidates[0]
    require(test.parent == RUST/"target/debug/deps"
            and re.fullmatch("multi_agents_manager_lib-[0-9a-f]+", test.name))
    return test


def compile_test(children, build, account):
    tools = account/".rustup/toolchains/stable-aarch64-apple-darwin/bin"
    for name in ("cargo", "rustc", "rustdoc"):
        trusted(tools/name)
    cache = account/".cargo"
    trusted(cache, True)
    target = RUST/"target"
    if os.path.lexists(target):
        trusted(target, True)
    env = dict(COMMON, PATH=f"{tools}:/usr/bin:/bin:/usr/sbin:/sbin",
               HOME=str(build.directory("home")), TMPDIR=str(build.directory("tmp")),
               CARGO_HOME=str(cache), CARGO_NET_OFFLINE="true", CARGO_TARGET_DIR=str(target),
               RUSTC=str(tools/"rustc"), RUSTDOC=str(tools/"rustdoc"),
               GIT_CONFIG_NOSYSTEM="1", GIT_TERMINAL_PROMPT="0")
    argv = [tools/"cargo", "test", "--manifest-path", RUST/"Cargo.toml", "--locked",
            "--offline", "--config", "profile.test.package.tuvis.debug=0", "-j", "1",
            "--lib", "--no-run", "--message-format=json"]
    return artifact(children.run(argv, REPO, env, 3600))


def browser_env(lab, user, playwright, cache):
    require(Path("/tmp").resolve(strict=True) == TMP)
    env = dict(COMMON, USER=user, PATH=str(lab.directory("bin")), R3_PW=str(playwright),
               PLAYWRIGHT_BROWSERS_PATH=str(cache), COREPACK_ENABLE_NETWORK="0", npm_config_offline="true")
    for key, name in dict(HOME="home", TMPDIR="tmp", XDG_CONFIG_HOME="config",
                          XDG_DATA_HOME="data", XDG_STATE_HOME="state", XDG_CACHE_HOME="cache").items():
        path = lab.directory(name)
        alias = Path("/tmp")/lab.path.name/name
        require(alias.resolve(strict=True) == path)
        env[key] = str(alias)
    return env


def challenge(root, child):
    root.verify()
    for name in ("ready", "response", "result-tmp"):
        require(not os.path.lexists(root.path/(".r3-ui-"+name)))
    request = json.loads(private(root.path/".r3-ui-request", 512))
    require(set(request) == {"pid", "port", "count", "pin"} and child.poll() is None)
    require(type(request["pid"]) is int and request["pid"] == child.pid
            and type(request["port"]) is int and 1023 < request["port"] <= 65535
            and request["count"] == 3 and re.fullmatch("[0-9]{4}", request["pin"]))


def handoff(children, root, child, lab, user, deps):
    node, playwright, cache = deps
    env = browser_env(lab, user, playwright, cache)
    request = root.path/".r3-ui-request"
    deadline = time.monotonic()+180
    while not os.path.lexists(request):
        require(child.poll() is None and time.monotonic() < deadline)
        time.sleep(0.1)
    challenge(root, child)
    lab.verify()
    output = children.run([node, FIXTURE/"browser.cjs", root.path], REPO, env, 95)
    require(not os.path.lexists(request))
    return browser_output(output)


def browser_output(output):
    match = re.fullmatch(r"R3 mobile browser (\{[^\n]+\}) policy/native closed 1 1 "
                         r"view GET requests ([0-9]+) bound reloads 2", output.strip())
    require(match and int(match[2]) >= 4)
    return json.loads(match[1]), int(match[2])


def prerequisites(slot, binary, deps):
    require(sys.platform == "darwin" and os.uname().machine == "arm64")
    require(sys.version_info >= (3, 9) and sys.flags.isolated and sys.flags.dont_write_bytecode
            and not sys.flags.optimize and os.getuid() == os.geteuid() != 0)
    require(sys.executable in ("/usr/bin/python3", "/Library/Developer/CommandLineTools/usr/bin/python3",
                               "/Applications/Xcode.app/Contents/Developer/usr/bin/python3"))
    require(Path.cwd() == REPO and FIXTURE == RUST/"tests/fixtures/opencode_r3")
    for path in (Path(__file__).absolute(), FIXTURE/"host.py", RUST/"Cargo.toml",
                 REPO/"dist-mobile/mobile.html"):
        require(stat.S_ISREG(canonical(path).st_mode))
    for path in ("/usr/bin/sandbox-exec", "/usr/sbin/lsof", "/usr/bin/python3"):
        require(os.access(path, os.X_OK))
    system_parent(TMP)
    ancestry(TMP)
    user = pwd.getpwuid(os.getuid())
    account = Path(user.pw_dir)
    require(canonical(account).st_uid == os.getuid())
    require(binary.name == "opencode" and re.fullmatch(r"/[a-zA-Z0-9_./-]+", str(binary)))
    cli_key = trusted(binary)
    if slot in PROJECTS:
        system_parent(SHARED)
        ancestry(SHARED)
    if slot == "browser":
        node, pw, cache = deps
        require(node.name == "node" and pw.name == "playwright")
        trusted(node)
        trusted(pw, True)
        trusted(cache, True)
        for path in (FIXTURE/"browser.cjs", pw/"package.json"):
            require(stat.S_ISREG(canonical(path).st_mode))
        package = json.loads((pw/"package.json").read_bytes())
        require(isinstance(package, dict) and package.get("name") == "playwright")
        # 在构建和开窗前核验稳定版，browser.cjs 启动时仍会独立复核。
        version = package.get("version")
        require(isinstance(version, str))
        match = re.fullmatch(r"1[.]([1-9][0-9]*)[.](?:0|[1-9][0-9]*)", version)
        require(match and int(match[1]) >= 48)
        require(any(p.name.startswith("chromium") and p.is_dir() for p in cache.iterdir()))

    return user, account, cli_key


def execute(slot, binary, *deps):
    try:
        user, account, cli_key = prerequisites(slot, binary, deps)
    except BaseException:
        print("failed stage=prerequisites (system Python -I -B, macOS arm64, checkout, mobile assets, trusted tools)", file=sys.stderr)
        raise
    os.umask(0o077)
    roots = []
    children = Children()

    def allocate(parent, prefix, length=8):
        try:
            obj = Root(parent, prefix, length, roots)
        except BaseException:
            print("temporary root allocation incomplete; inspect private roots", file=sys.stderr)
            raise
        return obj

    phase = "build"
    try:
        build = allocate(TMP, "r3build.")
        test = compile_test(children, build, account)
        test_key = trusted(test)
        phase = "isolation"
        root = allocate(TMP, "r3oc.", 6)
        project = allocate(SHARED, "r3project.") if slot in PROJECTS else None
        lab = allocate(TMP, "r3ui.") if slot == "browser" else None
        env = live_env(root, binary, user.pw_name, project, lab is not None)
        prefix = sandbox(root, account, binary, test, project)
        cwd = root.path/"p"

        def verify():
            root.verify()
            require(trusted(binary) == cli_key and trusted(test) == test_key)
            require((root.path/"bin/opencode").resolve(strict=True) == binary)
            if project:
                ancestry(project.path/"p")
                require(json.loads(private(root.path/".r3-project.json", 2048))
                        == project_manifest(project))

        verify()
        phase = "sandbox-python-and-write-restrictions"
        probe = ("import os,sys; sys.exit(int(os.access(os.environ.get('R3_LIVE_PROJECT',"
                 "sys.argv[1]), os.W_OK) or not os.access('.', os.W_OK)))")
        children.run(prefix+["/usr/bin/python3", "-I", "-B", "-c", probe, build.path], cwd, env, 15)
        if project:
            phase = "project-shell"
            require(children.run([*prefix, *PROJECT_PROBE], project.path/"p", env, 15) == "")
            verify()
        phase = "version"
        version = children.run(prefix+[binary, "--version"], cwd, env, 15)
        require(version.strip().split()[-1] in ("v2.6.6", "2.6.6"))
        phase = "paths"
        paths(root.path, children.run(prefix+[binary, "debug", "paths"], cwd, env, 25))
        verify()
        require(not os.path.lexists(root.path/".r3-proof.json"))
        phase = "test"
        name = CASES[slot]
        child = children.launch(prefix+[test, name, "--ignored", "--exact", "--test-threads=1"], cwd, env)
        if lab:
            phase = "browser"
            ui, views = handoff(children, root, child, lab, user.pw_name, deps)
            phase = "test"
        result(name, children.finish(child, 420, exact_test=True))
        phase = "evidence"
        verify()
        report = json.loads(private(root.path/".r3-proof.json", 1024*1024))
        counts = evidence(slot, report)
        if lab:
            require(ui == report["browser"])
            counts.update(viewGets=views, boundReloads=2)
    except BaseException:
        print("failed stage="+phase, file=sys.stderr)
        raise
    finally:
        try:
            children.drain()
            release(roots)
        except BaseException:
            print("cleanup incomplete; private roots retained for inspection", file=sys.stderr)
            raise
    print(json.dumps(dict(slot=slot, passed=1, ignored=0, paths=10, released=len(roots), **counts)))


def main(args):
    if args == ["--list"]:
        print("slot /absolute/opencode [browser only: /absolute/node /absolute/playwright /absolute/cache]")
        for slot, name in CASES.items():
            print(slot, name)
        return 0
    try:
        require(args and args[0] in CASES and len(args) == (5 if args[0] == "browser" else 2))
        require(all(Path(v).is_absolute() and str(Path(v)) == v and ".." not in Path(v).parts
                    and v.isprintable() for v in args[1:]))
        execute(args[0], *map(Path, args[1:]))
        return 0
    except BaseException:
        print("single case refused or failed; use --list for accepted arguments", file=sys.stderr)
        return 1


def interrupted(*_):
    raise InterruptedError()


if __name__ == "__main__":
    for sig in SIGNALS:
        signal.signal(sig, interrupted)
    sys.exit(main(sys.argv[1:]))
