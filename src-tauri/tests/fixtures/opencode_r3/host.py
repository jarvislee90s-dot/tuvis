"""仅供同树隔离验收。固定回环应答、空会话、无参数 TUI 和正式记录核对。"""
import os, sys, subprocess as sp, base64, urllib.parse, pty, termios, socket, struct, ctypes, fcntl, select, time, http.client, json, shutil, re
import threading
from pathlib import Path

r = Path(os.environ['R3_LIVE_ROOT']).resolve()
assert re.fullmatch('/private/tmp/r3oc\\.[A-Za-z0-9]{6}', str(r)) and r.stat().st_uid == os.getuid() and (not r.stat().st_mode & 0o077)
assert Path.cwd().resolve() == r / 'p' and (r / '.r3-owner').read_text().strip() == 'isolated-r3-only'
binary = os.environ['OPENCODE_BINARY']
assert Path(binary).resolve() == (r / 'bin/opencode').resolve() and sys.flags.optimize == 0
assert Path(os.environ['HOME']).resolve() == r / 'h'

def fail_safe(exc_type, error, trace):
    while trace.tb_next and Path(trace.tb_next.tb_frame.f_code.co_filename).parent == Path(__file__).parent:
        trace = trace.tb_next
    emit(errorLine=trace.tb_lineno, cold=Path(trace.tb_frame.f_code.co_filename).name=='cold.py')

def emit(**items):
    print(json.dumps(items), flush=True)
sys.excepthook = fail_safe
version = sp.check_output([binary, '--version'], timeout=12, text=True)
assert version.strip().split()[-1].lstrip('v') == '2.6.6'
lines = sp.check_output([binary, 'debug', 'paths'], timeout=20, text=True).splitlines()
paths = [Path(row.split(None, 1)[-1].strip()).resolve() for row in lines if '/' in row]
assert len(paths) == 10 and all((p.is_relative_to(r) for p in paths))
c = r / 'h/.config/opencode'
c.mkdir(exist_ok=True)
assert not (c / 'opencode.json').exists()
assert not (r / 'h/.local/state/opencode/service.json').exists()
for (folder, asset) in [('tuvis-test-local-session-selector', 'selector.mjs'), ('tuvis-r3-read-only', 'witness.mjs')]:
    plugin = c / 'plugins' / folder / 'tui.mjs'
    plugin.parent.mkdir(parents=True)
    shutil.copyfile(Path(__file__).with_name(asset), plugin)

# 父测试退出时管道关闭，等待中的夹具退出并执行 finally。
def command():
    if not select.select([sys.stdin], [], [], 85)[0]:
        raise TimeoutError()
    return sys.stdin.readline().strip()


name = 'tuvisfixture'
sys.path.insert(0, str(Path(__file__).resolve().parent))
from responder import server, events_seen, activate, cold_idle
base = 'http://127.0.0.1:' + str(server.server_port) + '/v1'
os.environ['TUVIS_FIXTURE_KEY'] = 'isolated-test-value-only'
cfg = {'model': name + '/echo', 'update': 'disable', 'share': 'disabled', 'providers': {name: {'name': 'Tuvis Fixture', 'env': ['TUVIS_FIXTURE_KEY'], 'package': '@ai-sdk/openai-compatible', 'settings': {'baseURL': base}, 'models': {'echo': {'name': 'Tuvis Inert Stub', 'capabilities': {'tools': False}}}}}}
config_path = c / 'opencode.json'
config_path.write_text(json.dumps(cfg))
from install_guard import InstallGuard
from interactions import ACTION, KINDS
from checks import birth, start, owned, is_listener, terminate, children, reply_ids, service_checks, delivered_children

