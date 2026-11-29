import ast
import importlib.util
import os
from pathlib import Path
import signal
import sys
import tempfile
import unittest
from unittest import mock


SCRIPT_PATH = Path(__file__).resolve().parent / "qualify_curve25519_backport.py"
SPEC = importlib.util.spec_from_file_location("qualify_curve25519_backport", SCRIPT_PATH)
assert SPEC is not None and SPEC.loader is not None
QUALIFY = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = QUALIFY
SPEC.loader.exec_module(QUALIFY)


class FakePopen:
    def __init__(self, pid: int, stdout_pipe, stderr_pipe, returncode: int | None = 0) -> None:
        self.pid = pid
        self.stdout = stdout_pipe
        self.stderr = stderr_pipe
        self._returncode = returncode

    def poll(self) -> int | None:
        return self._returncode

    def wait(self, timeout: float | None = None) -> int:
        if self._returncode is None:
            self._returncode = 0
        return self._returncode


def make_run_result(
    returncode: int,
    timed_out: bool = False,
    output_limit_exceeded: bool = False,
    drained: bool = True,
) -> dict:
    return {
        "returncode": returncode,
        "timed_out": timed_out,
        "output_limit_exceeded": output_limit_exceeded,
        "process_group_drain": {
            "pgid": 424242,
            "drained": drained,
            "signaled_term": False,
            "signaled_kill": False,
            "stray_descendants_found": False,
        },
    }


def make_failed_libtest_stdout(test_name: str) -> str:
    return (
        "running 1 test\n"
        f"test {test_name} ... FAILED\n\n"
        "failures:\n\n"
        "failures:\n"
        f"    {test_name}\n\n"
        "test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 25 filtered out; finished in 0.01s\n"
    )


def make_passing_libtest_stdout(test_name: str) -> str:
    return (
        "running 1 test\n"
        f"test {test_name} ... ok\n\n"
        "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 25 filtered out; finished in 0.01s\n"
    )


class NegativeControlMarkerTests(unittest.TestCase):
    def setUp(self) -> None:
        self.vendor_dir = Path("/tmp/disposable/candidate/vendor/third_party/curve25519-dalek-4.1.3")
        self.compile_line = (
            f"   Compiling curve25519-dalek v4.1.3 ({self.vendor_dir.resolve()})\n"
        )
        self.test_name = QUALIFY.PINNED_TEST_NAME

    def test_accepts_actual_kat_arithmetic_assertions(self) -> None:
        valid_panics = (
            "vartime_multiscalar_mul output must decompress to a valid Edwards point",
            "assertion `left == right` failed: vartime_multiscalar_mul output must match its decompressed on-curve point\n  left: a\n right: b",
            f"assertion `left == right` failed: vartime_multiscalar_mul produced {'11' * 32}, expected {QUALIFY.EXPECTED_PINNED_ANSWER_HEX}",
        )
        for panic_body in valid_panics:
            stderr_text = (
                self.compile_line
                + f"thread '{self.test_name}' (12345) panicked at {QUALIFY.KAT_SOURCE_REL}:43:10:\n"
                + panic_body
                + "\nnote: run with `RUST_BACKTRACE=1` environment variable to display a backtrace\n"
            )
            parsed = QUALIFY.parse_libtest_output(
                make_failed_libtest_stdout(self.test_name),
                stderr_text,
                self.test_name,
                self.vendor_dir,
            )
            self.assertTrue(
                QUALIFY.is_negative_control_qualified(make_run_result(101), parsed),
                f"expected arithmetic panic to qualify: {panic_body}",
            )

    def test_rejects_setup_decode_arbitrary_and_wrong_expected_hex_panics(self) -> None:
        rejected_panics = (
            f"{QUALIFY.KAT_SOURCE_REL}:6:52",
            "pinned Edwards vector must be valid hex",
            f"{QUALIFY.KAT_SOURCE_REL}:20:14",
            "pinned Edwards input point must decompress",
            f"{QUALIFY.KAT_SOURCE_REL}:27:9",
            "pinned input point 0 must be torsion-free",
            f"{QUALIFY.KAT_SOURCE_REL}:34:5",
            "direct Edwards point sum must match pinned expected compressed point",
            f"{QUALIFY.KAT_SOURCE_REL}:12:5",
            "arbitrary unexpected panic message",
            f"{QUALIFY.KAT_SOURCE_REL}:65:5",
            f"vartime_multiscalar_mul produced {'11' * 32}, expected {'00' * 32}",
            "crates/arc-crypto/src/other.rs:10:5",
            "vartime_multiscalar_mul output must decompress to a valid Edwards point",
        )
        for idx in range(0, len(rejected_panics), 2):
            location = rejected_panics[idx]
            panic_body = rejected_panics[idx + 1]
            stderr_text = (
                self.compile_line
                + f"thread '{self.test_name}' (12345) panicked at {location}:\n"
                + panic_body
                + "\n"
            )
            parsed = QUALIFY.parse_libtest_output(
                make_failed_libtest_stdout(self.test_name),
                stderr_text,
                self.test_name,
                self.vendor_dir,
            )
            self.assertFalse(
                QUALIFY.is_negative_control_qualified(make_run_result(101), parsed),
                f"expected non-arithmetic panic to be rejected: {location} {panic_body}",
            )

    def test_rejects_compile_error_as_negative_control(self) -> None:
        stderr_text = self.compile_line + "error[E0425]: cannot find value `x`\n"
        parsed = QUALIFY.parse_libtest_output("", stderr_text, self.test_name, self.vendor_dir)
        self.assertFalse(QUALIFY.is_negative_control_qualified(make_run_result(101), parsed))


