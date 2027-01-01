import unittest
from modes import usage_shape, valid


class Modes(unittest.TestCase):
    def test_modes(self):
        rows = []
        for agent in ('plan', 'build'):
            rows += [dict(type='agent-switched', id='set_'+agent, agent=agent),
                     dict(type='user', id='msg_act_r3_'+agent, text='act_r3_'+agent),
                     dict(type='assistant', id='answer_'+agent, agent=agent,
                          content=[dict(type='text', text='isolated stub response')]),
                     dict(type='idle', id='end_'+agent, outcome='succeeded')]
        rows.insert(5,dict(type='system',id='sys_build',text='exact native notice'))
        first, second = 'act_r3_plan', 'act_r3_build'
        system = rows[5]['text']
        wrapped = '<system-update>\n'+system+'\n</system-update>'
        calls = [[first], [first, wrapped, second]]
        def check(x):
            return valid('buildDone', x, [], [x, [], x], calls)
        self.assertTrue(check(rows))
        for i, change in [(2, dict(agent='build')), (7, dict(agent=None)),
                          (0, dict(agent='build')), (6, dict(text='other')),
                          (5, dict(id='set_plan')), (8, dict(outcome='failed')), (8, dict(outcome=None)), (8, dict(outcome='interrupted'))]:
            self.assertFalse(check(rows[:i]+[dict(rows[i], **change)]+rows[i+1:]))
        self.assertFalse(check(rows[:-1]))
        for value in (system, '<system>\n'+system+'\n</system>', '\n'+system+'  ', '\n'+wrapped+'\n',
                      '<system-reminder>\n'+system+'\n</system-reminder>',
                      '<system-update>\n'+wrapped+'\n</system-update>',
                      '<system-update>'+system+'</system-update>'):
            calls[1]=[first,value,second]
            self.assertFalse(check(rows))
        for value in ('', 'other'+wrapped, wrapped+'other', wrapped+wrapped,
                      '<system-reminder>\n'+wrapped+'\n</system-reminder>',
                      '<system-reminder>'+system+'</system-reminder>', wrapped[:-1]):
            calls[1]=[first,value,second]
            self.assertFalse(check(rows))
        calls[1]=[first,wrapped,second]
        for text in ('', ' ', wrapped, first, second):
            self.assertFalse(check(rows[:5]+[dict(rows[5],text=text)]+rows[6:]))
        self.assertFalse(check(rows[:5]+[dict(rows[5],id='sys_extra')]+rows[5:]))
        self.assertFalse(check(rows[:1]+[rows[5]]+rows[1:5]+rows[6:]))
        self.assertFalse(check(rows[:5]+rows[6:]))
        for bad in ([system,first,second], [first,second,system], [first,system,system,second],
                    [first,'other',second], [first,system+' extra',second], [first,first,second],
                    [first,second,second], [first,system], [second,system,first]):
            calls[1]=bad
            self.assertFalse(check(rows))
        calls[1] = [first, second]
        self.assertFalse(check(rows))
        calls[1] = [first, wrapped, second]
        self.assertFalse(check(rows[:3]+rows[8:9]+rows[3:]))
        self.assertFalse(valid('buildDone', rows, [], [rows, [], []], calls))
        self.assertFalse(valid('buildDone', rows, rows, [rows, [], rows], calls))

    def test_usage(self):
        session = dict(cost=0.0, tokens=dict(input=0, output=0, reasoning=0, cache=dict(read=0, write=0)))
        self.assertTrue(all(usage_shape(session).values()))
        for key in ('input', 'output', 'reasoning'):
            for v in (False, None, '0', 1):
                session['tokens'][key] = v
                self.assertFalse(all(usage_shape(session).values()))
            session['tokens'][key] = 0
        session['tokens']['cache']['extra'] = 0
        self.assertFalse(all(usage_shape(session).values()))

    def test_stop(self):
        rows = [dict(type='user', id='msg_act_r3_seed', text='act_r3_seed'),
                dict(type='idle', id='idle', outcome='interrupted')]
        def check(x):
            return valid('stopped', x, [], [x, [], x], [['act_r3_seed']])
        self.assertTrue(check(rows))
        done = rows + [dict(type='user', id='msg_act_r3_a', text='act_r3_a'),
                       dict(type='assistant', id='ans', agent='build',
                            content=[dict(type='text', text='isolated stub response')]),
                       dict(type='idle', id='end', outcome='succeeded')]
        def manual(x, calls):
            return valid('manual', x, [], [x, [], x], calls)
        calls = [['act_r3_seed'], ['act_r3_seed', 'act_r3_a']]
        self.assertTrue(manual(done, calls))
        self.assertFalse(manual(done, calls+[['act_r3_a']]))
        self.assertFalse(manual(done[:-1]+[dict(done[-1], outcome='interrupted')], calls))
        self.assertFalse(manual(done[:2]+[dict(done[2], id='msg_act_r3_manual')]+done[3:], calls))
        for outcome in ['failed', 'success', None]:
            self.assertFalse(check([rows[0], dict(rows[1], outcome=outcome)]))
        self.assertFalse(check(rows[:1]))
        self.assertFalse(check(rows+[dict(type='user', id='msg_act_r3_a', text='act_r3_a')]))


if __name__ == '__main__':
    unittest.main()
