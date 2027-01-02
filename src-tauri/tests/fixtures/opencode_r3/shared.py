from checks import reply_ids
PNG = 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAACklEQVR4nGMAAQAABQABDQottAAAAABJRU5ErkJggg=='
TEXT = 'UjNfQVRUQUNITUVOVF8wMQ=='

def matches(kind, x, y, windows, calls):
    if y != [] or len(x) != 3 or windows != [x, [], x] or len(calls) != 1:
        return False
    if [m['type'] for m in x] != ['user','assistant','idle'] or set(x[2]) != {'id','type'}:
        return False
    if len({m.get('id') for m in x if m.get('id')}) != 3:
        return False
    users = [m for m in x if m['type'] == 'user']
    if len(users) != 1 or len(reply_ids(x)) != 1 or not reply_ids(x)[0]:
        return False
    user = users[0]
    text = user.get('text') or ''.join(p['text'] for p in user.get('content', []) if p['type'] == 'text')
    if text != 'R3 synthetic only' or user['id'] != 'msg_act_r3_' + kind:
        return False
    files = user.get('files', [])
    if kind == 'plain':
        return files == [] and text in calls[0]
    data, mime, needle = (PNG, 'image/png', PNG) if kind == 'png' else (TEXT, 'text/plain', 'R3_ATTACHMENT_01')
    consumed = (('data:image/png;base64,' + needle) in calls[0] if kind == 'png'
                else any(needle in part for part in calls[0]))
    return (len(files) == 1 and files[0]['name'] == 'r3.' + kind and files[0]['mime'] == mime
            and files[0]['data'] == data and consumed)


def run(root, kind, ids, request, svc, stamp, verify, emit):
    import json
    import os
    import select
    import sys
    import time
    from cold import Terminal
    from responder import activate, events_seen, inputs, cold_idle

    from interactions import KINDS
    if kind in KINDS:
        os.environ['R3_INTERACTION_PROOF'] = '1'
    extended = kind in ('modes', 'stop')
    if extended:
        os.environ['R3_MODE_PROOF'] = '1'
    os.environ['R3_SHARED'] = '1'
    (root / '.nav-ids').write_text(json.dumps(ids))
    terminals = []
    active = []
    baseline = None

    def open_window(index):
        verify()
        terminal = Terminal(root)
        terminals.append(terminal)
        active.append((terminal, ids[index]))
        terminal.select_route(0)
        terminal.select_route(index+1)

    def command():
        end = time.monotonic()+85
        while time.monotonic() < end:
            if select.select([sys.stdin], [], [], 0.03)[0]:
                return sys.stdin.readline().strip()
            for terminal, _ in active:
                terminal.drain()
        raise TimeoutError()

    def records(sid):
        rows = request('GET', '/api/session/' + sid + '/message')
        assert isinstance(rows, list)
        fields = ('id','type','text','content','files') + (('agent','outcome') if extended else ())
        return [{k: v for k,v in m.items() if k in fields} for m in reversed(rows)]  # 正式 API 默认倒序，原窗见证按时间正序。

    def fresh(terminal, sid, sent, snapshot=False):
        dest = root / ('.witness-' + str(terminal.child.pid))
        seq = json.loads(dest.read_text())['seq'] if dest.is_file() else -1
        end = time.monotonic() + 16
        while time.monotonic() < end:
            for t, _ in active:
                t.drain()
            if not dest.is_file():
                continue
            row = json.loads(dest.read_text())
            assert row['sid'] == sid
            if row['seq'] > seq and (not sent or sid == ids[1] or row['replies']):
                return row if snapshot else row['records']
        raise TimeoutError()

    def report(phase, sent=False):
        nonlocal baseline
        windows = [fresh(t, sid, sent) for t,sid in active]
        x,y = [records(sid) for sid in ids]
        if sent:
            clock = request('GET', '/api/session/' + ids[0])['time']
            assert clock.get('busy') and clock.get('idle',0) >= clock['busy']
            assert events_seen.qsize() == inputs.qsize() == 1
            with inputs.mutex:
                calls = list(inputs.queue)
            if baseline is None:
                assert matches(kind,x,y,windows,calls)
                baseline = x
            assert baseline == x and y == [] and windows == [x if sid == ids[0] else [] for _,sid in active]
        else:
            assert x == y == [] and all(rows == [] for rows in windows) and events_seen.empty()
        verify()
        emit(phase=phase, ids=ids, service=svc.pid, serviceCreation=stamp[1]*1000000+stamp[2],
             windows=[t.frame() for t,_ in active], counts=[len(rows) for rows in windows],
             messages=[len(x),len(y)], model=events_seen.qsize())

    try:
        open_window(0)
        open_window(1)
        assert cold_idle()
        report('pair')
        assert command() == 'join'
        open_window(0)
        assert cold_idle()
        if kind in ('fifo', 'controls', 'rebind', 'modes', 'stop'):
            from responder import server
            server.gated = True
        if kind in KINDS:
            report('join')
            from interactions import exercise
            return exercise(root, kind, ids, active, command, fresh, records, request, verify, emit)
        if kind == 'browser':
            report('join')
            assert command() == 'revoked' and cold_idle() and inputs.empty()
            report('revoked')
            assert command() == 'finish' and cold_idle() and inputs.empty()
            return
        activate('start')
        report('join')
        if kind in ('fifo', 'controls', 'rebind', 'modes', 'stop'):
            from fifo import exercise
            from responder import permits
            try:
                if extended:
                    from modes import exercise as modes_exercise
                    return modes_exercise(ids, active, command, fresh, records, request, verify, emit, kind)
                return exercise(ids, active, command, fresh, records, request, verify, emit, kind=kind)
            finally:
                permits.put(False)
        for phase in ('stale','upload','sent','replay','inbox','close','departed','revoked'):
            assert command() == phase
            if phase == 'upload' and kind != 'plain':
                import base64
                import stat
                path = root / 'p/.tuvis-attachments' / ids[0] / ('r3.' + kind)
                assert path.resolve() == path
                meta = path.lstat()
                assert stat.S_ISREG(meta.st_mode) and stat.S_IMODE(meta.st_mode) == 0o400
                assert meta.st_uid == os.getuid() and meta.st_nlink == 1
                assert path.read_bytes() == base64.b64decode(PNG if kind == 'png' else TEXT, validate=True)
            if phase == 'close':
                a,_ = active.pop(0)
                a.close()
                a.child.wait(timeout=5)
            report(phase, phase not in ('stale','upload'))
        assert command() == 'finish'
    finally:
        for terminal in terminals:
            terminal.close()
