"""逐次比对原生消息、三窗见证与本轮回环请求。"""
import select
import time
from checks import reply_ids


OPEN = '<system-update>'
CLOSE = '</system-update>'


def wrapped(text):
    return OPEN+'\n'+text+'\n'+CLOSE


def user(row, action):
    text = row.get('text') or ''.join(p['text'] for p in row.get('content', []) if p['type'] == 'text')
    return (row['type'] == 'user' and row['id'] == 'msg_'+action
            and text == action and row.get('files', []) == [])


def natural(rows, action, agent=None):
    return (len(rows) == 3 and user(rows[0], action) and rows[1]['type'] == 'assistant'
            and (agent is None or rows[1].get('agent') == agent)
            and bool(reply_ids(rows)) and rows[2]['type'] == 'idle'
            and rows[2].get('outcome') == 'succeeded')


def valid(phase, x, y, windows, calls):
    if y != [] or windows != [x, [], x] or len({m.get('id') for m in x if m.get('id')}) != len(x):
        return False
    if phase in ('initial', 'plan', 'planDone', 'build', 'buildDone'):
        if phase == 'initial':
            return not x and not calls
        if not x or x[0]['type'] != 'agent-switched' or x[0].get('agent') != 'plan':
            return False
        if phase == 'plan':
            return len(x) == 1 and not calls
        if not natural(x[1:4], 'act_r3_plan', 'plan') or not calls or calls[0] != ['act_r3_plan']:
            return False
        if phase == 'planDone':
            return len(x) == 4 and len(calls) == 1
        if len(x) < 5 or x[4]['type'] != 'agent-switched' or x[4].get('agent') != 'build':
            return False
        # 第二次配置后，服务可在下一条用户记录前写一条正式系统说明。
        pos = 5
        system = None
        if len(x) > pos and x[pos]['type'] == 'system':
            system = x[pos].get('text')
            if (not isinstance(system, str) or not system.strip() or any(t in system for t in ("<system", "</system"))
                    or 'act_r3_plan' in system or 'act_r3_build' in system):
                return False
            pos += 1
        if phase == 'build':
            return len(x) == pos and len(calls) == 1
        if not natural(x[pos:], 'act_r3_build', 'build') or len(calls) != 2:
            return False
        return system is not None and calls[1] == ['act_r3_plan', wrapped(system), 'act_r3_build']
    seed, queued = 'act_r3_seed', 'act_r3_a'
    if not x or not user(x[0], seed) or not calls or calls[0] != [seed]:
        return False
    if phase == 'manual':
        if len(calls) != 2 or calls[1] != [seed, queued] or not natural(x[-3:], queued):
            return False
        x = x[:-3]
    elif len(calls) != 1:
        return False
    held = phase in ('busy', 'pending')
    if not held:
        if len(x) < 2 or x[-1]['type'] != 'idle' or x[-1].get('outcome') != 'interrupted':
            return False
        x = x[:-1]
    return len(x) == 1 or (len(x) == 2 and x[1]['type'] == 'assistant'
                            and not x[1].get('content') and not x[1].get('text'))


def input_shape(rows, calls):
    # 不保留上下文、系统说明、实际字符数和标识。
    parts = calls[1] if len(calls) == 2 else []
    system = [m.get('text') for m in rows if m['type'] == 'system']
    only = system[0] if len(system) == 1 else None
    middle = parts[1] if len(parts)==3 else ''
    return dict(parts=len(parts), systems=len(system), plan=parts.count('act_r3_plan'),
                wrapped=int(bool(only) and middle == wrapped(only)),
                systemUpdateMatches=bool(only) and middle == wrapped(only),
                once=bool(only and middle.count(only)==1),
                open=middle.startswith(OPEN), close=middle.endswith(CLOSE),
                prefixLF=bool(only and middle.startswith(OPEN+'\n'+only)),
                suffixLF=bool(only and middle.endswith(only+'\n'+CLOSE)),
                build=parts.count('act_r3_build'), exact=parts.count(only) if only else 0,
                contains=sum(only in p for p in parts) if only else 0,
                planFirst=parts[:1] == ['act_r3_plan'], buildLast=parts[-1:] == ['act_r3_build'])