class BoundedStreamingTests(unittest.TestCase):
    def test_live_stdout_budget_overflow_stops_terminates_and_fails_qualification(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            stdout_log = tmp_path / "out.log"
            stderr_log = tmp_path / "err.log"
            r_out, w_out = os.pipe()
            r_err, w_err = os.pipe()
            os.write(w_out, b"X" * 128)
            os.close(w_out)
            os.close(w_err)
            fake_proc = FakePopen(
                pid=424242,
                stdout_pipe=os.fdopen(r_out, "rb"),
                stderr_pipe=os.fdopen(r_err, "rb"),
                returncode=0,
            )
            drain_calls = []

            def fake_drain(pgid, proc, **kwargs):
                drain_calls.append((pgid, kwargs.get("force_terminate")))
                return {
                    "pgid": pgid,
                    "drained": True,
                    "signaled_term": True,
                    "signaled_kill": False,
                    "stray_descendants_found": False,
                }

            with (
                mock.patch.object(QUALIFY.subprocess, "Popen", return_value=fake_proc),
                mock.patch.object(QUALIFY, "drain_owned_process_group", side_effect=fake_drain),
            ):
                result = QUALIFY.run_owned_command_bounded(
                    command=["fake"],
                    cwd=tmp_path,
                    env={},
                    timeout_secs=10.0,
                    max_stdout_bytes=32,
                    max_stderr_bytes=32,
                    stdout_log_path=stdout_log,
                    stderr_log_path=stderr_log,
                )

            self.assertTrue(result["output_limit_exceeded"])
            self.assertEqual(result["output_limit_stream"], "stdout")
            self.assertEqual(result["stdout_bytes"], 32)
            self.assertEqual(stdout_log.read_bytes(), b"X" * 32)
            self.assertEqual(drain_calls, [(424242, True)])

            vendor_dir = Path("/tmp/disposable/candidate/vendor/third_party/curve25519-dalek-4.1.3")
            parsed_pass = QUALIFY.parse_libtest_output(
                make_passing_libtest_stdout(QUALIFY.PINNED_TEST_NAME),
                f"   Compiling curve25519-dalek v4.1.3 ({vendor_dir.resolve()})\n",
                QUALIFY.PINNED_TEST_NAME,
                vendor_dir,
            )
            self.assertFalse(QUALIFY.is_single_pass_qualified(result, parsed_pass))

    def test_helper_command_raises_when_output_budget_exceeded(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            r_out, w_out = os.pipe()
            r_err, w_err = os.pipe()
            os.write(w_err, b"E" * 64)
            os.close(w_out)
            os.close(w_err)
            fake_proc = FakePopen(
                pid=424243,
                stdout_pipe=os.fdopen(r_out, "rb"),
                stderr_pipe=os.fdopen(r_err, "rb"),
                returncode=0,
            )
            fake_drain_info = {
                "pgid": 424243,
                "drained": True,
                "signaled_term": True,
                "signaled_kill": False,
                "stray_descendants_found": False,
            }
            with (
                mock.patch.object(QUALIFY.subprocess, "Popen", return_value=fake_proc),
                mock.patch.object(QUALIFY, "drain_owned_process_group", return_value=fake_drain_info),
            ):
                with self.assertRaises(QUALIFY.QualificationError):
                    QUALIFY.run_helper_command(
                        command=["fake"],
                        cwd=tmp_path,
                        env={},
                        timeout_secs=10,
                        max_stdout_bytes=16,
                        max_stderr_bytes=16,
                    )


class OwnedProcessGroupDrainTests(unittest.TestCase):
    def test_drains_lingering_descendants_even_when_leader_already_exited(self) -> None:
        pgid = 9_999_991
        fake_proc = FakePopen(pid=pgid, stdout_pipe=None, stderr_pipe=None, returncode=0)
        signals_sent = []
        state = {"descendant_alive": True}

        def fake_killpg(target_pgid: int, sig: int) -> None:
            if sig == 0:
                if state["descendant_alive"]:
                    return
                raise ProcessLookupError
            signals_sent.append((target_pgid, sig))
            if sig == signal.SIGTERM:
                state["descendant_alive"] = False

        with (
            mock.patch.object(QUALIFY.os, "killpg", side_effect=fake_killpg),
            mock.patch.object(QUALIFY.time, "sleep", return_value=None),
        ):
            info = QUALIFY.drain_owned_process_group(
                pgid=pgid,
                proc=fake_proc,
                term_grace_secs=0.05,
                kill_grace_secs=0.05,
                force_terminate=False,
            )

        self.assertTrue(info["drained"])
        self.assertTrue(info["stray_descendants_found"])
        self.assertTrue(info["signaled_term"])
        self.assertFalse(info["signaled_kill"])
        self.assertEqual(signals_sent, [(pgid, signal.SIGTERM)])

    def test_escalates_to_sigkill_after_leader_exits_on_sigterm_with_stubborn_descendant(self) -> None:
        pgid = 9_999_992
        fake_proc = FakePopen(pid=pgid, stdout_pipe=None, stderr_pipe=None, returncode=None)
        signals_sent = []
        state = {"descendant_alive": True}
        clock = {"now": 0.0}

        def fake_monotonic() -> float:
            clock["now"] += 0.03
            return clock["now"]

        def fake_killpg(target_pgid: int, sig: int) -> None:
            if sig == 0:
                if state["descendant_alive"]:
                    return
                raise ProcessLookupError
            signals_sent.append((target_pgid, sig))
            if sig == signal.SIGTERM:
                fake_proc._returncode = -signal.SIGTERM
            elif sig == signal.SIGKILL:
                state["descendant_alive"] = False

        with (
            mock.patch.object(QUALIFY.os, "killpg", side_effect=fake_killpg),
            mock.patch.object(QUALIFY.time, "monotonic", side_effect=fake_monotonic),
            mock.patch.object(QUALIFY.time, "sleep", return_value=None),
        ):
            info = QUALIFY.drain_owned_process_group(
                pgid=pgid,
                proc=fake_proc,
                term_grace_secs=0.05,
                kill_grace_secs=0.05,
                force_terminate=True,
            )

        self.assertTrue(info["drained"])
        self.assertTrue(info["signaled_term"])
        self.assertTrue(info["signaled_kill"])
        self.assertEqual(signals_sent, [(pgid, signal.SIGTERM), (pgid, signal.SIGKILL)])

    def test_reports_undrained_and_raises_if_descendant_survives_sigkill(self) -> None:
        pgid = 9_999_993
        fake_proc = FakePopen(pid=pgid, stdout_pipe=None, stderr_pipe=None, returncode=0)
        clock = {"now": 0.0}

        def fake_monotonic() -> float:
            clock["now"] += 0.1
            return clock["now"]

        def fake_killpg(_pgid: int, _sig: int) -> None:
            return None

        with (
            mock.patch.object(QUALIFY.os, "killpg", side_effect=fake_killpg),
            mock.patch.object(QUALIFY.time, "monotonic", side_effect=fake_monotonic),
            mock.patch.object(QUALIFY.time, "sleep", return_value=None),
        ):
            info = QUALIFY.drain_owned_process_group(
                pgid=pgid,
                proc=fake_proc,
                term_grace_secs=0.05,
                kill_grace_secs=0.05,
                force_terminate=True,
            )

        self.assertFalse(info["drained"])
        self.assertTrue(info["signaled_term"])
        self.assertTrue(info["signaled_kill"])

        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            r_out, w_out = os.pipe()
            r_err, w_err = os.pipe()
            os.close(w_out)
            os.close(w_err)
            undrained_proc = FakePopen(
                pid=pgid,
                stdout_pipe=os.fdopen(r_out, "rb"),
                stderr_pipe=os.fdopen(r_err, "rb"),
                returncode=0,
            )
            with (
                mock.patch.object(QUALIFY.subprocess, "Popen", return_value=undrained_proc),
                mock.patch.object(QUALIFY, "drain_owned_process_group", return_value=info),
            ):
                with self.assertRaises(QUALIFY.QualificationError):
                    QUALIFY.run_owned_command_bounded(
                        command=["fake"],
                        cwd=tmp_path,
                        env={},
                        timeout_secs=5.0,
                        max_stdout_bytes=64,
                        max_stderr_bytes=64,
                    )

    def test_rejects_unsafe_pgids(self) -> None:
        for bad_pgid in (0, 1, -5, os.getpid(), os.getpgrp()):
            with self.assertRaises(QUALIFY.QualificationError):
                QUALIFY.validate_owned_pgid(bad_pgid)


class ErrorBoundaryAndPinEnforcementTests(unittest.TestCase):
    def test_script_has_no_broad_exception_catches(self) -> None:
        tree = ast.parse(SCRIPT_PATH.read_text(encoding="utf-8"))
        for node in ast.walk(tree):
            if not isinstance(node, ast.ExceptHandler):
                continue
            self.assertIsNotNone(node.type, f"bare except found at line {node.lineno}")
            if isinstance(node.type, ast.Name):
                self.assertNotIn(
                    node.type.id,
                    {"Exception", "BaseException"},
                    f"broad except {node.type.id} found at line {node.lineno}",
                )
            elif isinstance(node.type, ast.Tuple):
                names = {
                    elt.id for elt in node.type.elts if isinstance(elt, ast.Name)
                }
                self.assertFalse(
                    names & {"Exception", "BaseException"},
                    f"broad except tuple {names} found at line {node.lineno}",
                )
        self.assertNotIn(Exception, QUALIFY.EXPECTED_QUALIFICATION_ERRORS)
        self.assertNotIn(BaseException, QUALIFY.EXPECTED_QUALIFICATION_ERRORS)
        self.assertNotIn(KeyError, QUALIFY.EXPECTED_QUALIFICATION_ERRORS)
        self.assertNotIn(TypeError, QUALIFY.EXPECTED_QUALIFICATION_ERRORS)

    def test_sanitized_env_pins_exact_nightly_toolchain_and_scrubs_rustflags(self) -> None:
        dirty_env = {
            "PATH": "/usr/bin",
            "RUSTUP_TOOLCHAIN": "nightly-2026-09-01",
            "RUSTFLAGS": "--cfg curve25519_dalek_backend=\"serial\"",
            "CARGO_ENCODED_RUSTFLAGS": "--cfg\x1fbad",
            "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS": "-C target-cpu=native",
        }
        with mock.patch.dict(os.environ, dirty_env, clear=True):
            sanitized = QUALIFY.build_sanitized_env(cargo_build_jobs=1)
        self.assertEqual(sanitized["RUSTUP_TOOLCHAIN"], QUALIFY.PINNED_TOOLCHAIN_CHANNEL)
        self.assertNotIn("RUSTFLAGS", sanitized)
        self.assertNotIn("CARGO_ENCODED_RUSTFLAGS", sanitized)
        self.assertNotIn("CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS", sanitized)

    def test_validate_toolchain_rejects_unpinned_nightly(self) -> None:
        base_toolchain = {
            "pinned_toolchain_channel": QUALIFY.PINNED_TOOLCHAIN_CHANNEL,
            "env_rustup_toolchain": QUALIFY.PINNED_TOOLCHAIN_CHANNEL,
            "active_toolchain_token": "nightly-2026-03-16-x86_64-unknown-linux-gnu",
            "expected_active_toolchain_token": "nightly-2026-03-16-x86_64-unknown-linux-gnu",
            "active_toolchain_matches_pin": True,
            "matches_rustup_pinned_rustc": True,
            "matches_rustup_pinned_cargo": True,
            "rustc_version_verbose": ["rustc 1.96.0-nightly (deadbeef 2026-03-15)"],
            "rustc_release": "1.96.0-nightly",
            "rustc_host": "x86_64-unknown-linux-gnu",
            "rustc_is_nightly": True,
            "cargo_version": "cargo 1.96.0-nightly",
        }
        base_hardware = {
            "system": "Linux",
            "machine": "x86_64",
            "probe": {
                "target_arch": "x86_64",
                "avx2": True,
                "avx512f": True,
                "avx512vl": True,
                "avx512ifma": True,
            },
        }
        QUALIFY.validate_toolchain_and_hardware(base_toolchain, base_hardware)

        for field, bad_value in (
            ("env_rustup_toolchain", "nightly-2026-04-01"),
            ("active_toolchain_matches_pin", False),
            ("matches_rustup_pinned_rustc", False),
            ("matches_rustup_pinned_cargo", False),
        ):
            mutated = dict(base_toolchain)
            mutated[field] = bad_value
            with self.assertRaises(QUALIFY.QualificationError):
                QUALIFY.validate_toolchain_and_hardware(mutated, base_hardware)

    def test_cli_rejects_test_name_and_toolchain_overrides(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            out_dir = Path(tmp) / "out"
            with self.assertRaises(SystemExit):
                QUALIFY.main(
                    [
                        "--output-dir",
                        str(out_dir),
                        "--test-name",
                        "signature::tests::unrelated_test",
                    ]
                )
            self.assertFalse(out_dir.exists())
            with self.assertRaises(SystemExit):
                QUALIFY.main(
                    [
                        "--output-dir",
                        str(out_dir),
                        "--expected-toolchain-channel",
                        "nightly-2026-04-01",
                    ]
                )
            self.assertFalse(out_dir.exists())


if __name__ == "__main__":
    unittest.main()
