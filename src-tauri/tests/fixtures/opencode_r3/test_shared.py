"""同一助手回读无法单独证明原窗、文件或模型消费。"""
import copy
import unittest
from shared import matches, PNG, TEXT

class SharedProof(unittest.TestCase):
    def test_records(self):
        for kind, data, mime in [('png', PNG, 'image/png'), ('txt', TEXT, 'text/plain')]:
            user = dict(type='user', id='msg_act_r3_'+kind, text='R3 synthetic only',
                        files=[dict(name='r3.'+kind, mime=mime, data=data)])
            reply = dict(type='assistant', id='reply', content=[dict(type='text', text='isolated stub response')])
            idle = dict(type='idle', id='idle')
            rows = [user, reply, idle]
            proof = dict(x=rows, y=[], windows=[rows, [], rows], calls=[['data:image/png;base64,'+data if kind=='png' else 'R3_ATTACHMENT_01']])
            self.assertTrue(matches(kind, **proof))
            for invalid in [rows[:2], rows+[idle], rows+[reply], [user,idle,reply], rows[:2]+[dict(idle,text='extra')]]:
                self.assertFalse(matches(kind, invalid, [], [invalid, [], invalid], proof['calls']))
            for key, bad in [('windows', [rows, rows, rows]), ('windows', [rows, [], []]),
                             ('calls', []), ('calls', [['other']]), ('calls', proof['calls']*2),
                             ('y', [user]), ('x', [user,user,reply])]:
                self.assertFalse(matches(kind, **{**proof, key:bad}), key)
            for key in ['name','mime','data']:
                bad = copy.deepcopy(proof)
                bad['x'][0]['files'][0][key] = 'wrong'
                self.assertFalse(matches(kind, **bad), key)

if __name__ == '__main__':
    unittest.main()
