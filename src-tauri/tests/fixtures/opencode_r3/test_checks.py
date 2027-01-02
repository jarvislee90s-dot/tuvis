import unittest
from unittest.mock import Mock, patch
import checks as c

class Evidence(unittest.TestCase):
    def test_transient_identity(self):
        child = Mock(pid=123, args=[c.binary])
        child.poll.side_effect = lambda: 0 if child.terminate.called else None
        child.wait.side_effect = [c.sp.TimeoutExpired("tui", 1), 0]
        identity = (c.os.getpid(), 10, 20)
        self.addCleanup(c.children.clear)
        with patch.object(c.sp, "Popen", return_value=child), patch.object(c, "path", return_value=c.binary), patch.object(c, "birth", side_effect=[AssertionError(), identity, identity, identity]):
            p, stamp = c.start([])
            self.assertEqual(c.children, [(p, stamp)])
            c.terminate(p, stamp)
            child.terminate.assert_called_once()
            self.assertEqual(child.wait.call_count, 2)

    def test_unknown_is_not_signalled(self):
        child = Mock(pid=123, args=[c.binary])
        child.poll.return_value = None
        self.addCleanup(c.children.clear)
        with patch.object(c.sp, "Popen", return_value=child), patch.object(c, "birth", side_effect=AssertionError()):
            with self.assertRaises(RuntimeError):
                c.start([])
            self.assertEqual(c.children, [(child, None)])
            with self.assertRaises(RuntimeError):
                c.terminate(*c.children[0])
            child.terminate.assert_not_called()
            child.kill.assert_not_called()

    def service(self):
        child = Mock(pid=123, args=[c.binary, "serve", "--service"])
        child.poll.side_effect = lambda: 0 if child.wait.called else None
        return child

    @patch.object(c, "owned", return_value=True)
    def test_unregistered_service_never_signalled(self, _):
        child = self.service()
        with self.assertRaises(RuntimeError):
            c.terminate(child, (1, 2, 3))
        child.terminate.assert_not_called()
        child.kill.assert_not_called()

    @patch.object(c, "owned", return_value=True)
    def test_transient_registration_retry(self, _):
        child = self.service()
        proof = Mock(side_effect=[ValueError(), None])
        c.terminate(child, (1, 2, 3), proof)
        self.assertEqual(proof.call_count, 2)
        child.terminate.assert_called_once()

    @patch.object(c, "owned", return_value=True)
    def test_changed_registration_blocks_kill(self, _):
        child = self.service()
        child.poll.side_effect = lambda: None
        child.wait.side_effect = c.sp.TimeoutExpired("service", 6)
        proof = Mock(side_effect=[None] + [AssertionError()] * 6)
        with self.assertRaises(RuntimeError):
            c.terminate(child, (1, 2, 3), proof)
        child.terminate.assert_called_once()
        child.kill.assert_not_called()

    def test_failed_start_keeps_service_check(self):
        child = self.service()
        proof = Mock(side_effect=ValueError())
        self.addCleanup(c.children.clear)
        self.addCleanup(c.service_checks.clear)
        with patch.object(c.sp, "Popen", return_value=child), patch.object(c, "verify_child", side_effect=RuntimeError()):
            with self.assertRaises(RuntimeError):
                c.start(["serve", "--service"], service_check=proof)
        self.assertIs(c.service_checks[child], proof)
        with patch.object(c, "owned", return_value=True), patch.object(c, "verify_child", return_value=(1, 2, 3)):
            with self.assertRaises(RuntimeError):
                c.terminate(*c.children[0], c.service_checks[child])
        self.assertEqual(proof.call_count, 4)
        child.terminate.assert_not_called()
        child.kill.assert_not_called()

    def terminal(self):
        child = Mock(pid=123, args=[c.binary])
        child.poll.return_value = None
        stamp = (c.os.getpid(), 10, 20)
        c.children.append((child, stamp))
        self.addCleanup(c.children.clear)
        return child, stamp

    def test_hangup_reaped_without_signal(self):
        child, stamp = self.terminal()
        child.wait.return_value = -1
        with patch.object(c, "owned", return_value=False):
            c.terminate(child, stamp)
        child.wait.assert_called_once()
        child.terminate.assert_not_called()
        child.kill.assert_not_called()

    def test_exit_during_identity_check(self):
        child, stamp = self.terminal()
        child.wait.side_effect = [c.sp.TimeoutExpired("tui", 1), -1]
        with patch.object(c, "owned", side_effect=AssertionError()):
            c.terminate(child, stamp)
        self.assertEqual(child.wait.call_count, 2)
        child.terminate.assert_not_called()
        child.kill.assert_not_called()

    def test_verified_delivery_hangup_race(self):
        child, stamp = self.terminal()
        child.args = ['/usr/bin/env', '-i']
        c.delivered_children.add(child)
        self.addCleanup(c.delivered_children.clear)
        child.wait.side_effect = [c.sp.TimeoutExpired("tui", 1), -1]
        with patch.object(c, "owned", side_effect=AssertionError()):
            c.terminate(child, stamp)
        self.assertEqual(child.wait.call_count, 2)
        child.terminate.assert_not_called()
        child.kill.assert_not_called()

    def test_live_identity_mismatch(self):
        child, stamp = self.terminal()
        child.wait.side_effect = c.sp.TimeoutExpired("tui", 1)
        with patch.object(c, "owned", return_value=False):
            with self.assertRaises(AssertionError):
                c.terminate(child, stamp)
        child.terminate.assert_not_called()
        child.kill.assert_not_called()

    def test_live_rechecked_before_kill(self):
        child, stamp = self.terminal()
        child.wait.side_effect = c.sp.TimeoutExpired("tui", 1)
        with patch.object(c, "owned", side_effect=[True, False]):
            with self.assertRaises(AssertionError):
                c.terminate(child, stamp)
        child.terminate.assert_called_once()
        child.kill.assert_not_called()

    def test_reply(self):
        exact = "isolated stub response"
        block = dict(type="text", text=exact)
        row = dict(type="assistant", id="one", content=[block])
        self.assertEqual(c.reply_ids([row]), ["one"])
        for bad in [
            [dict(row, content=[], metadata=exact)],
            [dict(row, content=[dict(block,text=exact+"!")])],
            [dict(row, content=[dict(block,text=" ")])],
            [dict(row, content=[block, block])],
            [dict(row, content=[dict(block,type="metadata")])],
            [row,dict(row,id="two",content=[])]
        ]:
            self.assertEqual(c.reply_ids(bad), [])

if __name__=="__main__":
    unittest.main()