def ctrl():
    if mode == 'png':
        installed = json.loads(config_path.read_text())
        installed['providers'][name]['models']['echo']['capabilities']['input'] = ['text', 'image']
        config_path.write_text(json.dumps(installed))
        assert json.loads(config_path.read_text()) == installed
    assert birth(os.getpid())[1] > 0
    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        port = sock.getsockname()[1]
    for (setting, v) in [('hostname', '127.0.0.1'), ('port', str(port))]:
        code = sp.run([binary, 'service', 'set', setting, v], timeout=16, capture_output=True).returncode
        assert code == 0, 'owned service configuration failed'
    def launch_service(previous=None, *, home=r / 'h', port=port, opts=None):
        reg = home / '.local/state/opencode/service.json'
        data = None

        def check_registration(child, stamp):
            from cold import holds_data_file, lsof
            assert owned(child, stamp)
            assert reg.resolve() == reg and reg.is_file() and reg.stat().st_uid == os.getuid()
            current = json.loads(reg.read_text())
            u = urllib.parse.urlsplit(current['url'])
            assert current['pid'] == child.pid and child.pid != previous
            assert u.scheme == 'http' and u.hostname == '127.0.0.1' and u.port == port
            assert data is None or current == data
            assert is_listener(child, stamp, port)
            files = home / '.local/share/opencode'
            assert holds_data_file(files, lsof(child.pid, '-FftDin'))
            assert owned(child, stamp)
            return current

        svc, s0 = start(['serve', '--service'], service_check=check_registration,
                        stdout=sp.DEVNULL, stderr=sp.DEVNULL, stdin=sp.DEVNULL, **(opts or {}))
        end = time.monotonic() + 24
        while time.monotonic() < end:
            assert owned(svc, s0), 'owned service ended'
            try:
                data = check_registration(svc, s0)
                break
            except (AssertionError, ValueError, KeyError, OSError, sp.TimeoutExpired):
                time.sleep(0.08)
        else:
            raise AssertionError('registration timed out')
        return svc, s0, data, lambda: check_registration(svc, s0)

    svc, s0, data, verify = launch_service()

    def request(verb, route, body=None):
        verify()
        conn = http.client.HTTPConnection('127.0.0.1', port, timeout=45 if mode in KINDS and verb == 'POST' else 5)
        try:
            conn.connect()
            assert is_listener(svc, s0, port)
            conn.request(verb, route, headers={'Content-Type': 'application/json', 'Authorization': 'Basic ' + base64.b64encode(('opencode:' + data['password']).encode()).decode()}, body=json.dumps(body).encode() if body else None)
            res = conn.getresponse()
            payload = res.read(262144)
            assert res.status == 200, 'unexpected fixture status'
            decoded = json.loads(payload)
            if route.startswith('/api/config?') and isinstance(decoded, list):
                return decoded
            return decoded['data']
        finally:
            conn.close()
    launching = mode in ('create', 'sentence', 'restore')
    if launching:
        import launch
        project = launch.project()
        original = project.stat()
    location = '?location%5Bdirectory%5D=' + urllib.parse.quote(str(r / 'p'), safe='')
    config = request('GET', '/api/config' + location)
    assert base in str(config) and name in str(config)
    rules = {'permissions': [{'action': ACTION, 'resource': 'synthetic-only', 'effect': 'ask'}]} if mode in ('once', 'reject') else {}
    sessions = [request('POST', '/api/session', {'location': {'directory': str(project if launching and (label == 'B' or mode == 'restore') else r / 'p')}, 'title': 'Local navigation ' + label, **(rules if label == 'A' else {}), 'model': {'id': 'echo', 'providerID': name}})['id'] for label in ('A', 'B')]
    assert len(set(sessions)) == 2 and all((re.fullmatch('ses_[a-zA-Z0-9_-]+', v) for v in sessions))
    assert all((request('GET', '/api/session/' + v + '/message') == [] for v in sessions))
    model = request('GET', '/api/session/' + sessions[0])['model']
    assert model['id'] == 'echo' and model['providerID'] == name
    if launching:
        return launch.run(r, mode, sessions, request, svc, s0, verify, emit, original)
    if mode in ('browser', 'plain', 'txt', 'png', 'fifo', 'controls', 'rebind', 'modes', 'stop', *KINDS):
        from shared import run
        return run(r, mode, sessions, request, svc, s0, verify, emit)
    extra = {}
    if mode == 'boundary':
        import boundary
        home_b, port_b, opts_b = boundary.prepare(r)
        assert port_b != port
        secondary = launch_service(home=home_b, port=port_b, opts=opts_b)
        assert secondary[0].pid != svc.pid
        boundary.empty(secondary, port_b)
        verify()
        extra_listener = boundary.listen(c)
        extra['R3_EXTRA_PORT'] = str(extra_listener.getsockname()[1])
    (master, slave) = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack('HHHH', 40, 128, 0, 0))

    def login():
        os.setsid()
        fcntl.ioctl(0, termios.TIOCSCTTY, 0)
    try:
        (tui, t0) = start([], env=dict(os.environ, R3_NAV_SESSIONS=json.dumps(sessions), COLORTERM='truecolor', **extra), stdin=slave, stdout=slave, stderr=slave, preexec_fn=login)
    finally:
        os.close(slave)
    try:
        ready = r / '.nav-live'
        for step in (0, 1):
            if step:
                (r / '.nav-choose').write_text(str(step))
            hits = 0
            seq = -1
            end = time.monotonic() + 15
            while time.monotonic() < end:
                assert owned(tui, t0) and owned(svc, s0)
                if select.select([master], [], [], 0.08)[0]:
                    try:
                        os.read(master, 65536)
                    except OSError:
                        pass
                if ready.is_file():
                    row = json.loads(ready.read_text())
                    assert row['tui'] == tui.pid
                    if row.get('error'):
                        raise RuntimeError('unverified method')
                    if seq == row['seq']:
                        continue
                    seq = row['seq']
                    assert row['canNavigate']
                    ok = row['last'] == step and (row['home'] if step == 0 else row['session'] and row['current'] == step - 1)
                    hits = hits + 1 if ok else 0
                    if hits == 3:
                        break
            assert hits == 3, 'no stable active route'
        assert owned(tui, t0) and owned(svc, s0)
        assert all((request('GET', '/api/session/' + v + '/message') == [] for v in sessions))

        def drain():
            while owned(tui, t0):
                if select.select([master], [], [], 0.1)[0]:
                    try:
                        os.read(master, 65536)
                    except OSError:
                        return
        threading.Thread(target=drain, daemon=True).start()
        if mode == 'boundary':
            incoming, _ = extra_listener.accept()
            boundary.held(incoming, tui, t0)
            boundary.empty(secondary, port_b)
        activate('start' if mode == 'boundary' else mode)
        witness = r / ('.witness-' + str(tui.pid))

        def sample():
            assert owned(tui, t0) and owned(svc, s0)
            row = json.loads(witness.read_text())
            assert row['sid'] == sessions[0]
            return row
        end = time.monotonic() + 5
        while not witness.exists() and time.monotonic() < end:
            time.sleep(0.05)
        before = sample()
        assert before['users'] == before['replies'] == [] and events_seen.empty()
        def describe():
            verify()
            emit(tui=tui.pid, service=svc.pid, creation=t0[1] * 1000000 + t0[2], sid=sessions[0],
                 serviceCreation=s0[1] * 1000000 + s0[2], port=urllib.parse.urlsplit(data['url']).port)
        describe()
        next_step = command()
        if next_step == 'replace':
            old_pid = svc.pid
            old_time = s0[1:]
            terminate(svc, s0, service_checks[svc])
            assert svc.poll() is not None
            with socket.socket() as probe:
                probe.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
                probe.bind(('127.0.0.1', port))
            svc, s0, data, verify = launch_service(old_pid)
            assert svc.pid != old_pid and s0[1:] > old_time
            config = request('GET', '/api/config' + location)
            assert base in str(config) and name in str(config)
            assert all(request('GET', '/api/session/' + v + '/message') == [] for v in sessions)
            assert events_seen.empty()
            describe()
            next_step = command()
        while next_step == 'empty':
            seq = sample()['seq']
            end = time.monotonic() + 5
            while sample()['seq'] <= seq:
                assert time.monotonic() < end
                time.sleep(0.05)
            assert sample()['users'] == sample()['replies'] == []
            counts = [len(request('GET', '/api/session/' + v + '/message')) for v in sessions]
            assert counts == [0, 0] and events_seen.empty()
            emit(counts=counts, model=events_seen.qsize())
            next_step = command()
        baseline = None
        for phase in ('sent', 'replay'):
            step = next_step if phase == 'sent' else command()
            if mode == 'boundary' and phase == 'replay':
                assert step == 'hold'
                boundary.held(incoming, tui, t0)
                boundary.empty(secondary, port_b)
                outgoing = socket.create_connection(('127.0.0.1', port_b), timeout=4)
                boundary.held(outgoing, *secondary[:2])
                secondary[3]()
                verify()
                emit(held=True, secondaryEmpty=True)
                step = command()
                assert step == 'replay'
                boundary.held(outgoing, *secondary[:2])
            if phase == 'replay' and step == 'finish':
                return
            if step != phase:
                return
            end = time.monotonic() + 20
            seq = sample()['seq']
            while time.monotonic() < end:
                row = sample()
                if row['seq'] > seq and row['replies']:
                    rows = request('GET', '/api/session/' + sessions[0] + '/message')
                    clock = request('GET', '/api/session/' + sessions[0])['time']
                    if rows and clock.get('busy') and (clock.get('idle', 0) >= clock['busy']):
                        break
                time.sleep(0.1)
            else:
                raise AssertionError('native result missing')
            users = [m for m in rows if m['type'] == 'user']
            assert len(users) == 1 and row['users'] == [users[0]['id']] == ['msg_act_r3_plain']
            text = users[0].get('text') or ''.join((p['text'] for p in users[0].get('content', users[0].get('parts', [])) if p['type'] == 'text'))
            assert text == 'R3 synthetic only'
            replies = reply_ids(rows)
            assert row['replies'] == replies and len(replies) == 1
            other = request('GET', '/api/session/' + sessions[1] + '/message')
            assert other == []
            assert events_seen.qsize() == 1
            ids = [m['id'] for m in rows]
            if baseline is not None:
                assert baseline == ids
            baseline = ids
            if mode == 'boundary':
                boundary.held(incoming, tui, t0)
                boundary.empty(secondary, port_b)
                verify()
                if phase == 'replay':
                    boundary.held(outgoing, *secondary[:2])
            emit(phase=phase, users=len(users), replies=len(replies), model=events_seen.qsize(), otherMessages=len(other))
        # 保持原进程与桥，直至 Rust 终验原窗及 S8。
        if command() != 'finish':
            return
    finally:
        # 统一由外层 finally 按登记的身份收回，避免清理错误覆盖场景异常。
        os.close(master)
        if mode == 'boundary':
            for sock in (locals().get('incoming'), locals().get('outgoing'), extra_listener):
                if sock is not None:
                    sock.close()
