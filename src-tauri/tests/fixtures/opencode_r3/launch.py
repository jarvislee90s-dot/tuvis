"""托管创建与恢复。只接受完整、固定的 Terminal 交付模板，不执行 AppleScript。"""
import fcntl
import hashlib
import json
import os
from pathlib import Path
import pty
import re
import select
import stat
import struct
import subprocess
import sys
import termios
import time

from checks import binary, children, delivered_children, owned, reply_ids, verify_child


def tail(script, prefix, binary, sid, suffix):
    if not re.fullmatch('ses_[A-Za-z0-9_-]+', sid):
        return None
    pattern = (re.escape(prefix + "/bin/sh -c '") +
               r'(export TUVIS_OC_DELIVERY=[a-f0-9]{32}:\$\$ && exec \\"\$@\\")' +
               re.escape("' sh '" + binary + "' --session " + sid + suffix))
    match = re.fullmatch(pattern, script)
    return match[1].replace('\\"', '"') if match else None


def verified_rows(rows, witness, count, first):
    if rows != witness or count != int(first):
        return False
    if not first:
        return rows == []
    if [r['type'] for r in rows] != ['user', 'assistant', 'idle']:
        return False
    user = rows[0]
    text = user.get('text') or ''.join(p['text'] for p in user.get('content', []) if p['type'] == 'text')
    return (len({r['id'] for r in rows}) == 3 and len(reply_ids(rows)) == 1
            and text == 'R3 synthetic only' and not user.get('files')
            and user['id'].startswith('msg_act_create_'))


def safe_path(value):
    return bool(re.fullmatch(r'/[a-zA-Z0-9_./-]+', value)) and str(Path(value)) == value and '..' not in Path(value).parts


def project():
    root = Path(os.environ['R3_LIVE_ROOT'])
    assert re.fullmatch(r'/private/tmp/r3oc\.[A-Za-z0-9]{6}', str(root))
    assert root.resolve() == root and root.stat().st_uid == os.getuid() and not root.stat().st_mode & 0o077
    marker = root / '.r3-owner'
    assert marker.resolve() == marker and marker.stat().st_uid == os.getuid()
    assert marker.read_bytes() == b'isolated-r3-only\n'
    manifest = root / '.r3-project.json'
    info = manifest.lstat()
    assert stat.S_ISREG(info.st_mode) and info.st_uid == os.getuid() and stat.S_IMODE(info.st_mode) == 0o600
    assert info.st_nlink == 1 and info.st_size < 4096
    value = os.environ['R3_LIVE_PROJECT']
    assert safe_path(value)
    p = Path(value)
    assert p.name == 'p' and re.fullmatch(r'r3project\.[A-Za-z0-9_-]{8}', p.parent.name)
    assert not p.parent.is_relative_to(root) and not root.is_relative_to(p.parent)
    assert p.resolve() == p and not list(p.iterdir()) and list(p.parent.iterdir()) == [p]
    for d in (p, p.parent):
        assert d.stat().st_uid == os.getuid() and stat.S_IMODE(d.stat().st_mode) == 0o700
    assert json.loads(manifest.read_text()) == dict(path=value, device=p.stat().st_dev,
        inode=p.stat().st_ino, parentDevice=p.parent.stat().st_dev, parentInode=p.parent.stat().st_ino)
    return p


def deliver(root, original, script, sid, svc, stamp, verify):
    p = project()
    assert os.path.samestat(original, p.stat())
    reg = root / 'h/.local/state/opencode/service.json'
    def digest(path):
        with open(path, 'rb') as stream:
            return hashlib.file_digest(stream, 'sha256').hexdigest() if hasattr(hashlib, 'file_digest') else hashlib.sha256(stream.read()).hexdigest()
    assert safe_path(binary) and Path(binary).resolve() == root.joinpath('bin/opencode').resolve() == Path(binary)
    started = ' '.join(time.strftime('%a %b %e %T %Y', time.gmtime(stamp[1])).split())
    env = ['PATH=/usr/bin:/bin:/usr/sbin:/sbin:/opt/homebrew/bin', 'LANG=en_US.UTF-8',
           'TERM=xterm-256color', 'OPENCODE_DISABLE_AUTOUPDATE=1', 'OPENCODE_DISABLE_MODELS_FETCH=1']
    prefix = ('tell application "Terminal"\n\tdo script "cd ' + f"'{p}' && "
              + f"""test "$(/usr/bin/stat -f '%d:%i' .)" = '{original.st_dev}:{original.st_ino}' && """
              .replace('"', '\\"'))
    checks = (f"""test "$(LC_ALL=C TZ=UTC /bin/ps -p {svc.pid} -o lstart= | /usr/bin/xargs)" = '{started}' && """
              + ''.join(f"""test "$(/usr/bin/shasum -a 256 < '{path}' | /usr/bin/cut -d ' ' -f1)" = '{digest(path)}' && """ for path in (reg, binary)))
    prefix += checks.replace('"', '\\"') + '/usr/bin/env -i ' + ' '.join(env) + ' '
    for k in ('HOME', 'XDG_CONFIG_HOME', 'XDG_STATE_HOME', 'XDG_DATA_HOME', 'XDG_CACHE_HOME', 'TMPDIR'):
        v = os.environ[k]
        assert safe_path(v) and Path(v).resolve().is_relative_to(root)
        prefix += f"{k}='{v}' "
        env.append(k + '=' + v)
    command = tail(script, prefix, binary, sid, '"\n\treturn "opened"\nend tell\n')
    assert command is not None
    verify()
    assert owned(svc, stamp) and os.path.samestat(original, project().stat())
    master, slave = pty.openpty()
    try:
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack('HHHH', 40, 128, 0, 0))
        def login():
            os.setsid()
            fcntl.ioctl(0, termios.TIOCSCTTY, 0)
        child = subprocess.Popen(['/usr/bin/env', '-i', *env, '/bin/sh', '-c', command,
                                  'sh', binary, '--session', sid], cwd=p, stdin=slave,
                                 stdout=slave, stderr=slave, preexec_fn=login)
        children.append((child, None))
        identity = verify_child(child)
        children[-1] = child, identity
        delivered_children.add(child)
        return master, child, identity
    except BaseException:
        os.close(master)
        raise
    finally:
        os.close(slave)


