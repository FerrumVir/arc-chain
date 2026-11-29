from __future__ import annotations

import hashlib
import importlib.util
import os
from pathlib import Path
import sys
import tempfile
from typing import Any
import unittest

HERE = Path(__file__).resolve().parent
REPO_ROOT = HERE.parent.parent
MODULE_PATH = HERE / "qualify_curve25519_backport.py"
SPEC = importlib.util.spec_from_file_location("qualify_curve25519_backport", MODULE_PATH)
assert SPEC is not None and SPEC.loader is not None
qcb = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = qcb
SPEC.loader.exec_module(qcb)

TEST_NAME = qcb.DEFAULT_TEST_NAME
PINNED_HEX = qcb.EXPECTED_PINNED_ANSWER_HEX


def make_run_result(returncode: int | None, timed_out: bool = False) -> dict[str, Any]:
    return {
        "returncode": returncode,
        "timed_out": timed_out,
        "output_limit_exceeded": False,
        "process_group_drain": {"drained": True},
    }


def make_vendor_stderr(vendor_dir: Path, extra_lines: str = "") -> str:
    return (
        f"   Compiling curve25519-dalek v4.1.3 ({vendor_dir.resolve()})\n"
        f"{extra_lines}"
        "   Compiling arc-crypto v0.8.28 (/tmp/candidate/crates/arc-crypto)\n"
        "    Finished `test` profile [unoptimized] target(s) in 1.23s\n"
        "     Running unittests src/lib.rs (target/debug/deps/arc_crypto-deadbeef)\n"
    )


def make_pass_stdout(test_name: str = TEST_NAME, filtered_out: int = 94) -> str:
    return (
        "\n"
        "running 1 test\n"
        f"test {test_name} ... ok\n"
        "\n"
        f"test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; {filtered_out} filtered out; finished in 0.01s\n"
        "\n"
    )


def make_fail_stdout(
    test_name: str = TEST_NAME,
    include_failures_section: bool = True,
    filtered_out: int = 94,
) -> str:
    failures_block = f"\nfailures:\n    {test_name}\n" if include_failures_section else ""
    return (
        "\n"
        "running 1 test\n"
        f"test {test_name} ... FAILED\n"
        f"{failures_block}"
        "\n"
        f"test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; {filtered_out} filtered out; finished in 0.01s\n"
        "\n"
    )


def make_pinned_answer_panic_stderr(
    vendor_dir: Path,
    test_name: str = TEST_NAME,
    thread_id: str | None = "4242",
) -> str:
    tid_part = f" ({thread_id})" if thread_id is not None else ""
    wrong_hex = "00" * 32
    return (
        make_vendor_stderr(vendor_dir)
        + f"\nthread '{test_name}'{tid_part} panicked at {qcb.KAT_SOURCE_REL}:65:5:\n"
        + f"assertion `left == right` failed: vartime_multiscalar_mul produced {wrong_hex}, expected {PINNED_HEX}\n"
        + "  left: CompressedEdwardsY: [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]\n"
        + " right: CompressedEdwardsY: [52, 103, 198, 170, 12, 238, 47, 97, 6, 143, 220, 189, 120, 139, 82, 202, 5, 106, 242, 48, 240, 76, 92, 59, 160, 87, 242, 234, 174, 185, 107, 151]\n"
        + "note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace\n"
    )


def make_off_curve_decompress_panic_stderr(
    vendor_dir: Path,
    test_name: str = TEST_NAME,
) -> str:
    return (
        make_vendor_stderr(vendor_dir)
        + f"\nthread '{test_name}' (4242) panicked at {qcb.KAT_SOURCE_REL}:43:10:\n"
        + "vartime_multiscalar_mul output must decompress to a valid Edwards point\n"
        + "note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace\n"
    )


