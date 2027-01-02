"""当前隔离根内的第二服务与无数据连接。只读 B 的空会话列表。"""
import base64
import http.client
import json
import os
from pathlib import Path
import select
import shutil
import socket
import subprocess as sp

from checks import binary, is_listener, owned
from cold import lsof


def prepare(root):
    secondary = root / 'b'
    secondary.mkdir(mode=0o700)
    assert secondary.resolve() == secondary
    for sub in ('h/.config/opencode', 'h/.local/share', 'h/.local/state', 'h/.cache', 'h/.tuvis', 'p', 't'):
        (secondary / sub).mkdir(parents=True, mode=0o700)
    home = secondary / 'h'
    env = dict(os.environ, HOME=str(home), TUVIS_HOME=str(home / '.tuvis'),
               XDG_CONFIG_HOME=str(home / '.config'), XDG_DATA_HOME=str(home / '.local/share'),
               XDG_STATE_HOME=str(home / '.local/state'), XDG_CACHE_HOME=str(home / '.cache'),
               TMPDIR=str(secondary / 't'), TMUX_TMPDIR=str(secondary / 't'))
    for key in ('TUVIS_FIXTURE_KEY', 'R3_LIVE_ROOT'):
        env.pop(key, None)
    opts = dict(env=env, cwd=secondary / 'p')
    lines = sp.check_output([binary, 'debug', 'paths'], **opts, timeout=20, text=True).splitlines()
    paths = [Path(row.split(None, 1)[-1].strip()).resolve() for row in lines if '/' in row]
    assert len(paths) == 10 and all(p.is_relative_to(secondary) for p in paths)
    (home / '.config/opencode/opencode.json').write_text(json.dumps(
        {'update': 'disable', 'share': 'disabled', 'model': 'none/disabled-model'}))
    assert not (home / '.local/state/opencode/service.json').exists()
    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        port = sock.getsockname()[1]
    for key, val in [('hostname', '127.0.0.1'), ('port', str(port))]:
        sp.run([binary, 'service', 'set', key, val], **opts, check=True, timeout=16, capture_output=True)
    return home, port, opts


def empty(service, port):
    child, stamp, data, verify = service
    verify()
    conn = http.client.HTTPConnection('127.0.0.1', port, timeout=5)
    try:
        conn.connect()
        assert is_listener(child, stamp, port)
        auth = base64.b64encode(('opencode:' + data['password']).encode()).decode()
        conn.request('GET', '/api/session', headers={'Authorization': 'Basic ' + auth})
        res = conn.getresponse()
        assert res.status == 200 and json.loads(res.read(262144))['data'] == []
    finally:
        conn.close()
    verify()


def listen(config):
    plugin = config / 'plugins/tuvis-test-local-extra/tui.mjs'
    plugin.parent.mkdir()
    shutil.copyfile(Path(__file__).with_name('extra.mjs'), plugin)
    sock = socket.socket()
    sock.bind(('127.0.0.1', 0))
    sock.listen(1)
    sock.settimeout(5)
    return sock


def held(sock, child, stamp):
    local, remote = sock.getsockname(), sock.getpeername()
    assert local[0] == remote[0] == '127.0.0.1'
    assert owned(child, stamp)
    rows = lsof(child.pid, '-iTCP', '-sTCP:ESTABLISHED', '-Fn')
    assert rows.count(f'n127.0.0.1:{remote[1]}->127.0.0.1:{local[1]}') == 1
    assert owned(child, stamp) and not select.select([sock], [], [], 0)[0]
