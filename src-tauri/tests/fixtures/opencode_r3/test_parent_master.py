"""用系统 SDK 单独编译故障注入夹具；不链接到应用。"""
import pathlib
import subprocess
import sys
import tempfile
import unittest


@unittest.skipUnless(sys.platform == 'darwin', 'requires macOS libproc')
class ParentMaster(unittest.TestCase):
    def test_candidate_failures(self):
        with tempfile.TemporaryDirectory() as tmp:
            fixture = pathlib.Path(__file__).with_suffix('.c')
            binary = pathlib.Path(tmp) / 'master-check'
            subprocess.run(['/usr/bin/clang', '-Wall', '-Werror', str(fixture),
                            '-o', str(binary)], check=True)
            subprocess.run([str(binary)], check=True)


if __name__ == '__main__':
    unittest.main()
