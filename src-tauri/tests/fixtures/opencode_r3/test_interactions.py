from copy import deepcopy
import unittest
from interactions import ready, ANSWER


def valid(*args):
    try:
        return ready(*args)
    except AssertionError:
        return False


class InteractionEvidence(unittest.TestCase):
    def test_each_decision_requires_its_own_exact_event(self):
        for kind, value in [('once', 'once'), ('reject', 'reject'), ('form', ANSWER)]:
            with self.subTest(kind=kind):
                event = dict(sid='x', obj='one', kind='form' if kind == 'form' else 'permission',
                             value=value, event='evt', directory='/p')
                rows = [dict(sid=s, pending={'form': [], 'permission': []}, decisions=[] if s == 'y' else [event],
                             seen=[] if s == 'y' else [event['kind']], invalid=False)
                        for s in ('x', 'y', 'x')]
                def ok(windows):
                    return valid(windows, ['x', 'y'], kind, 'one', '/p', 'done')
                self.assertTrue(ok(rows))
                for key, wrong in [('sid', 'y'), ('obj', 'two'), ('kind', 'other'),
                                   ('value', 'reject' if kind == 'once' else 'once'),
                                   ('event', ''), ('directory', '/other')]:
                    bad = deepcopy(rows)
                    bad[0]['decisions'][0][key] = wrong
                    self.assertFalse(ok(bad))
                    with self.assertRaises(AssertionError):
                        any(ready(frame, ['x', 'y'], kind, 'one', '/p', 'done')
                            for frame in (bad, rows))
                waiting = deepcopy(rows)
                waiting[0]['decisions'] = []
                waiting[0]['pending'][event['kind']] = [['one', 'x']]
                self.assertFalse(ready(waiting, ['x', 'y'], kind, 'one', '/p', 'done'))
                waiting[2]['decisions'][0]['obj'] = 'other'
                with self.assertRaises(AssertionError):
                    ready(waiting, ['x', 'y'], kind, 'one', '/p', 'done')
                for i in [0, 1, 2]:
                    bad = deepcopy(rows)
                    bad[i]['decisions'] = [] if i != 1 else [event]
                    self.assertFalse(ok(bad))
                bad = deepcopy(rows)
                bad[0]['decisions'].append(event)
                self.assertFalse(ok(bad))
                if kind == 'form':
                    bad = deepcopy(rows)
                    bad[0]['decisions'][0]['value']['b'].reverse()
                    self.assertFalse(ok(bad))

    def test_bad_frame_cannot_be_erased_by_a_good_one(self):
        rows = [dict(sid=s, pending={'form': [] if s == 'y' else [['one','x']], 'permission': None},
                     decisions=[], seen=[] if s == 'y' else ['form'], invalid=False)
                for s in ('x', 'y', 'x')]
        def wait(frames):
            return any(ready(frame, ['x','y'], 'form', 'one', '/p', 'asked') for frame in frames)
        waiting = deepcopy(rows)
        waiting[2].update(pending={'form': None, 'permission': None}, seen=[])
        self.assertTrue(wait([waiting, rows]))
        for i, key, items in [(1,'form',[['one','x']]), (1,'form',[['other','y']]),
                              (0,'permission',[['two','x']]), (2,'form',[['other','x']]),
                              (2,'form',[['one','y']]), (0,'form',[['one','x']]*2)]:
            bad = deepcopy(rows)
            bad[i]['pending'][key] = items
            with self.subTest(i=i, key=key, items=items), self.assertRaises(AssertionError):
                wait([bad, rows])
        for i, patch in [(1,dict(seen=['form'])), (2,dict(invalid=True)), (0,dict(sid='y')),
                         (0,dict(decisions=[{'event':'early'}]))]:
            bad = deepcopy(waiting)
            bad[i].update(patch)
            with self.subTest(i=i, patch=patch), self.assertRaises(AssertionError):
                wait([bad, rows])

    def test_pending_and_initial_are_positive_evidence(self):
        rows = [dict(sid=s, pending={'form': [], 'permission': []}, decisions=[], seen=[], invalid=False) for s in ('x', 'y', 'x')]
        def check(phase):
            return valid(rows, ['x', 'y'], 'form', 'one', '/p', phase)
        self.assertTrue(check('initial'))
        self.assertFalse(check('asked'))
        for i in [0, 2]:
            rows[i]['pending']['form'] = [['one', 'x']]
            rows[i]['seen'] = ['form']
        self.assertTrue(check('asked'))
        rows[1]['pending']['form'] = None
        self.assertTrue(check('asked'))
        rows[2]['pending']['form'] = None
        self.assertFalse(check('asked'))
        rows[2]['pending']['form'] = [['one', 'x']]
        rows[1]['pending'] = None
        self.assertFalse(check('asked'))

if __name__ == "__main__":
    unittest.main()