def navigation(sessions, history):
    # 冷启动选择器只接受递增步骤，交付与旁观的原 SID 顺序不变。
    other, saved = sessions
    return ([saved, other], 1, 2) if history else (sessions, None, 1)


def run(root, mode, sessions, request, svc, stamp, verify, emit, original):
    from cold import Terminal
    from responder import server, events_seen, inputs
    history = mode == 'restore'
    first = mode == 'sentence'
    other, saved = sessions
    os.environ['R3_SHARED'] = '1'
    ids, initial, final = navigation(sessions, history)
    (root / '.nav-ids').write_text(json.dumps(ids))
    spectator = Terminal(root, cwd=project() if history else None)
    master = None
    baseline = None

    def inventory():
        rows = request('GET', '/api/session')
        assert isinstance(rows, list) and len(rows) == len({r['id'] for r in rows})
        return {r['id'] for r in rows}

    def records(sid):
        rows = request('GET', '/api/session/' + sid + '/message')
        assert isinstance(rows, list)
        return [{k: v for k, v in row.items() if k in ('id', 'type', 'text', 'content', 'files')}
                for row in reversed(rows)]

    def pump():
        assert owned(spectator.child, spectator.identity) and owned(svc, stamp)
        if master is not None:
            assert owned(target, identity)
        ready = select.select([server, spectator.master, sys.stdin] + ([] if master is None else [master]), [], [], 0.04)[0]
        if server in ready:
            server.handle_request()
        for fd in (master, spectator.master):
            if fd in ready:
                os.read(fd, 65536)
        return sys.stdin in ready

    def sample(child, sid, sent):
        file = root / ('.witness-' + str(child.pid))
        start = json.loads(file.read_text())['seq'] if file.is_file() else 0
        end = time.monotonic() + 15
        while time.monotonic() < end:
            pump()
            if file.is_file():
                row = json.loads(file.read_text())
                assert row['sid'] == sid
                if row['seq'] > start and (not sent or row['replies']):
                    return row['records']
        raise TimeoutError()

    try:
        spectator.select_route(0)
        if history:
            spectator.select_route(initial)
            assert sample(spectator.child, saved, False) == []
            emit(**spectator.frame(), sid=saved, service=svc.pid, serviceCreation=stamp[1]*1000000+stamp[2])
            deadline = time.monotonic()+85
            while not pump():
                assert time.monotonic() < deadline
            if sys.stdin.readline().strip() != 'leave':
                return
        spectator.select_route(final)
        assert sample(spectator.child, other, False) == [] and inventory() == set(sessions)
        emit(**spectator.frame(), sid=other, saved=saved, service=svc.pid, serviceCreation=stamp[1]*1000000+stamp[2])
        end = time.monotonic()+100
        while time.monotonic() < end:
            if not pump():
                continue
            cmd = sys.stdin.readline().strip()
            if cmd in ('', 'finish'):
                return
            if cmd == 'before':
                assert master is None and inventory() == set(sessions) and events_seen.empty()
                assert records(other) == records(saved) == []
                emit(untouched=True)
            elif cmd.startswith('{'):
                assert master is None
                diff = inventory() - set(sessions)
                assert len(diff) == int(not history)
                sid = saved if history else diff.pop()
                assert re.fullmatch('ses_[A-Za-z0-9_-]+', sid)
                session = request('GET', '/api/session/' + sid)
                assert session['id'] == sid and session['location']['directory'] == str(project())
                master, target, identity = deliver(root, original, json.loads(cmd)['script'], sid, svc, stamp, verify)
                emit(tui=target.pid, creation=identity[1]*1000000+identity[2], sid=sid)
            else:
                assert cmd == 'proof' and master is not None
                witness = sample(target, sid, first)
                assert sample(spectator.child, other, False) == records(other) == []
                assert inventory() == set(sessions) | {sid}
                assert history or records(saved) == []
                rows = records(sid)
                assert verified_rows(rows, witness, events_seen.qsize(), first)
                assert not first or list(inputs.queue) == [['R3 synthetic only']]
                assert baseline is None or baseline == rows
                baseline = rows
                verify()
                emit(messages=len(rows), model=events_seen.qsize(), spectator=0,
                     sessions=len(sessions)+int(not history), user=rows[0]['id'] if first else None)
        raise TimeoutError()
    finally:
        spectator.close()
        if master is not None:
            os.close(master)