def usage_shape(session):
    tokens = session.get('tokens')
    tokens = tokens if isinstance(tokens, dict) else {}
    cache = tokens.get('cache')
    cache = cache if isinstance(cache, dict) else {}
    values = [session.get('cost'), tokens.get('input'), tokens.get('output'),
              tokens.get('reasoning'), cache.get('read'), cache.get('write')]
    numeric = all(type(v) in (int, float) for v in values)
    return dict(usageKeys=set(tokens)=={'input','output','reasoning','cache'}
                 and set(cache)=={'read','write'}, usageNumeric=numeric,
                 usageZero=numeric and all(v == 0 for v in values))


def exercise(ids, active, command, fresh, records, request, verify, emit, kind):
    from responder import events_seen, inputs, permits, server
    phases = (('initial', 'plan', 'planDone', 'build', 'buildDone') if kind == 'modes'
              else ('busy', 'pending', 'stopped', 'skipped', 'manual'))
    previous = 0
    baseline = []
    for phase in phases:
        assert command() == phase
        if phase in ('planDone', 'buildDone', 'manual'):
            permits.put(True)
        deadline = time.monotonic()+18
        while time.monotonic() < deadline:
            snapshots = [fresh(t, sid, False, snapshot=True) for t, sid in active]
            windows = [s['records'] for s in snapshots]
            x, y = [records(sid) for sid in ids]
            sessions = [request('GET', '/api/session/'+sid) for sid in ids]
            assert [s['id'] for s in sessions] == ids and not sessions[1]['time'].get('busy')
            clock = sessions[0]['time']
            busy, idle = clock.get('busy') or 0, clock.get('idle') or 0
            with inputs.mutex:
                calls = list(inputs.queue)
            assert not y and not windows[1] and len(calls) <= 2
            agent = {'plan': 'plan', 'planDone': 'plan', 'build': 'build',
                     'buildDone': 'build'}.get(phase)
            held = phase in ('busy', 'pending')
            if ([s.get('agent') for s in sessions] == [agent, None]
                    and [s['agent'] for s in snapshots] == [agent, None, agent]
                    and [s['busy'] for s in snapshots] == [held, False, held]
                    and (busy > idle) == held and events_seen.qsize() == len(calls)
                    and valid(phase, x, y, windows, calls)):
                break
        else:
            emit(failed=phase, inputShape=input_shape(x, calls), model=events_seen.qsize(), messages=[len(x), len(y)],
                 users=sum(m['type']=='user' for m in x), running=busy > idle)
            raise TimeoutError()
        shape = None
        if phase == 'plan':
            # 只保留匿名结构；id、时间和消息内容均不进入诊断。
            rows = request('GET', '/api/session/'+ids[0]+'/message?order=asc&limit=20')
            assert len(rows) == 1 and rows[0]['id'] == x[0]['id']
            row = rows[0]
            created = clock.get('created')
            updated = clock.get('updated')
            changed = row.get('time', {}).get('created')
            valid_times = all(type(t) is int and t > 0 for t in (created, updated, changed))
            usage = usage_shape(sessions[0])
            assert all(usage.values())
            shape = dict(**usage, agentMatches=row.get('agent') == sessions[0].get('agent') == 'plan',
                         validTimes=valid_times, ordered=valid_times and created <= changed <= updated,
                         previousAbsent='previous' not in row, messageId=row['id'].startswith('msg_'),
                         onlyKnownFields=set(row) <= {'id','time','agent','type','metadata','previous'},
                         timeOnly=set(row.get('time', {})) == {'created'},
                         unstarted=clock.get('busy') is None and clock.get('idle') is None)
        if phase in ('busy', 'planDone', 'buildDone', 'manual'):
            assert busy > previous
            previous = busy
        else:
            assert busy == previous
        assert x[:len(baseline)] == baseline
        baseline = x[:1] if held else x
        assert not select.select([server], [], [], 0)[0]
        verify()
        emit(phase=phase, shape=shape, inputShape=input_shape(x, calls) if kind == "modes" else None, model=len(calls), messages=[len(x), len(y)],
             counts=[len(row) for row in windows], agent=agent, busyAfterIdle=busy > idle,
             idleReachedTurn=bool(previous and idle >= previous),
             assistants=[m.get('agent') for m in x if m['type']=='assistant'],
             succeeded=sum(m.get('outcome')=='succeeded' for m in x),
             interrupted=sum(m.get('outcome')=='interrupted' for m in x))
        if phase == 'skipped':
            # 正式中断及消费者跳过均已取证，旧请求从未收到应答。
            permits.put(False)
    assert command() == 'finish'
