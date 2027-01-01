"""无参原窗先启动。本模块不执行任何业务写入。"""
import base64
import fcntl
import http.client
import json
import os
import pty
import re
import select
from pathlib import Path
import stat
import signal
import socket
import struct
import subprocess as sp
import sys
import termios
import time
import urllib.parse

from checks import binary, birth, children, owned, path, start


def lsof(pid, *flags):
    result = sp.run(['/usr/sbin/lsof', '-nP', '-a', '-p', str(pid), *flags],
                    text=True, capture_output=True, timeout=4)
    rows = result.stdout.splitlines()
    assert result.returncode == 0 and [x for x in rows if x.startswith('p')] == ['p' + str(pid)]
    return rows


def holds_data_file(files, rows):
    """按 lsof 描述符分组，要求同一个数字 fd 的普通文件及当前物理身份。"""
    assert files.resolve() == files
    group = {}
    for line in [*rows, 'f']:
        if line.startswith('f'):
            if group.get('f', '').isdecimal() and group.get('t') == 'REG':
                path = Path(group.get('n', ''))
                if path.is_relative_to(files) and '..' not in path.parts:
                    try:
                        if path.resolve(strict=True) == path:
                            meta = path.lstat()
                            if (stat.S_ISREG(meta.st_mode)
                                    and int(group['D'], 0) == meta.st_dev
                                    and int(group['i']) == meta.st_ino):
                                return True
                    except (KeyError, ValueError, OSError, RuntimeError):
                        pass
            group = {'f': line[1:]}
        elif line[:1] in ('D','i','n','t'):
            if line[0] in group:
                group['f'] = ''
            group[line[0]] = line[1:]
    return False


class Managed:
    """登记路径和端口先于首窗登记。服务不一定是夹具的直接子进程。"""
    def __init__(self, root):
        self.registration = root / 'h/.local/state/opencode/service.json'
        self.files = root / 'h/.local/share/opencode'
        self.identity = None
        with socket.socket() as sock:
            sock.bind(('127.0.0.1', 0))
            self.port = sock.getsockname()[1]
        for setting, value in [('hostname', '127.0.0.1'), ('port', str(self.port))]:
            result = sp.run([binary, 'service', 'set', setting, value], timeout=16, capture_output=True)
            assert result.returncode == 0
        assert not self.registration.exists()

    def verify(self):
        reg = self.registration
        assert reg.resolve() == reg and reg.is_file() and reg.stat().st_uid == os.getuid()
        data = json.loads(reg.read_text())
        url = urllib.parse.urlsplit(data['url'])
        assert url.scheme == 'http' and url.hostname == '127.0.0.1' and url.port == self.port
        pid = data['pid']
        assert type(pid) is int and pid > 1 and all(child.pid != pid for child, _ in children)
        first, initial = children[0]
        if initial is None:
            from checks import verify_child
            initial = verify_child(first)
            children[0] = first, initial
        when = birth(pid)[1:]
        assert when >= initial[1:] and path(pid) == binary
        assert self.identity is None or self.identity == (pid, when)
        ports = lsof(pid, '-iTCP@127.0.0.1:' + str(self.port), '-sTCP:LISTEN', '-Fp')
        assert any(line.startswith('f') for line in ports)
        assert holds_data_file(self.files, lsof(pid, '-FftDin'))
        assert birth(pid)[1:] == when and path(pid) == binary
        self.identity = pid, when
        return data

    def discover(self, drain, seconds):
        end = time.monotonic() + seconds
        while time.monotonic() < end:
            drain()
            try:
                return self.verify()
            except (AssertionError, OSError, ValueError, KeyError, RuntimeError, sp.TimeoutExpired):
                time.sleep(0.08)
        raise RuntimeError('no verified service')

    def request(self, route, body=None):
        self.verify()
        conn = http.client.HTTPConnection('127.0.0.1', self.port, timeout=5)
        try:
            conn.connect()
            data = self.verify()
            auth = base64.b64encode(('opencode:' + data['password']).encode()).decode()
            conn.request('POST' if body else 'GET', route,
                         headers={'Content-Type': 'application/json', 'Authorization': 'Basic ' + auth},
                         body=json.dumps(body).encode() if body else None)
            response = conn.getresponse()
            assert response.status == 200
            return json.loads(response.read(262144))['data']
        finally:
            conn.close()

    def gone(self):
        pid, when = self.identity
        try:
            os.kill(pid, 0)
        except ProcessLookupError:
            return True
        try:
            return birth(pid)[1:] != when
        except (AssertionError, OSError):
            return False

    def stop(self):
        if self.identity is None:
            self.discover(lambda: None, 5)
        for sig in (signal.SIGTERM, signal.SIGKILL):
            if self.gone():
                return
            self.verify()
            os.kill(self.identity[0], sig)
            end = time.monotonic() + 5
            while time.monotonic() < end:
                if self.gone():
                    return
                time.sleep(0.1)
        raise RuntimeError('service still present')


