"""安装器 debug config 可能另起服务。只处理安装前为空的自有独占根。"""
import json
import os
from pathlib import Path
import signal
import subprocess
import time
from urllib.parse import urlsplit

from checks import birth, path, binary
from cold import holds_data_file, lsof


class InstallGuard:
    def __init__(self, root):
        self.root = root
        self.registration = root / 'h/.local/state/opencode/service.json'
        assert not os.path.lexists(self.registration)
        self.collected = self.uncollected = 0
        self.observation = 'unknown'
        meta = root.stat()
        self.root_identity = (meta.st_dev, meta.st_ino)
        self.earliest = time.time_ns() // 1000
        self.identity = self.registered = None

    def registration_data(self):
        root = self.root
        meta = root.stat()
        assert root.resolve() == root and (meta.st_dev, meta.st_ino) == self.root_identity
        assert meta.st_uid == os.getuid() and meta.st_mode & 0o077 == 0
        reg = self.registration
        assert reg.resolve() == reg and reg.is_file() and reg.stat().st_uid == os.getuid()
        info = json.loads(reg.read_text())
        pid = info['pid']
        endpoint = urlsplit(info['url'])
        assert type(pid) is int and pid > 1
        assert endpoint.scheme == 'http' and endpoint.hostname == '127.0.0.1'
        assert endpoint.port and endpoint.port > 1023
        if self.registered is None:
            self.registered = info
        assert info == self.registered
        return pid, endpoint.port

    def verify(self):
        pid, port = self.registration_data()
        stamp = birth(pid)  # birth 同时核对有效 UID 和真实 PID。
        if self.identity is None:
            self.identity = (pid, stamp[1:])
        assert self.identity == (pid, stamp[1:]) and stamp[0] == 1
        assert stamp[1]*1000000 + stamp[2] >= self.earliest and path(pid) == binary
        cwd = [Path(line[1:]) for line in lsof(pid, '-d', 'cwd', '-Fn') if line.startswith('n')]
        assert len(cwd) == 1 and cwd[0].resolve().is_relative_to(self.root)
        files = self.root / 'h/.local/share/opencode'
        assert holds_data_file(files, lsof(pid, '-FftDin'))
        addr = '127.0.0.1:' + str(port)
        listeners = lsof(pid, '-iTCP@'+addr, '-sTCP:LISTEN', '-Fn')
        assert 'n'+addr in listeners
        assert self.registration_data() == (pid, port)
        assert path(pid) == binary and birth(pid) == stamp
        return pid

    def verified_pid(self):
        for _ in range(5):
            try:
                return self.verify()
            except (AssertionError, OSError, ValueError, TypeError, KeyError, subprocess.TimeoutExpired):
                time.sleep(0.1)
        raise RuntimeError('installation service identity unconfirmed')

    def gone(self):
        pid, stamp = self.identity
        try:
            os.kill(pid, 0)
        except ProcessLookupError:
            return True
        try:
            return birth(pid)[1:] != stamp
        except (AssertionError, OSError):
            return False

    def close(self):
        # 安装命令返回后，后代可能稍晚才发布 service.json。
        for _ in range(50):
            if os.path.lexists(self.registration):
                break
            time.sleep(0.1)
        if not os.path.lexists(self.registration):
            self.observation = 'registration_not_observed'
            return
        self.observation = 'registration_observed'
        self.uncollected = 1
        self.verified_pid()
        for sig in (signal.SIGTERM, signal.SIGKILL):
            if not self.gone():
                os.kill(self.verified_pid(), sig)
            for _ in range(60):
                if self.gone():
                    self.collected, self.uncollected = 1, 0
                    return
                time.sleep(0.08)
        raise RuntimeError('installation service still present')
