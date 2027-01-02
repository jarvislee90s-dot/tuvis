import ctypes, os, struct, subprocess as sp, time
binary = os.environ.get('OPENCODE_BINARY')
children = []
# 仅由验证过完整交付模板且核实 exec 后镜像的直系 PTY 登记。
delivered_children = set()
service_checks = {}
proc = ctypes.CDLL('/usr/lib/libproc.dylib')

# 自有直接子进程必须同时保留父 PID、有效 UID、微秒创建代际与获准镜像。
def birth(pid):
    buf = ctypes.create_string_buffer(256)
    size = proc.proc_pidinfo(pid, 3, 0, buf, len(buf))
    assert 128 <= size <= len(buf)
    (actual, parent, uid) = struct.unpack_from('=III', buf.raw, 12)
    (sec, usec) = struct.unpack_from('=QQ', buf.raw, size - 16)
    assert actual == pid and uid == os.getuid() and (sec > 0) and (usec < 1000000)
    return (parent, sec, usec)

def path(pid):
    dest = ctypes.create_string_buffer(4096)
    assert proc.proc_pidpath(pid, dest, len(dest)) > 0
    return os.fsdecode(dest.value)

def owned(p, identity):
    return p.poll() is None and path(p.pid) == binary and (birth(p.pid) == identity) and (identity[0] == os.getpid())

def verify_child(child):
    for _ in range(4):
        if child.poll() is not None:
            break
        try:
            identity = birth(child.pid)
            if owned(child, identity):
                return identity
        except (AssertionError, OSError):
            pass
        time.sleep(0.05)
    raise RuntimeError("child identity unavailable")


def start(args, *, service_check=None, **opts):
    assert (args == ['serve', '--service']) == (service_check is not None)
    child = sp.Popen([binary, *args], **opts)
    index = len(children)
    children.append((child, None))
    if service_check is not None:
        service_checks[child] = service_check
    identity = verify_child(child)
    children[index] = (child, identity)
    return (child, identity)

def is_listener(p, ident, port):
    assert owned(p, ident)
    checked = sp.run(['/usr/sbin/lsof', '-nP', '-a', '-p', str(p.pid), '-iTCP@127.0.0.1:' + str(port), '-sTCP:LISTEN', '-Fp'], text=True, capture_output=True, timeout=4)
    return checked.returncode == 0 and [x for x in checked.stdout.splitlines() if x.startswith('p')] == ['p' + str(p.pid)] and any((x.startswith('f') for x in checked.stdout.splitlines()))

def terminate(child, identity, verify=None):
    def verified():
        assert owned(child, identity)
        if child.args[1:] != ['serve', '--service']:
            return
        if verify is None:
            raise RuntimeError('no service registration verifier')
        for _ in range(4):
            try:
                verify(child, identity)
                assert owned(child, identity)
                return
            except (AssertionError, ValueError, KeyError, OSError, sp.TimeoutExpired):
                time.sleep(0.08)
        raise RuntimeError('service ownership not confirmed')

    # 关闭 PTY master 后，直系 TUI 可能自行退出。仅信原 Popen 的 wait 结果，
    # 归属不明而仍存活的进程不能接收信号，也不能计入已收。服务不走此分支。
    terminal = (identity is not None and identity[0] == os.getpid()
                and (child.args == [binary] or child in delivered_children) and verify is None
                and any(p is child and stamp == identity for p, stamp in children))

    def reaped():
        if not terminal:
            return False
        try:
            return isinstance(child.wait(timeout=0.5), int)
        except sp.TimeoutExpired:
            return False

    def still_owned():
        try:
            verified()
        except (AssertionError, OSError):
            if reaped():
                return False
            raise
        return True

    if child.poll() is None:
        if reaped():
            return
        if identity is None:
            identity = verify_child(child)
        if not still_owned():
            return
        child.terminate()
        try:
            child.wait(timeout=6)
        except sp.TimeoutExpired:
            if child.poll() is None:
                if not still_owned():
                    return
                child.kill()
                child.wait(timeout=3)
    assert child.poll() is not None

def reply_ids(rows):
    assistants = [m for m in rows if m['type'] == 'assistant']
    if len(assistants) != 1:
        return []
    content = assistants[0].get('content')
    if not isinstance(content, list) or len(content) != 1:
        return []
    part = content[0]
    if part.get('type') != 'text' or part.get('text') != 'isolated stub response':
        return []
    return [assistants[0]['id']]