def write_text(path: Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")


class ParseLibtestOutputAndSinglePassTests(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.root = Path(self._tmp.name)
        self.vendor_dir = self.root / "candidate" / qcb.VENDOR_DALEK_REL
        self.vendor_dir.mkdir(parents=True)
        self.other_vendor_dir = self.root / "original" / qcb.VENDOR_DALEK_REL
        self.other_vendor_dir.mkdir(parents=True)

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def test_named_test_success_with_ansi_escapes_qualifies(self) -> None:
        stderr = (
            f"\x1b[1;32m   Compiling\x1b[0m curve25519-dalek v4.1.3 ({self.vendor_dir.resolve()})\n"
            "    Finished `test` profile [unoptimized] target(s) in 0.50s\n"
        )
        stdout = (
            "\nrunning 1 test\n"
            f"test {TEST_NAME} ... \x1b[32mok\x1b[0m\n\n"
            "test result: \x1b[32mok\x1b[0m. 1 passed; 0 failed; 0 ignored; 0 measured; 94 filtered out; finished in 0.01s\n"
        )
        parsed = qcb.parse_libtest_output(stdout, stderr, TEST_NAME, self.vendor_dir)
        self.assertEqual(parsed["running_counts"], [1])
        self.assertEqual(parsed["named_ok_count"], 1)
        self.assertEqual(parsed["named_failed_count"], 0)
        self.assertEqual(parsed["compiling_dalek_count"], 1)
        self.assertEqual(parsed["compiling_disposable_vendor_count"], 1)
        self.assertEqual(len(parsed["result_summaries"]), 1)
        self.assertTrue(qcb.is_single_pass_qualified(make_run_result(0), parsed))
        self.assertFalse(qcb.is_negative_control_qualified(make_run_result(0), parsed))

    def test_zero_tests_rejected(self) -> None:
        stderr = make_vendor_stderr(self.vendor_dir)
        zero_stdout = (
            "\nrunning 0 tests\n\n"
            "test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 95 filtered out; finished in 0.00s\n"
        )
        for stdout in (zero_stdout, ""):
            with self.subTest(stdout=stdout):
                parsed = qcb.parse_libtest_output(stdout, stderr, TEST_NAME, self.vendor_dir)
                self.assertFalse(qcb.is_single_pass_qualified(make_run_result(0), parsed))
                self.assertFalse(qcb.is_negative_control_qualified(make_run_result(101), parsed))

    def test_derive_dependency_is_distinct_from_another_dalek_version(self) -> None:
        parsed = qcb.parse_libtest_output(
            make_pass_stdout(),
            make_vendor_stderr(self.vendor_dir, "   Compiling curve25519-dalek-derive v0.1.1\n"),
            TEST_NAME,
            self.vendor_dir,
        )
        self.assertEqual(parsed["compiling_dalek_count"], 1)
        self.assertTrue(qcb.is_single_pass_qualified(make_run_result(0), parsed))

    def test_panic_contradicts_passing_summary(self) -> None:
        parsed = qcb.parse_libtest_output(
            make_pass_stdout(),
            make_pinned_answer_panic_stderr(self.vendor_dir),
            TEST_NAME,
            self.vendor_dir,
        )
        self.assertFalse(qcb.is_single_pass_qualified(make_run_result(0), parsed))

    def test_wrong_test_name_passing_rejected(self) -> None:
        stdout = make_pass_stdout(test_name="dalek_regression_tests::some_other_test")
        stderr = make_vendor_stderr(self.vendor_dir)
        parsed = qcb.parse_libtest_output(stdout, stderr, TEST_NAME, self.vendor_dir)
        self.assertEqual(parsed["named_ok_count"], 0)
        self.assertFalse(qcb.is_single_pass_qualified(make_run_result(0), parsed))

    def test_compile_failure_rejected(self) -> None:
        stderr = (
            make_vendor_stderr(self.vendor_dir)
            + f"error[E0425]: cannot find value `missing` in this scope\n --> {qcb.KAT_SOURCE_REL}:12:5\n"
            + "error: could not compile `arc-crypto` (lib test) due to 1 previous error\n"
        )
        parsed = qcb.parse_libtest_output("", stderr, TEST_NAME, self.vendor_dir)
        self.assertEqual(parsed["running_counts"], [])
        self.assertEqual(parsed["result_summaries"], [])
        self.assertFalse(qcb.is_single_pass_qualified(make_run_result(101), parsed))
        self.assertFalse(qcb.is_negative_control_qualified(make_run_result(101), parsed))

    def test_timeout_rejected_even_with_passing_output(self) -> None:
        parsed = qcb.parse_libtest_output(
            make_pass_stdout(),
            make_vendor_stderr(self.vendor_dir),
            TEST_NAME,
            self.vendor_dir,
        )
        self.assertFalse(qcb.is_single_pass_qualified(make_run_result(0, timed_out=True), parsed))

    def test_wrong_exit_codes_rejected(self) -> None:
        parsed = qcb.parse_libtest_output(
            make_pass_stdout(),
            make_vendor_stderr(self.vendor_dir),
            TEST_NAME,
            self.vendor_dir,
        )
        for rc in (1, 101, -9, None):
            with self.subTest(returncode=rc):
                self.assertFalse(qcb.is_single_pass_qualified(make_run_result(rc), parsed))

    def test_duplicate_results_rejected(self) -> None:
        stderr = make_vendor_stderr(self.vendor_dir)
        dup_binary_stdout = make_pass_stdout() + make_pass_stdout()
        dup_line_stdout = (
            "\nrunning 1 test\n"
            f"test {TEST_NAME} ... ok\n"
            f"test {TEST_NAME} ... ok\n\n"
            "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s\n"
        )
        two_tests_stdout = (
            "\nrunning 2 tests\n"
            f"test {TEST_NAME} ... ok\n"
            "test other_test ... ok\n\n"
            "test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s\n"
        )
        for label, stdout in (
            ("duplicate_summary", dup_binary_stdout),
            ("duplicate_named_ok", dup_line_stdout),
            ("two_tests", two_tests_stdout),
        ):
            with self.subTest(case=label):
                parsed = qcb.parse_libtest_output(stdout, stderr, TEST_NAME, self.vendor_dir)
                self.assertFalse(qcb.is_single_pass_qualified(make_run_result(0), parsed))

    def test_ignored_tests_rejected(self) -> None:
        stderr = make_vendor_stderr(self.vendor_dir)
        only_ignored = (
            "\nrunning 1 test\n"
            f"test {TEST_NAME} ... ignored\n\n"
            "test result: ok. 0 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.00s\n"
        )
        passed_plus_ignored = (
            "\nrunning 1 test\n"
            f"test {TEST_NAME} ... ok\n\n"
            "test result: ok. 1 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.00s\n"
        )
        for label, stdout in (
            ("only_ignored", only_ignored),
            ("passed_plus_ignored", passed_plus_ignored),
        ):
            with self.subTest(case=label):
                parsed = qcb.parse_libtest_output(stdout, stderr, TEST_NAME, self.vendor_dir)
                self.assertFalse(qcb.is_single_pass_qualified(make_run_result(0), parsed))
                self.assertFalse(qcb.is_negative_control_qualified(make_run_result(101), parsed))

    def test_wrong_or_absent_vendored_compilation_rejected(self) -> None:
        stdout = make_pass_stdout()
        cases = (
            ("absent", "   Compiling arc-crypto v0.8.28 (/tmp/candidate/crates/arc-crypto)\n"),
            ("fresh_not_compiled", f"       Fresh curve25519-dalek v4.1.3 ({self.vendor_dir.resolve()})\n"),
            ("registry_v413", "   Compiling curve25519-dalek v4.1.3\n"),
            ("wrong_checkout_path", make_vendor_stderr(self.other_vendor_dir)),
            (
                "mixed_disposable_and_registry_v413",
                make_vendor_stderr(self.vendor_dir, extra_lines="   Compiling curve25519-dalek v4.1.3\n"),
            ),
            (
                "mixed_disposable_and_other_version_v420",
                make_vendor_stderr(self.vendor_dir, extra_lines="   Compiling curve25519-dalek v4.2.0\n"),
            ),
        )
        for label, stderr in cases:
            with self.subTest(case=label):
                parsed = qcb.parse_libtest_output(stdout, stderr, TEST_NAME, self.vendor_dir)
                self.assertFalse(qcb.is_single_pass_qualified(make_run_result(0), parsed))


class NegativeControlQualificationTests(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.root = Path(self._tmp.name)
        self.vendor_dir = self.root / "candidate" / qcb.VENDOR_DALEK_REL
        self.vendor_dir.mkdir(parents=True)
        self.other_vendor_dir = self.root / "original" / qcb.VENDOR_DALEK_REL
        self.other_vendor_dir.mkdir(parents=True)

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def test_accepts_pinned_answer_assertion_failure(self) -> None:
        stdout = make_fail_stdout()
        for thread_id in ("4242", None):
            with self.subTest(thread_id=thread_id):
                stderr = make_pinned_answer_panic_stderr(self.vendor_dir, thread_id=thread_id)
                parsed = qcb.parse_libtest_output(stdout, stderr, TEST_NAME, self.vendor_dir)
                self.assertEqual(parsed["named_failed_count"], 1)
                self.assertEqual(parsed["named_thread_panic_count"], 1)
                self.assertTrue(parsed["failures_section_lists_test"])
                self.assertTrue(any(PINNED_HEX in line for line in parsed["assertion_excerpt"]))
                self.assertTrue(qcb.is_negative_control_qualified(make_run_result(101), parsed))
                self.assertFalse(qcb.is_single_pass_qualified(make_run_result(101), parsed))

    def test_accepts_off_curve_decompress_and_on_curve_mismatch_failures(self) -> None:
        stdout = make_fail_stdout()
        decompress_stderr = make_off_curve_decompress_panic_stderr(self.vendor_dir)
        on_curve_stderr = (
            make_vendor_stderr(self.vendor_dir)
            + f"\nthread '{TEST_NAME}' (4242) panicked at {qcb.KAT_SOURCE_REL}:47:5:\n"
            + "assertion `left == right` failed: vartime_multiscalar_mul output must match its decompressed on-curve point\n"
            + "  left: EdwardsPoint{...}\n"
            + " right: EdwardsPoint{...}\n"
        )
        for label, stderr in (
            ("off_curve_decompress", decompress_stderr),
            ("on_curve_mismatch", on_curve_stderr),
        ):
            with self.subTest(case=label):
                parsed = qcb.parse_libtest_output(stdout, stderr, TEST_NAME, self.vendor_dir)
                self.assertTrue(qcb.is_negative_control_qualified(make_run_result(101), parsed))

    def test_rejects_wrong_named_panic_and_missing_failures_section(self) -> None:
        wrong_panic_stderr = make_pinned_answer_panic_stderr(
            self.vendor_dir,
            test_name="dalek_regression_tests::different_test",
        )
        parsed_wrong_panic = qcb.parse_libtest_output(
            make_fail_stdout(),
            wrong_panic_stderr,
            TEST_NAME,
            self.vendor_dir,
        )
        self.assertEqual(parsed_wrong_panic["named_thread_panic_count"], 0)
        self.assertFalse(
            qcb.is_negative_control_qualified(make_run_result(101), parsed_wrong_panic)
        )

        parsed_no_panic = qcb.parse_libtest_output(
            make_fail_stdout(),
            make_vendor_stderr(self.vendor_dir),
            TEST_NAME,
            self.vendor_dir,
        )
        self.assertFalse(qcb.is_negative_control_qualified(make_run_result(101), parsed_no_panic))

        parsed_no_failures = qcb.parse_libtest_output(
            make_fail_stdout(include_failures_section=False),
            make_pinned_answer_panic_stderr(self.vendor_dir),
            TEST_NAME,
            self.vendor_dir,
        )
        self.assertFalse(parsed_no_failures["failures_section_lists_test"])
        self.assertFalse(
            qcb.is_negative_control_qualified(make_run_result(101), parsed_no_failures)
        )

    def test_rejects_timeout_and_wrong_exit_codes(self) -> None:
        parsed = qcb.parse_libtest_output(
            make_fail_stdout(),
            make_pinned_answer_panic_stderr(self.vendor_dir),
            TEST_NAME,
            self.vendor_dir,
        )
        self.assertFalse(
            qcb.is_negative_control_qualified(make_run_result(101, timed_out=True), parsed)
        )
        for rc in (0, 1, 2, 102, -9, None):
            with self.subTest(returncode=rc):
                self.assertFalse(qcb.is_negative_control_qualified(make_run_result(rc), parsed))

    def test_rejects_duplicate_failure_results(self) -> None:
        stderr = make_pinned_answer_panic_stderr(self.vendor_dir)
        dup_stdout = make_fail_stdout() + make_fail_stdout()
        parsed = qcb.parse_libtest_output(dup_stdout, stderr, TEST_NAME, self.vendor_dir)
        self.assertFalse(qcb.is_negative_control_qualified(make_run_result(101), parsed))

    def test_rejects_wrong_or_absent_vendored_compilation(self) -> None:
        stdout = make_fail_stdout()
        panic_tail = (
            f"\nthread '{TEST_NAME}' (4242) panicked at {qcb.KAT_SOURCE_REL}:65:5:\n"
            f"assertion `left == right` failed: vartime_multiscalar_mul produced {'00' * 32}, expected {PINNED_HEX}\n"
        )
        cases = (
            ("absent", panic_tail),
            ("registry_v413", "   Compiling curve25519-dalek v4.1.3\n" + panic_tail),
            ("wrong_checkout_path", make_pinned_answer_panic_stderr(self.other_vendor_dir)),
            (
                "mixed_disposable_and_other_version_v420",
                make_vendor_stderr(
                    self.vendor_dir,
                    extra_lines="   Compiling curve25519-dalek v4.2.0\n",
                )
                + panic_tail,
            ),
        )
        for label, stderr in cases:
            with self.subTest(case=label):
                parsed = qcb.parse_libtest_output(stdout, stderr, TEST_NAME, self.vendor_dir)
                self.assertFalse(qcb.is_negative_control_qualified(make_run_result(101), parsed))

    def test_rejects_unrelated_panic_in_named_test(self) -> None:
        stdout = make_fail_stdout()
        unrelated_panics = (
            (
                "core_index_out_of_bounds",
                make_vendor_stderr(self.vendor_dir)
                + f"\nthread '{TEST_NAME}' (4242) panicked at library/core/src/panicking.rs:11:5:\n"
                + "index out of bounds: the len is 0 but the index is 1\n",
            ),
            (
                "setup_hex_decode_panic",
                make_vendor_stderr(self.vendor_dir)
                + f"\nthread '{TEST_NAME}' (4242) panicked at {qcb.KAT_SOURCE_REL}:6:40:\n"
                + "pinned Edwards vector must be valid hex: OddLength\n",
            ),
            (
                "direct_sum_serial_panic",
                make_vendor_stderr(self.vendor_dir)
                + f"\nthread '{TEST_NAME}' (4242) panicked at {qcb.KAT_SOURCE_REL}:34:5:\n"
                + "assertion `left == right` failed: direct Edwards point sum must match pinned expected compressed point\n",
            ),
        )
        for label, stderr in unrelated_panics:
            with self.subTest(case=label):
                parsed = qcb.parse_libtest_output(stdout, stderr, TEST_NAME, self.vendor_dir)
                self.assertEqual(parsed["named_thread_panic_count"], 1)
                self.assertFalse(
                    qcb.is_negative_control_qualified(make_run_result(101), parsed)
                )


class MutateDisposableFieldTests(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.root = Path(self._tmp.name)
        self.repo_dir = self.root / "repo"
        self.candidate_dir = self.root / "candidate"
        self.repo_field = self.repo_dir / qcb.IFMA_FIELD_REL
        self.candidate_field = self.candidate_dir / qcb.IFMA_FIELD_REL

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def test_refuses_original_checkout_path_leaving_file_untouched(self) -> None:
        content = f"header\n{qcb.PATCHED_NEGATE_LAZY_BLOCK}footer\n"
        write_text(self.repo_field, content)
        before = self.repo_field.read_bytes()
        with self.assertRaises(qcb.QualificationError):
            qcb.mutate_disposable_field_to_vulnerable(self.repo_dir, self.repo_dir)
        self.assertEqual(self.repo_field.read_bytes(), before)

    def test_refuses_symlink_to_original_field_leaving_file_untouched(self) -> None:
        content = f"header\n{qcb.PATCHED_NEGATE_LAZY_BLOCK}footer\n"
        write_text(self.repo_field, content)
        self.candidate_field.parent.mkdir(parents=True, exist_ok=True)
        os.symlink(self.repo_field, self.candidate_field)
        before = self.repo_field.read_bytes()
        with self.assertRaises(qcb.QualificationError):
            qcb.mutate_disposable_field_to_vulnerable(self.candidate_dir, self.repo_dir)
        self.assertEqual(self.repo_field.read_bytes(), before)

    def test_refuses_hardlink_to_original_field_leaving_file_untouched(self) -> None:
        content = f"header\n{qcb.PATCHED_NEGATE_LAZY_BLOCK}footer\n"
        write_text(self.repo_field, content)
        self.candidate_field.parent.mkdir(parents=True, exist_ok=True)
        os.link(self.repo_field, self.candidate_field)
        before = self.repo_field.read_bytes()
        with self.assertRaises(qcb.QualificationError):
            qcb.mutate_disposable_field_to_vulnerable(self.candidate_dir, self.repo_dir)
        self.assertEqual(self.repo_field.read_bytes(), before)

    def test_refuses_incorrect_patched_bytes_without_mutating_file(self) -> None:
        write_text(self.repo_field, f"repo\n{qcb.PATCHED_NEGATE_LAZY_BLOCK}end\n")
        bad_contents = (
            ("missing_patched_block", "pub fn other() {}\n"),
            ("already_vulnerable", f"prefix\n{qcb.VULNERABLE_NEGATE_LAZY_BLOCK}suffix\n"),
            (
                "duplicate_patched_block",
                f"{qcb.PATCHED_NEGATE_LAZY_BLOCK}\n{qcb.PATCHED_NEGATE_LAZY_BLOCK}",
            ),
            (
                "patched_block_with_noncanonical_surrounding_bytes",
                f"drifted header\n{qcb.PATCHED_NEGATE_LAZY_BLOCK}drifted footer\n",
            ),
        )
        for label, content in bad_contents:
            with self.subTest(case=label):
                write_text(self.candidate_field, content)
                before = self.candidate_field.read_bytes()
                with self.assertRaises(qcb.QualificationError):
                    qcb.mutate_disposable_field_to_vulnerable(self.candidate_dir, self.repo_dir)
                self.assertEqual(self.candidate_field.read_bytes(), before)

    def test_reverts_canonical_patched_copy_without_touching_repo_fixture(self) -> None:
        real_patched_field = REPO_ROOT / qcb.IFMA_FIELD_REL
        self.assertTrue(real_patched_field.is_file())
        canonical_patched_bytes = real_patched_field.read_bytes()
        self.repo_field.parent.mkdir(parents=True, exist_ok=True)
        self.candidate_field.parent.mkdir(parents=True, exist_ok=True)
        self.repo_field.write_bytes(canonical_patched_bytes)
        self.candidate_field.write_bytes(canonical_patched_bytes)

        original_bytes, mutated_sha = qcb.mutate_disposable_field_to_vulnerable(
            self.candidate_dir,
            self.repo_dir,
        )
        self.assertEqual(original_bytes, canonical_patched_bytes)
        self.assertEqual(mutated_sha, qcb.CANONICAL_4_1_3_FIELD_SHA256)
        self.assertEqual(self.repo_field.read_bytes(), canonical_patched_bytes)
        mutated_bytes = self.candidate_field.read_bytes()
        self.assertEqual(hashlib.sha256(mutated_bytes).hexdigest(), qcb.CANONICAL_4_1_3_FIELD_SHA256)
        mutated_text = mutated_bytes.decode("utf-8")
        self.assertEqual(mutated_text.count(qcb.VULNERABLE_NEGATE_LAZY_BLOCK), 1)
        self.assertEqual(mutated_text.count(qcb.PATCHED_NEGATE_LAZY_BLOCK), 0)


class ContractAndEnvironmentValidationTests(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.root = Path(self._tmp.name)

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def _valid_toolchain_and_hardware(self) -> tuple[dict[str, Any], dict[str, Any]]:
        toolchain = {
            "rustc_version_verbose": ["rustc 1.96.0-nightly (000000000 2026-03-16)"],
            "rustc_release": "1.96.0-nightly",
            "rustc_host": "x86_64-unknown-linux-gnu",
            "rustc_is_nightly": True,
            "cargo_version": "cargo 1.96.0-nightly",
            "env_rustup_toolchain": qcb.PINNED_TOOLCHAIN_CHANNEL,
            "active_toolchain_matches_pin": True,
            "matches_rustup_pinned_rustc": True,
            "matches_rustup_pinned_cargo": True,
        }
        hardware = {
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
        return toolchain, hardware

    def test_validate_toolchain_and_hardware_enforces_linux_x86_64_nightly_ifma(self) -> None:
        toolchain, hardware = self._valid_toolchain_and_hardware()
        qcb.validate_toolchain_and_hardware(toolchain, hardware)

        mutations = (
            ("non_linux_os", lambda t, h: h.__setitem__("system", "Darwin")),
            ("non_x86_64_machine", lambda t, h: h.__setitem__("machine", "aarch64")),
            ("stable_rustc", lambda t, h: t.__setitem__("rustc_is_nightly", False)),
            ("non_linux_triple", lambda t, h: t.__setitem__("rustc_host", "x86_64-apple-darwin")),
            ("missing_avx512ifma", lambda t, h: h["probe"].__setitem__("avx512ifma", False)),
            ("missing_avx512vl", lambda t, h: h["probe"].__setitem__("avx512vl", False)),
        )
        for label, mutate in mutations:
            with self.subTest(case=label):
                t, h = self._valid_toolchain_and_hardware()
                mutate(t, h)
                with self.assertRaises(qcb.QualificationError):
                    qcb.validate_toolchain_and_hardware(t, h)

    def _write_contract_repo(self, repo: Path) -> None:
        write_text(
            repo / "rust-toolchain.toml",
            f'[toolchain]\nchannel = "{qcb.DEFAULT_TOOLCHAIN_CHANNEL}"\n',
        )
        write_text(
            repo / "Cargo.toml",
            f'[patch.crates-io]\ncurve25519-dalek = {{ path = "{qcb.VENDOR_DALEK_REL}" }}\n',
        )
        write_text(
            repo / "Cargo.lock",
            'version = 4\n\n[[package]]\nname = "curve25519-dalek"\nversion = "4.1.3"\n',
        )
        write_text(
            repo / qcb.IFMA_FIELD_REL,
            f"prefix\n{qcb.PATCHED_NEGATE_LAZY_BLOCK}suffix\n",
        )
        short_fn = TEST_NAME.rsplit("::", 1)[-1]
        assertion_markers = "\n".join(
            f'    let _ = "{marker}";' for marker in qcb.KAT_ARITHMETIC_ASSERTION_MARKERS
        )
        write_text(
            repo / qcb.KAT_SOURCE_REL,
            f'#[test]\nfn {short_fn}() {{\n    let _ = "{PINNED_HEX}";\n{assertion_markers}\n}}\n',
        )

    def test_verify_candidate_repo_contracts_accepts_valid_and_rejects_drift(self) -> None:
        if qcb.tomllib is None:
            self.skipTest("Python 3.11+ tomllib required")

        repo = self.root / "contract-repo"
        self._write_contract_repo(repo)
        result = qcb.verify_candidate_repo_contracts(repo)
        self.assertTrue(result["cargo_lock_dalek_vendored_without_registry_source"])
        self.assertTrue(result["kat_contains_expected_pinned_answer_hex"])

        drift_cases = (
            (
                "registry_source_in_lock",
                "Cargo.lock",
                'version = 4\n\n[[package]]\nname = "curve25519-dalek"\nversion = "4.1.3"\nsource = "registry+https://github.com/rust-lang/crates.io-index"\n',
            ),
            (
                "wrong_patch_path",
                "Cargo.toml",
                '[patch.crates-io]\ncurve25519-dalek = { path = "vendor/wrong" }\n',
            ),
            (
                "vulnerable_ifma_field",
                qcb.IFMA_FIELD_REL,
                f"prefix\n{qcb.VULNERABLE_NEGATE_LAZY_BLOCK}suffix\n",
            ),
            (
                "missing_pinned_answer_hex",
                qcb.KAT_SOURCE_REL,
                f"#[test]\nfn {TEST_NAME.rsplit('::', 1)[-1]}() {{}}\n",
            ),
        )
        for label, rel, content in drift_cases:
            with self.subTest(case=label):
                drifted = self.root / f"drift-{label}"
                self._write_contract_repo(drifted)
                write_text(drifted / rel, content)
                with self.assertRaises(qcb.QualificationError):
                    qcb.verify_candidate_repo_contracts(drifted)

    def test_paths_overlap_and_create_exclusive_dir_reject_reuse(self) -> None:
        parent = self.root / "outer"
        child = parent / "inner"
        sibling = self.root / "other"
        parent.mkdir()
        child.mkdir()
        sibling.mkdir()
        self.assertTrue(qcb.paths_overlap(parent, parent))
        self.assertTrue(qcb.paths_overlap(parent, child))
        self.assertTrue(qcb.paths_overlap(child, parent))
        self.assertFalse(qcb.paths_overlap(parent, sibling))

        exclusive = qcb.create_exclusive_dir(self.root / "fresh-out", "output", 0o755)
        self.assertTrue(exclusive.is_dir())
        with self.assertRaises(qcb.QualificationError):
            qcb.create_exclusive_dir(self.root / "fresh-out", "output", 0o755)

        link_path = self.root / "symlink-out"
        os.symlink(sibling, link_path)
        with self.assertRaises(qcb.QualificationError):
            qcb.create_exclusive_dir(link_path, "output", 0o755)


if __name__ == "__main__":
    unittest.main()
