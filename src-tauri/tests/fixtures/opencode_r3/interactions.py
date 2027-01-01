"""只创建没有工具关联的合成待办。回答和决定仅由客户端走产品入口。"""
import time
from concurrent.futures import ThreadPoolExecutor

ACTION = 'tuvis-synthetic-choice'
KINDS = ('form', 'once', 'reject')
ANSWER = {'a': 'y', 'b': ['blue', 'green'], 'c': 'synthetic answer'}
FORM = {'title': 'Synthetic group', 'fields': [
    {'type': 'string', 'key': 'a', 'title': 'First choice', 'required': True,
     'options': [{'value': 'x', 'label': 'First'}, {'value': 'y', 'label': 'Second'}]},
    {'type': 'multiselect', 'key': 'b', 'title': 'Ordered colors', 'required': True,
     'options': [{'value': v, 'label': v} for v in ('green', 'orange', 'blue')]},
    {'type': 'string', 'key': 'c', 'title': 'Free text', 'required': True}]}
PERMISSION = {'action': ACTION, 'resources': ['synthetic-only'], 'save': []}


def ready(rows, ids, kind, obj, directory, phase):
    """只等待目标窗正常同步。已观测到的矛盾须立即中止，不能由下一帧覆盖。"""
    assert kind in KINDS and phase in ('initial', 'asked', 'done', 'late')
    assert [r['sid'] for r in rows] == [ids[0], ids[1], ids[0]]
    role = 'form' if kind == 'form' else 'permission'
    waiting = False
    event_id = None
    for i, row in enumerate(rows):
        assert row['invalid'] is False
        target = i != 1 and phase != 'initial'
        pending = row['pending']
        assert isinstance(pending, dict) and set(pending) == {'permission', 'form'}
        assert row['seen'] == [] or (target and row['seen'] == [role])
        for key, items in pending.items():
            if not target or key != role:
                assert items in (None, [])
                continue
            if not row['seen']:
                assert phase == 'asked' and items in (None, [])
                waiting = True
                continue
            assert obj and items in ([], [[obj, ids[0]]])
            if phase == 'asked':
                assert items
            elif items:
                assert phase == 'done'
                waiting = True
        decisions = row['decisions']
        if not target or phase == 'asked':
            assert decisions == []
        elif decisions == []:
            assert phase == 'done'
            waiting = True
        else:
            assert len(decisions) == 1
            event = decisions[0].get('event')
            assert isinstance(event, str) and event and event_id in (None, event)
            event_id = event
            assert decisions == [dict(sid=ids[0], obj=obj, kind=role, directory=directory,
                                      value=ANSWER if kind == 'form' else kind, event=event)]
    return not waiting


def exercise(root, kind, ids, active, command, fresh, records, request, verify, emit):
    from responder import cold_idle
    assert kind in KINDS
    role = 'form' if kind == 'form' else 'permission'
    spec = FORM if kind == 'form' else PERMISSION
    path = '/api/session/' + ids[0] + '/' + role
    obj = None
    original = None
    bystander = request('GET', '/api/session/' + ids[1])
    assert bystander['id'] == ids[1]
    def counts(rows):
        return [{key: None if value is None else len(value) for key, value in r['pending'].items()}
                for r in rows]

    def stage(phase):
        nonlocal obj, original
        deadline = time.monotonic() + 12
        while True:
            rows = [fresh(t, sid, False, True) for t, sid in active]
            assert all(r['records'] == [] for r in rows)
            if phase == 'asked' and obj is None:
                pending = request('GET', path)
                if pending:
                    assert len(pending) == 1
                    original = pending[0]
                    obj = original['id']
                    assert isinstance(obj, str) and obj and original['sessionID'] == ids[0]
                    assert all(original.get(k) == value for k, value in spec.items())
            if ready(rows, ids, kind, obj, str(root / 'p'), phase):
                break
            if time.monotonic() >= deadline:
                emit(failed=phase, events=[len(r['decisions']) for r in rows],
                     pending=counts(rows),
                     scope=[all(d.get('directory') == str(root / 'p') for d in r['decisions']) for r in rows],
                     identified=[all(bool(d.get('event')) for d in r['decisions']) for r in rows])
                raise AssertionError()
        assert request('GET', '/api/session/' + ids[1]) == bystander
        for sid in ids:
            assert records(sid) == []
            for key in ('form', 'permission'):
                expected = [original] if phase == 'asked' and sid == ids[0] and key == role else []
                assert request('GET', '/api/session/' + sid + '/' + key) == expected
        if role == 'form' and phase in ('done', 'late'):
            detail = request('GET', path + '/' + obj)
            assert detail['id'] == obj and detail['sessionID'] == ids[0]
            assert detail['fields'] == FORM['fields'] and detail['title'] == FORM['title']
            assert detail['state']['status'] == 'answered' and detail['state']['answer'] == ANSWER
        assert cold_idle()
        verify()
        emit(phase=phase, model=0, obj=obj, events=[len(r['decisions']) for r in rows],
             pending=counts(rows), messages=[0, 0])

    assert command() == 'initial'
    stage('initial')
    assert command() == 'asked'
    # 仅在全部 PTY 启动后并行等待。关闭前退出线程，不再执行 preexec。
    with ThreadPoolExecutor(max_workers=1) as pool:
        requester = pool.submit(request, 'POST', path, spec)
        stage('asked')
        assert command() == 'done'
        requester.result(timeout=6)
        stage('done')
    assert command() == 'late'
    stage('late')
    assert command() == 'finish'
