"""仅用本地临时文件和模拟进程，绝不执行 CLI、Cargo 或浏览器。"""
import contextlib
import io
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import run_macos as r


class Safety(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.base = Path(temp.name).resolve()

    def test_invalid_inputs_and_list_no_process_no_leak(self):
        with patch.object(r, "execute", side_effect=AssertionError) as execute:
            output = io.StringIO()
            with contextlib.redirect_stdout(output), contextlib.redirect_stderr(output):
                for args in ([], ["--ignored"], ["--list", "SECRET"], ["plain", "SECRET"],
                             ["plain", "/SECRET", "--exact"], ["browser", "/SECRET"],
                             ["--list-all", "/SECRET"], ["unknown", "/SECRET"]):
                    self.assertNotEqual(r.main(args), 0)
                self.assertEqual(r.main(["--list"]), 0)
            execute.assert_not_called()
            self.assertNotIn("SECRET", output.getvalue())
            self.assertEqual(len(set(r.CASES.values())), 21)

    def test_no_diagnostics(self):
        with patch.object(r, "execute", side_effect=RuntimeError("SECRET")) as execute:
            output = io.StringIO()
            with contextlib.redirect_stdout(output), contextlib.redirect_stderr(output):
                self.assertNotEqual(r.main(["plain", "/SECRET/opencode"]), 0)
            execute.assert_called_once()
            self.assertNotIn("SECRET", output.getvalue())

    def test_exact_result(self):
        name = r.CASES["managed"]
        ok = f"running 1 test\ntest {name} ... ok\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 15 filtered out; finished in 1.00s\n"
        r.result(name, ok)
        for bad in ("", ok * 2, ok.replace(name, name+"x"), ok.replace("1 passed", "2 passed"),
                    ok.replace("0 ignored", "1 ignored"), ok.replace("0 failed", "1 failed")):
            with self.assertRaises(r.Unsafe):
                r.result(name, bad)

    def test_paths(self):
        ok = [f"key{i} {self.base}/{i}" for i in range(10)]
        r.paths(self.base, "\n".join(ok))
        for bad in (ok[:-1], ok*2, ok[:-1]+[ok[0]], ok[:-1]+["key9 /outside"]):
            with self.assertRaises(r.Unsafe):
                r.paths(self.base, "\n".join(bad))
        (self.base/"9").symlink_to(self.base.parent)
        with self.assertRaises(r.Unsafe):
            r.paths(self.base, "\n".join(ok))

    def test_ownership_and_busy(self):
        root = r.Root(self.base, "r3oc.", 6)
        with patch.object(r, "inactive", return_value=False):
            with self.assertRaises(r.Unsafe):
                r.release([root])
        self.assertTrue(root.path.exists())
        with patch.object(r, "inactive", return_value=True):
            marker = root.path/".r3-owner"
            marker.chmod(0o644)
            with self.assertRaises(r.Unsafe):
                r.release([root])
            marker.chmod(0o600)
            marker.rename(root.path/"old")
            marker.write_bytes(r.MARKER)
            marker.chmod(0o600)
            with self.assertRaises(r.Unsafe):
                r.release([root])
            self.assertTrue(root.path.exists())

    def test_cleanup_all_or_none(self):
        a, b = [r.Root(self.base, "r3oc.", 6) for _ in range(2)]
        with patch.object(r, "inactive", side_effect=[True, False]):
            with self.assertRaises(r.Unsafe):
                r.release([a, b])
        self.assertTrue(a.path.exists() and b.path.exists())
        with patch.object(r, "inactive", return_value=True):
            r.release([a,b])
        self.assertFalse(a.path.exists() or b.path.exists())

    def test_private_file_alias(self):
        p = self.base/"request"
        p.write_bytes(b"{}")
        p.chmod(0o600)
        self.assertEqual(r.private(p, 512), b"{}")
        (self.base/"alias").symlink_to(p)
        with self.assertRaises(r.Unsafe):
            r.private(self.base/"alias", 512)
        os.link(p, self.base/"link")
        with self.assertRaises(r.Unsafe):
            r.private(p, 512)

    def test_evidence(self):
        proof = dict(ownedCollected=4, revoked=2, installCollected=1,
                     installObservation="registration_observed", SECRET="SECRET",
                     browser=dict(cards=3, visiblePair=2, pairs=1, detailReads=2, sse=1,
                                  staticOk=2, wrongOriginOrWrite=0, errors=0))
        self.assertNotIn("SECRET", str(r.evidence("browser", proof)))
        for bad in ({}, dict(proof, revoked=1), dict(proof, ownedCollected=True),
                    dict(proof, browser=dict(proof["browser"], detailReads=1))):
            with self.assertRaises(r.Unsafe):
                r.evidence("browser", bad)


    def test_timeout_and_eof_do_not_kill(self):
        children = r.Children()
        with patch.object(r.subprocess, "Popen") as spawn:
            child = children.launch(["fake"], self.base, {})
            child.communicate.side_effect = r.subprocess.TimeoutExpired("fake", 1)
            with self.assertRaises(r.subprocess.TimeoutExpired):
                children.finish(child, 1)
            with self.assertRaises(r.subprocess.TimeoutExpired):
                children.drain()
            child.kill.assert_not_called()
            child.terminate.assert_not_called()
            self.assertIs(spawn.call_args.kwargs["stdin"], r.subprocess.DEVNULL)
            child.communicate.side_effect = None
            child.communicate.return_value = (b"", None)
            child.returncode = 0
            with self.assertRaises(r.Unsafe):
                r.result(r.CASES["plain"], children.finish(child, 1))

    def test_private_environment_and_project(self):
        with patch.dict(os.environ, {"OPENAI_API_KEY": "SECRET", "PYTHONOPTIMIZE": "1",
                                    "CARGO_TARGET_AARCH64_APPLE_DARWIN_RUNNER": "SECRET"}):
            root = r.Root(self.base, "r3oc.", 6)
            env = r.live_env(root, Path("/fake/opencode"), "test", None, False)
            self.assertNotIn("SECRET", str(env))
            self.assertNotIn("PYTHONOPTIMIZE", env)
            self.assertNotIn("R3_LIVE_PROJECT", env)
            self.assertNotIn("R3_BROWSER_PROOF", env)
            self.assertEqual(env["PATH"], str(root.path/"bin"))
            for key, name in r.ENV_DIRS.items():
                self.assertEqual(Path(env[key]).resolve(), root.path/name)
            shared = self.base/"shared"
            shared.mkdir()
            with patch.object(r, "SHARED", shared), patch.object(r, "inactive", return_value=True):
                other = r.Root(self.base, "r3oc.", 6)
                project = r.Root(shared, "r3project.", 8)
                env = r.live_env(other, Path("/fake/opencode"), "test", project, False)
                self.assertEqual(Path(env["R3_LIVE_PROJECT"]), project.path/"p")
                (project.path/"p/foreign").touch()
                with self.assertRaises(r.Unsafe):
                    r.release([other, project])
                self.assertTrue(other.path.exists() and project.path.exists())

    def test_registration_and_identity(self):
        registry = []
        with patch.object(r, "create", side_effect=OSError):
            with self.assertRaises(OSError):
                r.Root(self.base, "r3oc.", 6, registry)
        self.assertEqual(len(registry), 1)
        root = r.Root(self.base, "r3oc.", 6)
        root.path.rename(self.base/"original")
        root.path.mkdir(mode=0o700)
        with self.assertRaises(r.Unsafe):
            root.verify()

    def test_browser_identity(self):
        root = r.Root(self.base, "r3oc.", 6)
        with patch.object(r.subprocess, "Popen") as child:
            child.pid = 999
            child.poll.return_value = None
            request = root.path/".r3-ui-request"
            r.create(request, b'{"pid":999,"port":9999,"pin":"0000","count":3}')
            r.challenge(root, child)
            child.pid = 888
            with self.assertRaises(r.Unsafe):
                r.challenge(root, child)
            child.pid = 999
            child.poll.return_value = 0
            with self.assertRaises(r.Unsafe):
                r.challenge(root, child)

    def test_browser_diagnostics(self):
        good = 'R3 mobile browser {"cards":3} policy/native closed 1 1 view GET requests 4 bound reloads 2'
        self.assertEqual(r.browser_output(good), ({"cards":3}, 4))
        for bad in (good+"SECRET", good.replace("requests 4", "requests 3"),
                    good.replace("reloads 2", "reloads 1"), good.replace("closed 1", "closed 0")):
            with self.assertRaises(r.Unsafe):
                r.browser_output(bad)

    def test_cargo_identity(self):
        test = r.RUST/"target/debug/deps/multi_agents_manager_lib-abc123"
        row = dict(reason="compiler-artifact", executable=str(test),
                   manifest_path=str(r.RUST/"Cargo.toml"), profile={"test": True},
                   target={"name": "multi_agents_manager_lib"})
        line = r.json.dumps(row)
        self.assertEqual(r.artifact(line), test)
        for bad in ("", line+"\n"+line, r.json.dumps(dict(row, executable="/fake")),
                    r.json.dumps(dict(row, manifest_path="/other/Cargo.toml"))):
            with self.assertRaises(r.Unsafe):
                r.artifact(bad)


    def test_framework_image(self):
        version = f"{sys.version_info.major}.{sys.version_info.minor}"
        suffix = f"/Library/Frameworks/Python3.framework/Versions/{version}"
        with patch.object(r.sys, "base_prefix", "/fake"+suffix):
            with self.assertRaises(r.Unsafe):
                r.python_app()
        for base in ("/Library/Developer/CommandLineTools", "/Applications/Xcode.app/Contents/Developer"):
            prefix = base+suffix
            with patch.object(r.sys, "base_prefix", prefix), patch.object(r, "canonical") as canonical, \
                    patch.object(r.os, "access", side_effect=lambda _, flag: flag == os.X_OK):
                info = canonical.return_value
                info.st_uid = 0
                info.st_mode = 0o100755
                self.assertEqual(r.python_app(), Path(prefix)/"Resources/Python.app/Contents/MacOS/Python")
                for uid, mode in ((501, 0o100755), (0, 0o100775), (0, 0o040755)):
                    info.st_uid, info.st_mode = uid, mode
                    with self.assertRaises(r.Unsafe):
                        r.python_app()
                info.st_mode = 0o100755
                with patch.object(r.os, "access", return_value=True):
                    with self.assertRaises(r.Unsafe):
                        r.python_app()


    def test_redacted_exact_failure_only(self):
        output = (b"thread 'SECRET' (999999) panicked at src/remote/opencode_r3/windows/launch.rs:214:36:\n"
                  b"thread 'SECRET' (999999) panicked at /SECRET/src/remote/opencode_r3.rs:87:3:\n"
                  b"fixture failure phase=SECRET cold=Some(false) at Some(72)\n"
                  b"fixture terminalFailures=Some(1) serviceFailures=Some(0)\n"
                  b"fixture teardown success=false installation=(SECRET) collected=Some(2) uncollected=Some(1)\n"
                  b"fixture failure phase=delivery cold=Some(true) at Some(999999)\n"
                  b"SECRET /SECRET 127.0.0.1:1234\n")
        expected = dict(module="launch", line=214, cold=False, errorLine=72,
                        terminalFailures=1, serviceFailures=0, collected=2, uncollected=1)
        self.assertEqual(r.failure_counts(output), expected)
        for exact in (False, True):
            children = r.Children()
            with patch.object(r.subprocess, "Popen"):
                child = children.launch(["fake"], self.base, {})
                child.communicate.return_value = (output, None)
                child.returncode = 101
                errors = io.StringIO()
                with contextlib.redirect_stderr(errors), self.assertRaises(r.Unsafe):
                    children.finish(child, 1, exact_test=exact)
                if exact:
                    self.assertEqual(r.json.loads(errors.getvalue()), {"fixtureFailure": expected})
                else:
                    self.assertEqual(errors.getvalue(), "")


    def test_bash_only_in_project_probe(self):
        root = r.Root(self.base, "r3oc.", 6)
        project = r.Root(self.base, "r3project.", 8)
        with patch.object(r, "python_app", return_value=Path("/fake/python")):
            for mode in (None, project):
                profile = r.sandbox(root, self.base, Path("/fake/opencode"), Path("/fake/test"), mode)[-1]
                self.assertEqual(profile.count('(literal "/bin/bash")'), int(mode is not None))
                self.assertIn('(deny process-exec (literal "/usr/bin/open")', profile)
        self.assertEqual(r.PROJECT_PROBE, ("/usr/bin/env", "-i", "PATH=/usr/bin:/bin", "/bin/sh",
                                          "-c", 'exec "$@"', "sh", "/usr/bin/env", "-i"))


    def test_install_eof_requires_seven_exact_fields(self):
        report = dict(installObservation="registration_observed", installCollected=1,
                      installUncollected=0, collected=0, uncollected=0,
                      terminalFailures=0, serviceFailures=0)
        r.evidence("install", report)
        for key in report:
            bad = report.copy()
            del bad[key]
            with self.assertRaises(r.Unsafe):
                r.evidence("install", bad)
            for value in (0 if key == "installCollected" else 1, False):
                bad[key] = value
                with self.assertRaises(r.Unsafe):
                    r.evidence("install", bad)
        with self.assertRaises(r.Unsafe):
            r.evidence("install", dict(report, unknown=0))


    def test_playwright_version_before_build(self):
        pw = self.base/"playwright"
        pw.mkdir()
        cache = self.base/"cache"
        (cache/"chromium-test").mkdir(parents=True)
        binary, node = self.base/"opencode", self.base/"node"
        args = ["browser", *map(str, (binary, node, pw, cache))]
        manifest = pw/"package.json"
        with contextlib.ExitStack() as stack:
            for name in ("system_parent", "ancestry", "trusted", "release"):
                stack.enter_context(patch.object(r, name))
            stack.enter_context(patch.object(r.pwd, "getpwuid", return_value=type("User", (), {
                "pw_dir": str(self.base), "pw_name": "test"})()))
            stack.enter_context(patch.object(r.os, "umask"))
            stack.enter_context(patch.object(r, "Root"))
            build = stack.enter_context(patch.object(r, "compile_test", side_effect=RuntimeError))
            launch = stack.enter_context(patch.object(r.subprocess, "Popen", side_effect=RuntimeError))
            stack.enter_context(contextlib.redirect_stderr(io.StringIO()))
            for version in ("1.48.0", "1.66.0"):
                manifest.write_text(r.json.dumps(dict(name="playwright", version=version)))
                r.prerequisites("browser", binary, (node, pw, cache))
            for version in (None, 148, "", "1.47.99", "2.48.0", "1.48", "1.48.x",
                            "1.048.0", "1.48.00", "1.48.0junk", "1.48.0\n"):
                package = {"name": "playwright"}
                if version is not None:
                    package["version"] = version
                manifest.write_text(r.json.dumps(package))
                with self.subTest(version=version):
                    self.assertNotEqual(r.main(args), 0)
                    self.assertEqual(build.call_count, 0)
                    self.assertEqual(launch.call_count, 0)


if __name__ == "__main__":
    unittest.main()