class Terminal:
    def __init__(self, root, *, cwd=None):
        self.root = root
        self.master, slave = pty.openpty()
        try:
            fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack('HHHH', 40, 128, 0, 0))

            def login():
                os.setsid()
                fcntl.ioctl(0, termios.TIOCSCTTY, 0)

            self.child, self.identity = start([], cwd=cwd, env=dict(os.environ, R3_COLD='1', COLORTERM='truecolor'),
                                              stdin=slave, stdout=slave, stderr=slave, preexec_fn=login)
        except BaseException:
            self.close()
            raise
        finally:
            os.close(slave)
        self.suffix = '-' + str(self.child.pid)
        self.sample = root / ('.nav-live' + self.suffix)

    def close(self):
        if self.master is not None:
            os.close(self.master)
            self.master = None

    def drain(self):
        if self.master is not None and select.select([self.master], [], [], 0.04)[0]:
            try:
                os.read(self.master, 65536)
            except OSError:
                pass

    def select_route(self, step):
        if step:
            (self.root / ('.nav-choose' + self.suffix)).write_text(str(step))
        end = time.monotonic() + 15
        hits, seq = 0, -1
        while time.monotonic() < end:
            assert owned(self.child, self.identity)
            self.drain()
            if not self.sample.is_file():
                continue
            row = json.loads(self.sample.read_text())
            assert row['tui'] == self.child.pid and not row.get('error') and row['canNavigate']
            if row['seq'] <= seq:
                continue
            seq = row['seq']
            ok = row['last'] == step and (row['home'] if not step else row['session'] and row['current'] == step - 1)
            hits = hits + 1 if ok else 0
            if hits == 3:
                return seq
        raise RuntimeError('no stable route')

    def frame(self):
        assert owned(self.child, self.identity)
        return dict(tui=self.child.pid, creation=self.identity[1] * 1000000 + self.identity[2])


def run(root, service, emit, cold_idle):
    terminals = []

    def open_window():
        terminal = Terminal(root)
        terminals.append(terminal)
        return terminal

    def expect(phase):
        end = time.monotonic() + 85
        while time.monotonic() < end:
            if select.select([sys.stdin], [], [], 0.03)[0]:
                assert sys.stdin.readline().strip() == phase
                return
            for terminal in terminals:
                terminal.drain()
        raise TimeoutError()

    def empty():
        messages = [service.request('/api/session/' + sid + '/message') for sid in ids]
        assert messages == [[], []] and cold_idle()
        counts = [len(rows) for rows in messages]
        return counts

    def report(phase, active, **facts):
        emit(phase=phase, windows=[t.frame() for t in active], messages=empty(),
             service=service.identity[0], serviceCreation=service.identity[1][0]*1000000 + service.identity[1][1],
             **facts)

    try:
        assert not service.registration.exists()
        a = open_window()
        service.discover(a.drain, 28)
        ids = [service.request('/api/session', {'location': {'directory': str(root / 'p')},
                                               'title': 'Local navigation ' + label})['id'] for label in ('X', 'Y')]
        assert len(set(ids)) == 2 and all(re.fullmatch('ses_[a-zA-Z0-9_-]+', v) for v in ids)
        (root / '.nav-ids.next').write_text(json.dumps(ids))
        (root / '.nav-ids.next').rename(root / '.nav-ids')
        a.select_route(0)
        a.select_route(1)
        report('W1', [a], ids=ids)
        expect('W2')
        b = open_window()
        b.select_route(0)
        b.select_route(2)
        report('W2', [a, b])
        expect('W3')
        a.select_route(2)
        b.select_route(2)
        report('W3', [a, b])
        expect('W4')
        seq = a.select_route(2)
        a.close()
        try:
            a.child.wait(timeout=2)
        except sp.TimeoutExpired:
            pass
        alive = a.child.poll() is None
        if alive:
            assert owned(a.child, a.identity)
        advanced = alive and json.loads(a.sample.read_text())['seq'] > seq
        b.select_route(2)
        report('W4', [b], alive=alive, advanced=advanced)
        expect('W5')
        b.select_route(2)
        empty()
        clock = service.request('/api/session/' + ids[1])['time']
        assert isinstance(clock, dict) and (not clock.get('busy') or clock.get('idle', 0) >= clock['busy'])
        # 只在本轮无消息空会话中退出，不向业务发送任何输入。
        for _ in range(2):
            assert owned(b.child, b.identity)
            assert os.write(b.master, b'\x03') == 1
            end = time.monotonic() + 0.35
            while b.child.poll() is None and time.monotonic() < end:
                b.drain()
            if b.child.poll() is not None:
                break
        b.child.wait(timeout=8)
        b.close()
        report('W5', [], exited=b.child.poll() is not None)
        expect('finish')
    finally:
        for terminal in terminals:
            terminal.close()
