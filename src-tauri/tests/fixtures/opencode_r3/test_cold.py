"""自启服务身份缺失、轮换、采样失败均不能授权发信号。"""
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import Mock, patch
import cold


class ServiceProof(unittest.TestCase):
    def setUp(self):
        root = tempfile.TemporaryDirectory()
        self.addCleanup(root.cleanup)
        self.svc = cold.Managed.__new__(cold.Managed)
        self.svc.registration = Path(root.name).resolve() / 'service.json'
        self.svc.registration.write_text(json.dumps(dict(pid=43, url='http://127.0.0.1:1234')))
        self.svc.files = Path(root.name).resolve()
        self.svc.port = 1234
        self.svc.identity = None
        self.when = (42, 10, 4)
        db = self.svc.files / 'db'
        db.touch()
        meta = db.stat()
        self.files = ['f5','tREG','D'+hex(meta.st_dev),'i'+str(meta.st_ino),'n'+str(db)]
        self.ports = ['f1']

    def test_only_matching_numeric_regular_descriptor_counts(self):
        fd, kind, device, inode, name = self.files
        self.assertTrue(cold.holds_data_file(self.svc.files, ['p43', 'fcwd', 'tDIR', name, *self.files]))
        for rows in [
            ['fcwd', kind, device, inode, name],
            [fd, 'tDIR', device, inode, name],
            [fd, kind, device, 'f9', inode, name],
            [fd, kind, 'D0x0', inode, name],
            [fd, kind, device, 'i0', name],
            [fd, kind, device, name],
            [fd, kind, device, inode, name, name],
            [fd, kind, device, inode, 'n'+str(self.svc.files / '..' / self.svc.files.name / 'db')],
        ]:
            with self.subTest(rows=rows):
                self.assertFalse(cold.holds_data_file(self.svc.files, rows))

    def test_no_cross_descriptor_proof(self):
        self.assertFalse(cold.holds_data_file(self.svc.files,
            [*self.files[:-1], 'fcwd', 'tDIR', self.files[-1]]))

    def test_discovery_retries_and_binds_creation(self):
        with patch.object(cold, 'children', [(Mock(pid=42), (1, 10, 2))]), \
             patch.object(cold, 'birth', side_effect=[AssertionError(), self.when, self.when, (42, 10, 5)]), \
             patch.object(cold, 'path', return_value=cold.binary), \
             patch.object(cold, 'lsof', side_effect=[self.ports, self.files]), \
             patch.object(cold.os, 'kill') as kill:
            self.svc.discover(lambda: None, 2)
            self.assertEqual(self.svc.identity, (43, (10, 4)))
            with self.assertRaises(AssertionError):
                self.svc.verify()
            kill.assert_not_called()

    def test_lost_proof_blocks_signals(self):
        self.svc.identity = (43, (10, 4))
        for proof in [([], self.files), (self.ports, ['n/other/db'])]:
            with patch.object(cold, 'children', [(Mock(pid=42), (1, 10, 2))]), \
                 patch.object(cold, 'birth', return_value=self.when), \
                 patch.object(cold, 'path', return_value=cold.binary), \
                 patch.object(cold, 'lsof', side_effect=proof), \
                 patch.object(cold.os, 'kill') as kill:
                with self.assertRaises(AssertionError):
                    self.svc.stop()
                kill.assert_called_once_with(43, 0)


if __name__ == '__main__':
    unittest.main()
