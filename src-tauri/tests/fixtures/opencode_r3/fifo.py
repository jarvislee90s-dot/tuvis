"""仅控制本轮回环应答的完成时刻。所有业务均从真实产品 HTTP 发起。"""
import time
import select
from checks import reply_ids


def valid_turns(order, x, y, windows, calls, done, texts=None, single=False):
    texts = order if texts is None else texts
    if single:
        x, y = y, x
    expected = [[], x, []] if single else [x, [], x]
    if len(texts) != len(order) or not order or y != [] or windows != expected or len(calls) != len(order):
        return False
    if len({m.get('id') for m in x if m.get('id')}) != len(x):
        return False
    for i, name in enumerate(order):
        turn = x[i*3:i*3+3]
        if not turn or calls[i] != texts[:i+1]:
            return False
        user = turn[0]
        text = user.get('text') or ''.join(p['text'] for p in user.get('content', []) if p['type'] == 'text')
        if (user['type'] != 'user' or user['id'] != 'msg_'+name or text != texts[i]
                or user.get('files', []) != []):
            return False
        if i == len(order)-1 and not done:
            tail = x[i*3+1:]
            return not tail or (len(tail) == 1 and tail[0]['type'] == 'assistant'
                                and not tail[0].get('content') and not tail[0].get('text'))
        if [m['type'] for m in turn] != ['user','assistant','idle'] or not reply_ids(turn):
            return False
    return len(x) == len(order)*3


def exercise(ids, active, command, fresh, records, request, verify, emit, kind="fifo"):
    from responder import events_seen, inputs, permits, server
    controls, single = kind == 'controls', kind == 'rebind'
    if controls or single:
        empty = (('paused', 'draft', 'rebound') if single else
                 ('paused', 'draft', 'blocked', 'retracted', 'resumed'))
        for phase in empty:
            assert command() == phase
            windows = [fresh(t, sid, False) for t, sid in active]
            assert windows == [[], [], []] and [records(sid) for sid in ids] == [[], []]
            assert events_seen.empty() and inputs.empty() and not select.select([server], [], [], 0)[0]
            verify()
            emit(phase=phase, model=0, messages=[0,0], counts=[0,0,0])
    order = ['act_r3_edit'] if controls else ['act_r3_seed']
    texts = ['act_r3_a_edited'] if controls else None
    previous = 0
    phases = (('busy', 'pending', 'promote', 'missing', 'priority', 'implicit', 'steer',
               'sharedRebind', 'released', 'first', 'done') if controls else
              ('busy', 'queued', 'first', 'held', 'second', 'done'))
    if single:
        phases = ('busy', 'done')
        order, texts = ['act_r3_rebind'], ['act_r3_b']
    for phase in phases:
        cmd = command().split()
        assert cmd[0] == phase
        if phase == 'queued':
            assert sorted(cmd[1:]) == ['act_r3_a', 'act_r3_b']
            pending = cmd[1:]
        if phase in ('first', 'second', 'done'):
            permits.put(True)
            if phase != 'done':
                if controls:
                    order.append('act_r3_b')
                    texts.append('act_r3_b')
                else:
                    order.append(pending.pop(0))
        done = phase == 'done'
        deadline = time.monotonic()+20
        while time.monotonic() < deadline:
            windows = [fresh(t, sid, False) for t, sid in active]
            x,y = [records(sid) for sid in ids]
            clock = request('GET', '/api/session/'+ids[int(single)])['time']
            busy, idle = clock.get('busy') or 0, clock.get('idle') or 0
            with inputs.mutex:
                calls = list(inputs.queue)
            assert events_seen.qsize() <= len(order)
            if single:
                assert x == [] and windows[0] == windows[2] == []
            else:
                assert y == [] and windows[1] == []
            if (events_seen.qsize() == len(order) and (idle >= previous if done else busy > idle)
                    and valid_turns(order, x, y, windows, calls, done, texts, single)):
                break
        else:
            emit(failed=phase, model=events_seen.qsize(), messages=[len(x), len(y)],
                 users=sum(m['type']=='user' for m in (y if single else x)), running=busy > idle)
            raise TimeoutError()
        if phase in ('busy','first','second'):
            assert busy > previous
            previous = busy
        elif not done:
            assert previous == busy
        # 单线程应答器在闸上等待时，不能漏算已连接但还在内核等待 accept 的请求。
        assert not select.select([server], [], [], 0)[0]
        verify()
        emit(phase=phase, model=len(calls), messages=[len(x),len(y)],
             counts=[len(row) for row in windows], turn=len(order),
             busyAfterIdle=busy > idle, idleReachedTurn=idle >= previous,
             sameBusy=busy == previous)
    assert command() == 'finish'
