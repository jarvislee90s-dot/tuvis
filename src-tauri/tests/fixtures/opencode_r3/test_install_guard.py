import json
import os
from pathlib import Path
import signal
import tempfile
import unittest
from unittest.mock import patch
import install_guard as guard


class Installation(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.guard = guard.InstallGuard(self.root)
        self.reg = self.guard.registration
        self.reg.parent.mkdir(parents=True)
        self.register(42)
        self.now = int(self.root.stat().st_birthtime)+1
        self.generation = (1, self.now, 50)
        self.alive = True
        self.signals = []
        self.db = self.root / 'h/.local/share/opencode/opencode.db'
        self.db.parent.mkdir(parents=True)
        self.db.touch()
        meta = self.db.stat()
        self.files = ['f4','tREG','D'+hex(meta.st_dev),'i'+str(meta.st_ino),'n'+str(self.db)]
        self.cwd = ['n'+str(self.root / 'p')]
        self.ports = ['n127.0.0.1:2345']
        for key, value in [('birth',lambda _: self.generation), ('binary','/synthetic'),
                           ('path',lambda _: '/synthetic'), ('lsof',self.lsof)]:
            self.replace(guard,key,value)
        self.replace(os,'kill',self.kill)
        self.replace(guard.time,'sleep',lambda _: None)

    def replace(self, obj, key, value):
        mock = patch.object(obj,key,value)
        mock.start()
        self.addCleanup(mock.stop)

    def register(self,pid):
        self.reg.write_text(json.dumps(dict(pid=pid,url='http://127.0.0.1:2345')))

    def lsof(self,pid,*flags):
        self.assertEqual(pid,42)
        if 'cwd' in flags:
            return self.cwd
        return self.ports if '-sTCP:LISTEN' in flags else self.files

    def kill(self,pid,sig):
        if not self.alive:
            raise ProcessLookupError()
        if sig:
            self.signals.append((pid,sig))
            self.alive = False

    def test_verified_service(self):
        self.guard.close()
        self.assertEqual(self.signals,[(42,signal.SIGTERM)])
        self.assertEqual((self.guard.collected,self.guard.uncollected),(1,0))

    def test_unknown_listener_is_not_signalled(self):
        self.ports = ['n127.0.0.1:2346']
        with self.assertRaises(RuntimeError):
            self.guard.close()
        self.assertEqual(self.signals,[])
        self.assertEqual(self.guard.uncollected,1)

    def test_transient_failure(self):
        probe = self.lsof
        calls = []
        def retry(*args):
            calls.append(1)
            if len(calls)==1:
                raise OSError()
            return probe(*args)
        self.replace(guard,'lsof',retry)
        self.test_verified_service()

    def test_absent_registration(self):
        self.reg.unlink()
        self.guard.close()
        self.assertEqual((self.guard.collected,self.guard.uncollected),(0,0))
        self.assertEqual(getattr(self.guard,'observation',None),'registration_not_observed')
        self.assertFalse(self.signals)

    def test_wait_for_late_registration(self):
        self.reg.unlink()
        self.replace(guard.time, 'sleep', lambda _: self.register(42))
        self.test_verified_service()

    def test_foreign_cwd(self):
        self.cwd = ['n/']
        with self.assertRaises(RuntimeError):
            self.guard.close()
        self.assertFalse(self.signals)

    def test_missing_data_file(self):
        self.files = []
        with self.assertRaises(RuntimeError):
            self.guard.close()
        self.assertFalse(self.signals)

    def test_adoption_before_verification(self):
        samples = iter([(97,self.now,50)])
        self.replace(guard,'birth',lambda _: next(samples,self.generation))
        self.test_verified_service()

    def test_old_process(self):
        self.generation = (1,self.now-2,0)
        with self.assertRaises(RuntimeError):
            self.guard.close()
        self.assertFalse(self.signals)

    def test_pid_replaced_before_signal(self):
        original = self.guard.gone
        def replace():
            self.register(43)
            return original()
        self.guard.gone = replace
        with self.assertRaises(RuntimeError):
            self.guard.close()
        self.assertFalse(self.signals)

    def change_device(self):
        original = Path.stat
        root = self.root
        def changed(path,*args,**kwargs):
            current = original(path,*args,**kwargs)
            if path != root:
                return current
            fields = list(current)
            fields[2] += 1
            return os.stat_result(fields)
        self.replace(Path,'stat',changed)

    def test_device_drift(self):
        self.change_device()
        with self.assertRaises(RuntimeError):
            self.guard.close()
        self.assertFalse(self.signals)

    def test_cwd_is_not_a_data_file(self):
        self.cwd = ['n'+str(self.db.parent / 'cache')]
        self.files = ['fcwd','tDIR',*self.cwd]
        with self.assertRaises(RuntimeError):
            self.guard.close()
        self.assertFalse(self.signals)

    def after_term(self, drift):
        def stubborn(pid,sig):
            if sig:
                self.signals.append((pid,sig))
                if sig == signal.SIGTERM:
                    drift()
                else:
                    self.alive = False
            elif not self.alive:
                raise ProcessLookupError()
        self.replace(os,'kill',stubborn)
        with self.assertRaises(RuntimeError):
            self.guard.close()
        self.assertEqual(self.signals,[(42,signal.SIGTERM)])
        self.assertEqual(self.guard.uncollected,1)

    def test_device_drift_before_kill(self):
        self.after_term(self.change_device)

    def test_lost_file_before_kill(self):
        self.after_term(self.db.unlink)

    def test_birth_changes_during_verification(self):
        def drift(*args):
            self.generation = (1,self.now,51)
            return self.lsof(*args)
        self.replace(guard,'lsof',drift)
        with self.assertRaises(RuntimeError):
            self.guard.close()
        self.assertFalse(self.signals)
        self.assertEqual(self.guard.uncollected,1)


if __name__ == '__main__':
    unittest.main()