service = None
installation = InstallGuard(r)
try:
    # prepared 之后生产安装可能随时自启服务。即使父进程初始化失败、
    # 管道超时或非法命令，也要先收这一阶段，再有机会启动正式服务。
    try:
        emit(prepared=True)
        mode = command()
        assert mode in ('', 'start', 'boundary', 'cold', 'create', 'sentence', 'restore', 'browser', 'plain', 'txt', 'png', 'fifo', 'controls', 'rebind', 'modes', 'stop', *KINDS)
    finally:
        original = sys.exc_info()[0]
        try:
            installation.close()
        except BaseException:
            installation.uncollected = 1
            if original is None:
                raise
    if not mode:
        assert not children and cold_idle()
    elif mode == 'cold':
        activate(mode)
        import cold
        service = cold.Managed(r)
        cold.run(r, service, emit, cold_idle)
    else:
        ctrl()
except BaseException:
    sys.excepthook(*sys.exc_info())
    raise SystemExit(1)
finally:
    cleanup_errors = 0
    failed_terminals = 0
    # 首次取代际失败时，先在直系子进程仍可复核的窗口追查自启服务。
    if service is not None and children and service.identity is None:
        try:
            service.discover(lambda: None, 5)
        except BaseException:
            pass
    for (p, b) in reversed(children):
        try:
            terminate(p, b, service_checks.get(p))
        except BaseException:
            cleanup_errors += 1
            failed_terminals += int(p.args == [binary] or p in delivered_children)
    count = len(children)
    if service is not None and children:
        count += 1
        try:
            service.stop()
        except BaseException:
            cleanup_errors += 1
    if getattr(server, "serving", False):
        server.shutdown()
    server.server_close()
    emit(collected=count-cleanup_errors, uncollected=cleanup_errors,
         terminalFailures=failed_terminals, serviceFailures=cleanup_errors-failed_terminals,
         installCollected=installation.collected, installUncollected=installation.uncollected,
         installObservation=installation.observation)
    if cleanup_errors and sys.exc_info()[0] is None:
        raise SystemExit(2)
