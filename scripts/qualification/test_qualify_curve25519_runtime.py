import importlib.util
import os
from pathlib import Path
import sys
import tempfile
import unittest


SOURCE = Path(__file__).with_name("qualify_curve25519_backport.py")
SPEC = importlib.util.spec_from_file_location("curve25519_runtime_guard", SOURCE)
assert SPEC is not None and SPEC.loader is not None
QUALIFY = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = QUALIFY
SPEC.loader.exec_module(QUALIFY)


@unittest.skipUnless(os.name == "posix", "qualification subprocesses require POSIX process groups")
class OwnedCommandRuntimeTests(unittest.TestCase):
    def run_fixture(self, program, timeout=2, limit=1024):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            stdout = root / "stdout.log"
            stderr = root / "stderr.log"
            result = QUALIFY.run_owned_command_bounded(
                command=[sys.executable, "-c", program],
                cwd=root,
                env=QUALIFY.build_sanitized_env(cargo_build_jobs=1),
                timeout_secs=timeout,
                max_stdout_bytes=limit,
                max_stderr_bytes=limit,
                stdout_log_path=stdout,
                stderr_log_path=stderr,
            )
            self.assertTrue(result["process_group_drain"]["drained"])
            self.assertFalse(QUALIFY.process_group_exists(result["process_group_drain"]["pgid"]))
            self.assertEqual(stdout.read_text(), result["stdout_text"])
            self.assertEqual(stderr.read_text(), result["stderr_text"])
            self.assertLessEqual(stdout.stat().st_size, limit)
            self.assertLessEqual(stderr.stat().st_size, limit)
            return result

    def test_success_captures_both_streams_and_reaps_process(self):
        result = self.run_fixture("import sys; print('output'); print('diagnostic', file=sys.stderr)")
        self.assertEqual(result["returncode"], 0)
        self.assertEqual(result["stdout_text"], "output\n")
        self.assertEqual(result["stderr_text"], "diagnostic\n")
        self.assertFalse(result["timed_out"])
        self.assertFalse(result["output_limit_exceeded"])

    def test_overflow_caps_each_stream_and_terminates_process(self):
        for fd, stream in ((1, "stdout"), (2, "stderr")):
            with self.subTest(stream=stream):
                result = self.run_fixture(
                    f"import os\nwhile True:\n    os.write({fd}, b'x' * 4096)\n"
                )
                self.assertTrue(result["output_limit_exceeded"])
                self.assertEqual(result["output_limit_stream"], stream)
                self.assertFalse(result["timed_out"])
                self.assertNotEqual(result["returncode"], 0)

    def test_timeout_terminates_process_and_refuses_success(self):
        result = self.run_fixture("import time; time.sleep(60)", timeout=0.1)
        self.assertTrue(result["timed_out"])
        self.assertFalse(result["output_limit_exceeded"])
        self.assertNotEqual(result["returncode"], 0)


if __name__ == "__main__":
    unittest.main()
