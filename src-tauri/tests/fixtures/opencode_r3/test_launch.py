import unittest
from launch import tail, verified_rows, safe_path, navigation


class Delivery(unittest.TestCase):
    def setUp(self):
        self.command = 'export TUVIS_OC_DELIVERY=' + 'a'*32 + ':$$ && exec "$@"'
        self.script = "prefix /bin/sh -c '" + self.command.replace('"', '\\"') + "' sh '/bin/opencode' --session ses_1" + ' suffix'

    def test_history_selects_saved_then_spectator_without_backtracking(self):
        sessions = ['ses_other', 'ses_saved']
        ids, first, final = navigation(sessions, True)
        self.assertTrue(0 < first < final <= len(ids))
        self.assertEqual([ids[first-1], ids[final-1]], ['ses_saved', 'ses_other'])
        self.assertEqual(navigation(sessions, False), (sessions, None, 1))
        self.assertEqual(sessions, ['ses_other', 'ses_saved'])

    def test_interpolated_paths(self):
        for bad in ('/bad path', '/a/../b', '/a\n', '/a;', '/a"', '/a`', '/a$', '/a\\', "/a'", 'relative'):
            self.assertFalse(safe_path(bad))
        self.assertTrue(safe_path('/private/tmp/r3oc.ABCdef/h/.config'))

    def test_only_fixed_delivery(self):
        for bad in [self.script+' extra', self.script.replace('ses_1','ses_2'),
                    self.script.replace('exec','echo'), self.script.replace('a'*32,'b'*31),
                    self.script.replace('prefix','prefix ;'), self.script.replace('opencode','other')]:
            self.assertIsNone(tail(bad, 'prefix ', '/bin/opencode', 'ses_1', ' suffix'))
        self.assertEqual(tail(self.script, 'prefix ', '/bin/opencode', 'ses_1', ' suffix'), self.command)

    def test_official_and_original(self):
        rows = [{'id':'msg_act_create_1','type':'user','text':'R3 synthetic only'},
                {'id':'reply','type':'assistant','content':[{'type':'text','text':'isolated stub response'}]},
                {'id':'end','type':'idle'}]
        for a,b,c in [(rows,[],1),(rows,rows,2),(rows[:-1],rows[:-1],1),([],[],1)]:
            self.assertFalse(verified_rows(a,b,c,True))
        self.assertTrue(verified_rows(rows,rows,1,True))
        self.assertTrue(verified_rows([],[],0,False))
        self.assertFalse(verified_rows(rows,rows,1,False))

if __name__ == "__main__":
    unittest.main()
