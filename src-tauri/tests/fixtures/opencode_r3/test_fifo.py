import unittest
from fifo import valid_turns


class QueueProof(unittest.TestCase):
    def test_rebound_identity(self):
        x = [dict(type='user', id='msg_new', text='old')]
        def check():
            return valid_turns(['new'], x, [], [x, [], x], [['old']], False, ['old'])
        self.assertTrue(check())
        self.assertTrue(valid_turns(['new'], [], x, [[], x, []], [['old']], False, ['old'], True))
        self.assertFalse(valid_turns(['new'], x, [], [x, [], x], [['old']], False, ['old'], True))
        self.assertFalse(valid_turns(['new'], x, x, [[], x, []], [['old']], False, ['old'], True))
        x[0]['id'] = 'msg_old'
        self.assertFalse(check())
        x[0].update(id='msg_new', text='new')
        self.assertFalse(check())

    def test_turns(self):
        def turn(name):
            return [dict(type='user', id='msg_'+name, text=name),
                    dict(type='assistant', id='answer_'+name,
                         content=[dict(type='text', text='isolated stub response')]),
                    dict(type='idle', id='end_'+name)]
        x = turn('seed') + turn('b')[:1]
        order = ['seed', 'b']
        calls = [['seed'], ['seed', 'b']]
        def check(rows=x, views=None, inputs=calls, y=None, done=False):
            return valid_turns(order, rows, [] if y is None else y,
                               [rows, [], rows] if views is None else views, inputs, done)
        self.assertTrue(check())
        self.assertTrue(check(turn('seed')+turn('b'), done=True))
        for rows in (x[1:], x+turn('a')[:1], x+turn('b'), turn('seed')+turn('a')[:1],
                     [x[0], x[2], x[1], x[3]], x[:-1]+[dict(x[-1], text='wrong')]):
            self.assertFalse(check(rows))
        self.assertFalse(check(views=[x, [], []]))
        self.assertFalse(check(views=[x, x, x]))
        self.assertFalse(check(y=x))
        self.assertFalse(check(inputs=calls+[['a']]))
        self.assertFalse(check(inputs=[['seed'], ['seed', 'a']]))
        self.assertFalse(check(done=True))


if __name__ == '__main__':
    unittest.main()
