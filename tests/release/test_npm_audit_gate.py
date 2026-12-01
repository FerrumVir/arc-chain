from contextlib import redirect_stderr, redirect_stdout
from datetime import datetime, timezone
import importlib.util
import io
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch


ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts/release/npm-audit-gate.py"
FIXTURES = Path(__file__).parent / "fixtures/npm-audit"
SPEC = importlib.util.spec_from_file_location("npm_audit_gate", SCRIPT)
GATE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(GATE)
ACCEPTED = "GHSA-fc5q-39xc-vjpf"
OTHER = "GHSA-2345-6789-cfgh"
AUDIT_SCRIPT = ROOT / "scripts/release/audit-npm-lockfiles.sh"
RELEASE_WORKFLOW = ROOT / ".github/workflows/release.yml"
PREFLIGHT_WORKFLOW = ROOT / ".github/workflows/release-signing-preflight.yml"
SHARED_AUDIT_COMMAND = "bash scripts/release/audit-npm-lockfiles.sh"
PINNED_CHECKOUT_ACTION = "actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1"
PINNED_SETUP_NODE_ACTION = "actions/setup-node@820762786026740c76f36085b0efc47a31fe5020"
EXPECTED_POLICY_INVOCATIONS = [
    ["-I", "-B", "scripts/release/npm-audit-gate.py", "--package", "dashboard", "--level", "low", "--lock-only"],
    ["-I", "-B", "scripts/release/npm-audit-gate.py", "--package", "desktop", "--level", "low", "--lock-only"],
    ["-I", "-B", "scripts/release/npm-audit-gate.py", "--package", "sdk", "--level", "low", "--lock-only"],
    ["-I", "-B", "scripts/release/npm-audit-gate.py", "--package", "sdk/typescript", "--level", "low", "--lock-only"],
    ["-I", "-B", "scripts/release/npm-audit-gate.py", "--package", "sdks/typescript", "--level", "low", "--omit-dev", "--lock-only"],
    ["-I", "-B", "scripts/release/npm-audit-gate.py", "--package", "sdks/typescript", "--level", "high", "--lock-only"],
]


def extract_workflow_job_lines(workflow_text, job_name):
    lines = workflow_text.splitlines()
    jobs_index = None
    for index, line in enumerate(lines):
        if line == "jobs:":
            jobs_index = index
            break
    if jobs_index is None:
        raise AssertionError("workflow lacks top-level jobs section")
    start = None
    end = len(lines)
    for index in range(jobs_index + 1, len(lines)):
        line = lines[index]
        if line and not line[0].isspace():
            if start is not None:
                end = index
            break
        match = re.fullmatch(r"  ([A-Za-z0-9_-]+):\s*", line)
        if match:
            if start is not None:
                end = index
                break
            if match.group(1) == job_name:
                start = index
    if start is None:
        raise AssertionError(f"workflow job not found: {job_name}")
    return lines[start:end]


def parse_job_needs(job_lines):
    needs = []
    in_needs_list = False
    for line in job_lines[1:]:
        if re.fullmatch(r"    steps:\s*", line):
            break
        inline_list = re.fullmatch(r"    needs:\s*\[([^\]]+)\]\s*", line)
        if inline_list:
            needs.extend(item.strip() for item in inline_list.group(1).split(",") if item.strip())
            in_needs_list = False
            continue
        inline_single = re.fullmatch(r"    needs:\s*([A-Za-z0-9_-]+)\s*", line)
        if inline_single:
            needs.append(inline_single.group(1))
            in_needs_list = False
            continue
        if re.fullmatch(r"    needs:\s*", line):
            in_needs_list = True
            continue
        if in_needs_list:
            item = re.fullmatch(r"      -\s+([A-Za-z0-9_-]+)\s*", line)
            if item:
                needs.append(item.group(1))
            elif line.strip():
                in_needs_list = False
    return needs


def parse_step_with(step_lines):
    mapping = {}
    in_with = False
    for line in step_lines:
        if re.fullmatch(r"        with:\s*", line):
            in_with = True
            continue
        if not in_with:
            continue
        if not line.strip():
            continue
        indent = len(line) - len(line.lstrip(" "))
        if indent <= 8:
            break
        if indent == 10:
            match = re.fullmatch(r"          ([A-Za-z0-9_-]+):\s*(.*)", line)
            if match:
                mapping[match.group(1)] = match.group(2).strip()
    return mapping


def parse_step_run(step_lines):
    for index, line in enumerate(step_lines):
        match = re.fullmatch(r"      (?:- |  )run:\s*(.*)", line)
        if not match:
            continue
        value = match.group(1).strip()
        if re.fullmatch(r"[|>][+-]?", value):
            body = []
            for body_line in step_lines[index + 1 :]:
                if body_line.strip() and (len(body_line) - len(body_line.lstrip(" "))) <= 8:
                    break
                body.append(body_line)
            return "\n".join(item.strip() for item in body).strip()
        return value
    return ""


def parse_job_steps(job_lines):
    steps_index = None
    for index, line in enumerate(job_lines):
        if re.fullmatch(r"    steps:\s*", line):
            steps_index = index
            break
    if steps_index is None:
        raise AssertionError("workflow job lacks steps section")
    step_lines_list = job_lines[steps_index + 1 :]
    starts = [index for index, line in enumerate(step_lines_list) if line.startswith("      - ")]
    steps = []
    for position, start in enumerate(starts):
        end = starts[position + 1] if position + 1 < len(starts) else len(step_lines_list)
        chunk = step_lines_list[start:end]
        name = ""
        uses = ""
        shell = ""
        working_directory = ""
        for line in chunk:
            if not name:
                match = re.fullmatch(r"      (?:- |  )name:\s*(.+)", line)
                if match:
                    name = match.group(1).strip()
            if not uses:
                match = re.fullmatch(r"      (?:- |  )uses:\s*(\S+)\s*", line)
                if match:
                    uses = match.group(1).strip()
            if not shell:
                match = re.fullmatch(r"      (?:- |  )shell:\s*(.+)", line)
                if match:
                    shell = match.group(1).strip()
            if not working_directory:
                match = re.fullmatch(r"      (?:- |  )working-directory:\s*(.+)", line)
                if match:
                    working_directory = match.group(1).strip()
        steps.append(
            {
                "name": name,
                "uses": uses,
                "with": parse_step_with(chunk),
                "shell": shell,
                "working_directory": working_directory,
                "run": parse_step_run(chunk),
                "raw": "\n".join(chunk),
            }
        )
    return steps


class AuditGateTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name).resolve()
        self.package = self.root / "package with spaces"
        self.package.mkdir()
        for name in ("package.json", "package-lock.json"):
            (self.package / name).write_text("{}")
        self.policy = json.loads((ROOT / "npm-audit-exceptions.json").read_text())
        self.policy_path = self.root / "npm-audit-exceptions.json"
        self.write_policy()

    def write_policy(self):
        self.policy_path.write_text(json.dumps(self.policy))

    def run_gate(self, fixture="excepted", *, report=None, raw=None,
                 code=None, flags=(), error=None):
        if raw is None:
            raw = json.dumps(report) if report is not None else (FIXTURES / (fixture + ".json")).read_text()
        if code is None:
            parsed = json.loads(raw)
            level = flags[flags.index("--level") + 1] if "--level" in flags else "low"
            code = int(any(GATE.LEVELS[f["severity"]] >= GATE.LEVELS[level]
                           for f in parsed["vulnerabilities"].values()))
        stdout, stderr = io.StringIO(), io.StringIO()
        with patch.object(GATE, "ROOT", self.root), \
                patch.object(GATE, "datetime") as clock, \
                patch.object(GATE.shutil, "which", return_value="/mock/npm"), \
                patch.object(GATE.subprocess, "run") as npm, \
                redirect_stdout(stdout), redirect_stderr(stderr):
            clock.now.return_value = datetime(2026, 11, 18, tzinfo=timezone.utc)
            npm.return_value = subprocess.CompletedProcess([], code, raw, "")
            npm.side_effect = error
            result = GATE.main(["--package", str(self.package), "--level", "low", *flags])
        output = stdout.getvalue() + stderr.getvalue()
        self.assertEqual(output.count("npm-audit-gate package="), 1, output)
        return result, output, npm

    def report(self, name="excepted"):
        return json.loads((FIXTURES / (name + ".json")).read_text())

    def test_clean_warns_unused_exception(self):
        code, output, _ = self.run_gate("clean")
        self.assertEqual(code, 0, output)
        self.assertIn("findings=0 excepted=0 blocking=0 exceptions_used=none", output)
        self.assertIn("WARNING", output)

    def test_only_exact_advisory_passes_and_lists_exception(self):
        code, output, _ = self.run_gate()
        self.assertEqual(code, 0, output)
        self.assertIn("findings=1 excepted=1 blocking=0 exceptions_used=" + ACCEPTED, output)

    def test_mixed_advisories_block_other_and_print_path(self):
        code, output, _ = self.run_gate("mixed")
        self.assertEqual(code, 1, output)
        self.assertIn("BLOCK advisory=" + OTHER + " package=other path=node_modules/other", output)
        self.assertNotIn("BLOCK advisory=" + ACCEPTED, output)
        self.assertIn("findings=2 excepted=1 blocking=1", output)

    def test_dependent_with_only_excepted_cause_passes(self):
        code, output, _ = self.run_gate("dependent")
        self.assertEqual(code, 0, output)
        self.assertIn("findings=2 excepted=2 blocking=0", output)

    def test_dependent_with_two_causes_blocks(self):
        code, output, _ = self.run_gate("dependent-mixed")
        self.assertEqual(code, 1, output)
        self.assertIn("findings=3 excepted=1 blocking=2", output)
        self.assertIn("finding=vite finding_paths=node_modules/vite", output)

    def test_other_advisory_on_same_package_still_blocks(self):
        report = self.report()
        other = dict(report["vulnerabilities"]["picomatch"]["via"][0])
        other["url"] = "https://github.com/advisories/" + OTHER
        report["vulnerabilities"]["picomatch"]["via"].append(other)
        code, output, _ = self.run_gate(report=report)
        self.assertEqual(code, 1, output)
        self.assertIn("BLOCK advisory=" + OTHER + " package=picomatch", output)

    def test_real_reports_resolve_every_dependent(self):
        for name, count in [("desktop", 5), ("compatibility-sdk", 35)]:
            with self.subTest(name=name):
                code, output, _ = self.run_gate(name)
                self.assertEqual(code, 0, output)
                self.assertIn(f"findings={count} excepted={count} blocking=0", output)

    def test_expired_exception_fails_even_for_clean_report(self):
        self.policy["exceptions"][0].update(added="2026-11-01", expires="2026-11-17")
        self.write_policy()
        code, output, npm = self.run_gate("clean")
        self.assertEqual(code, 2, output)
        self.assertIn("expired exception", output)
        npm.assert_not_called()

    def test_expiry_day_is_inclusive(self):
        self.policy["exceptions"][0]["expires"] = "2026-11-18"
        self.write_policy()
        code, output, _ = self.run_gate()
        self.assertEqual(code, 0, output)

    def test_malformed_report_fails(self):
        code, output, _ = self.run_gate("malformed", code=1)
        self.assertEqual(code, 2, output)

    def test_malformed_exception_file_fails(self):
        self.policy_path.write_text('{"exceptions":')
        code, output, npm = self.run_gate()
        self.assertEqual(code, 2, output)
        npm.assert_not_called()

    def test_wrong_exception_package_does_not_cover(self):
        self.policy["exceptions"][0]["package"] = "vite"
        self.write_policy()
        code, output, _ = self.run_gate()
        self.assertEqual(code, 1, output)
        self.assertIn("blocking=1 exceptions_used=none", output)
        self.assertIn("WARNING", output)

    def test_flags_cwd_and_timeout_forwarded(self):
        code, output, npm = self.run_gate(flags=("--omit-dev", "--lock-only", "--level", "high"))
        self.assertEqual(code, 0, output)
        args, kwargs = npm.call_args
        self.assertEqual(args[0], ["/mock/npm", "audit", "--json", "--audit-level=high",
                                   "--omit=dev", "--package-lock-only"])
        self.assertEqual(kwargs["cwd"], self.package)
        self.assertEqual(kwargs["timeout"], 120)
        self.assertNotIn("shell", kwargs)
        self.assertIn("level=high omit_dev=1", output)

    def test_thresholds(self):
        for level, expected in [("low", 1), ("moderate", 1), ("high", 1), ("critical", 0)]:
            with self.subTest(level=level):
                code, output, _ = self.run_gate("mixed", flags=("--level", level))
                self.assertEqual(code, expected, output)

    def test_execution_errors_are_not_a_pass(self):
        for error in (OSError("not found"), subprocess.TimeoutExpired("npm", 120)):
            with self.subTest(error=error):
                code, output, _ = self.run_gate(error=error)
                self.assertEqual(code, 2, output)
        for fixture, npm_code in [("clean", 1), ("excepted", 0), ("clean", 2)]:
            code, output, _ = self.run_gate(fixture, code=npm_code)
            self.assertEqual(code, 2, output)

    def test_invalid_policy_schema_dates_and_duplicates(self):
        original = json.loads(json.dumps(self.policy))
        for field, value in [("owner", ""), ("expires", "2026-02-30"),
                             ("added", "2026-11-19"), ("expires", "20261217"),
                             ("advisory", ACCEPTED + "-extra"), ("reason", None)]:
            with self.subTest(field=field, value=value):
                self.policy = json.loads(json.dumps(original))
                self.policy["exceptions"][0][field] = value
                self.write_policy()
                code, output, _ = self.run_gate()
                self.assertEqual(code, 2, output)
        self.policy = original
        self.policy["exceptions"].append(dict(self.policy["exceptions"][0]))
        self.write_policy()
        code, output, _ = self.run_gate()
        self.assertEqual(code, 2, output)

    def test_unknown_schema_and_contradictory_metadata_fail(self):
        reports = [{}, {"error": {"code": "ENOAUDIT"}}]
        for mutate in (
            lambda r: r.update(auditReportVersion=3),
            lambda r: r["metadata"]["vulnerabilities"].update(total=0),
            lambda r: r["metadata"]["vulnerabilities"].update(high=0),
            lambda r: r["metadata"].pop("dependencies"),
            lambda r: r["vulnerabilities"]["picomatch"].update(nodes=[]),
            lambda r: r["vulnerabilities"]["picomatch"].update(via=[]),
            lambda r: r["vulnerabilities"]["picomatch"].update(via=["missing"]),
            lambda r: r["vulnerabilities"]["picomatch"].update(severity="unknown"),
            lambda r: r["vulnerabilities"]["picomatch"]["via"][0].update(url="https://example.com/" + ACCEPTED),
            lambda r: r["vulnerabilities"]["picomatch"]["via"][0].update(dependency="other"),
        ):
            report = self.report()
            mutate(report)
            reports.append(report)
        for report in reports:
            with self.subTest(report=report):
                code, output, _ = self.run_gate(report=report, code=1)
                self.assertEqual(code, 2, output)

    def test_cycles_require_reachable_root_for_every_member(self):
        report = self.report("dependent")
        report["vulnerabilities"]["picomatch"]["via"].append("vite")
        code, output, _ = self.run_gate(report=report)
        self.assertEqual(code, 0, output)
        report["vulnerabilities"]["picomatch"]["via"] = ["vite"]
        code, output, _ = self.run_gate(report=report)
        self.assertEqual(code, 2, output)
        self.assertIn("no root advisory reachable", output)

    def test_duplicate_keys_and_non_json_constants_fail(self):
        for raw in ('{"vulnerabilities":{},"vulnerabilities":{}}', '{"x":NaN}'):
            code, output, _ = self.run_gate(raw=raw, code=1)
            self.assertEqual(code, 2, output)

    def test_missing_policy_and_lock_fail(self):
        self.policy_path.rename(self.root / "saved.json")
        code, output, _ = self.run_gate()
        self.assertEqual(code, 2, output)
        self.write_policy()
        (self.package / "package-lock.json").rename(self.package / "saved-lock.json")
        code, output, _ = self.run_gate()
        self.assertEqual(code, 2, output)

    def test_cli_usage_failure_has_one_summary(self):
        result = subprocess.run([sys.executable, "-I", "-B", str(SCRIPT), "--unknown"],
                                text=True, capture_output=True, check=False)
        self.assertEqual(result.returncode, 2, result.stdout + result.stderr)
        self.assertEqual(result.stdout.count("npm-audit-gate package="), 1)
        self.assertEqual(GATE.ROOT, ROOT)

    @unittest.skipIf(sys.platform == "win32", "POSIX fake npm executable")
    def test_cli_uses_script_policy_root_and_package_cwd(self):
        script = self.root / "scripts/release/npm-audit-gate.py"
        script.parent.mkdir(parents=True)
        shutil.copyfile(SCRIPT, script)
        today = datetime.now(timezone.utc).date().isoformat()
        self.policy["exceptions"][0].update(added=today, expires=today)
        self.write_policy()
        binary_dir = self.root / "bin"
        binary_dir.mkdir()
        npm = binary_dir / "npm"
        npm.write_text(
            "#!/usr/bin/env python3\n"
            "import json, os, sys\n"
            "from pathlib import Path\n"
            "Path(os.environ['AUDIT_CAPTURE']).write_text(json.dumps([sys.argv[1:], os.getcwd()]))\n"
            "print(Path(os.environ['AUDIT_FIXTURE']).read_text())\n"
            "sys.exit(1)\n")
        npm.chmod(0o755)
        unrelated = self.root / "unrelated"
        unrelated.mkdir()
        (unrelated / "npm-audit-exceptions.json").write_text("invalid")
        capture = self.root / "capture.json"
        result = subprocess.run(
            [sys.executable, "-I", "-B", str(script), "--package", "../package with spaces",
             "--level", "high", "--omit-dev", "--lock-only"], cwd=unrelated,
            env={**os.environ, "PATH": str(binary_dir) + os.pathsep + os.environ["PATH"],
                 "AUDIT_CAPTURE": str(capture), "AUDIT_FIXTURE": str(FIXTURES / "excepted.json")},
            text=True, capture_output=True, check=False)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("exceptions_used=" + ACCEPTED, result.stdout)
        argv, cwd = json.loads(capture.read_text())
        self.assertEqual(argv, ["audit", "--json", "--audit-level=high", "--omit=dev", "--package-lock-only"])
        self.assertEqual(Path(cwd).resolve(), self.package.resolve())


@unittest.skipIf(sys.platform == "win32", "POSIX bash audit script")
class SharedLockfileAuditScriptTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.work = Path(self.temp.name).resolve()
        self.bin_dir = self.work / "bin"
        self.bin_dir.mkdir()
        self.record_path = self.work / "invocations.jsonl"
        self.control_path = self.work / "control.json"
        self.driver_path = self.work / "fake_python3_driver.py"
        self.driver_path.write_text(
            "import json, os, sys\n"
            "from pathlib import Path\n"
            "record_path = Path(os.environ['ARC_AUDIT_RECORD'])\n"
            "control = json.loads(Path(os.environ['ARC_AUDIT_CONTROL']).read_text(encoding='utf-8'))\n"
            "existing = record_path.read_text(encoding='utf-8').splitlines() if record_path.exists() else []\n"
            "call_index = len(existing)\n"
            "entry = {'argv': sys.argv[1:], 'cwd': str(Path.cwd().resolve())}\n"
            "with record_path.open('a', encoding='utf-8') as handle:\n"
            "    handle.write(json.dumps(entry) + '\\n')\n"
            "exit_code = int(control.get('fail_at', {}).get(str(call_index), 0))\n"
            "if exit_code != 0:\n"
            "    sys.stderr.write(f'simulated audit failure at call {call_index} exit {exit_code}\\n')\n"
            "sys.exit(exit_code)\n",
            encoding="utf-8",
        )
        self.fake_python = self.bin_dir / "python3"
        self.fake_python.write_text(
            "#!/bin/sh\n"
            'exec "$ARC_AUDIT_REAL_PYTHON" -I -B "$ARC_AUDIT_DRIVER" "$@"\n',
            encoding="utf-8",
        )
        self.fake_python.chmod(0o755)

    def run_shared_script(self, *, script_path=AUDIT_SCRIPT, fail_at=None, cwd=None, extra_args=()):
        if self.record_path.exists():
            self.record_path.unlink()
        self.control_path.write_text(
            json.dumps({"fail_at": fail_at or {}}),
            encoding="utf-8",
        )
        env = {
            **os.environ,
            "PATH": str(self.bin_dir) + os.pathsep + os.environ["PATH"],
            "ARC_AUDIT_REAL_PYTHON": sys.executable,
            "ARC_AUDIT_DRIVER": str(self.driver_path),
            "ARC_AUDIT_RECORD": str(self.record_path),
            "ARC_AUDIT_CONTROL": str(self.control_path),
        }
        result = subprocess.run(
            ["bash", str(script_path), *extra_args],
            cwd=cwd or ROOT,
            env=env,
            text=True,
            capture_output=True,
            check=False,
            timeout=30,
        )
        records = (
            [json.loads(line) for line in self.record_path.read_text(encoding="utf-8").splitlines()]
            if self.record_path.exists()
            else []
        )
        return result, records

    def test_shared_script_enforces_exact_five_package_policy_from_any_cwd(self):
        unrelated = self.work / "unrelated"
        unrelated.mkdir()
        result, records = self.run_shared_script(cwd=unrelated)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual([entry["argv"] for entry in records], EXPECTED_POLICY_INVOCATIONS)
        self.assertEqual({entry["cwd"] for entry in records}, {str(ROOT.resolve())})

    def test_shared_script_propagates_failure_and_stops_on_first_error(self):
        for index in range(len(EXPECTED_POLICY_INVOCATIONS)):
            for exit_code in (1, 2):
                with self.subTest(call_index=index, exit_code=exit_code):
                    result, records = self.run_shared_script(fail_at={str(index): exit_code})
                    self.assertEqual(result.returncode, exit_code, result.stdout + result.stderr)
                    self.assertEqual(
                        [entry["argv"] for entry in records],
                        EXPECTED_POLICY_INVOCATIONS[: index + 1],
                    )

    def test_shared_script_rejects_extra_args_and_missing_gate_script(self):
        result, records = self.run_shared_script(extra_args=("--unexpected",))
        self.assertEqual(result.returncode, 2, result.stdout + result.stderr)
        self.assertEqual(records, [])

        isolated_script = self.work / "isolated/scripts/release/audit-npm-lockfiles.sh"
        isolated_script.parent.mkdir(parents=True)
        shutil.copyfile(AUDIT_SCRIPT, isolated_script)
        result, records = self.run_shared_script(script_path=isolated_script, cwd=self.work)
        self.assertEqual(result.returncode, 2, result.stdout + result.stderr)
        self.assertEqual(records, [])


class WorkflowLockfileAuditContractTests(unittest.TestCase):
    def assert_job_invokes_shared_audit(
        self,
        workflow_text,
        job_name,
        *,
        expected_checkout_ref,
        required_pre_step_name=None,
        required_post_step_names=(),
        forbid_secrets=False,
        forbid_npm_install=False,
    ):
        job_lines = extract_workflow_job_lines(workflow_text, job_name)
        job_text = "\n".join(job_lines)
        steps_start = next(
            index for index, line in enumerate(job_lines) if re.fullmatch(r"    steps:\s*", line)
        )
        job_header = "\n".join(job_lines[:steps_start])
        self.assertNotIn("working-directory:", job_header)
        self.assertNotRegex(job_text, r"(?m)^    (?:if|continue-on-error):")
        if forbid_secrets:
            self.assertNotIn("secrets.", job_text)
            self.assertNotIn("environment:", job_text)

        steps = parse_job_steps(job_lines)
        if forbid_npm_install:
            for step in steps:
                self.assertIsNone(re.search(r"\bnpm\s+(?:ci|install)\b", step["run"]))

        checkout_indices = [
            index
            for index, step in enumerate(steps)
            if step["uses"] == PINNED_CHECKOUT_ACTION
        ]
        self.assertEqual(len(checkout_indices), 1, job_name)
        checkout_idx = checkout_indices[0]
        checkout_with = steps[checkout_idx]["with"]
        self.assertEqual(checkout_with.get("ref"), expected_checkout_ref)
        self.assertEqual(checkout_with.get("persist-credentials"), "false")

        node_indices = [
            index
            for index, step in enumerate(steps)
            if step["uses"] == PINNED_SETUP_NODE_ACTION
        ]
        self.assertEqual(len(node_indices), 1, job_name)
        node_idx = node_indices[0]
        self.assertEqual(steps[node_idx]["with"].get("node-version"), "24")

        audit_indices = [
            index
            for index, step in enumerate(steps)
            if "audit-npm-lockfiles.sh" in step["run"]
        ]
        self.assertEqual(len(audit_indices), 1, job_name)
        audit_idx = audit_indices[0]
        audit_step = steps[audit_idx]
        self.assertEqual(audit_step["run"], SHARED_AUDIT_COMMAND)
        self.assertEqual(audit_step["shell"], "bash")
        self.assertEqual(audit_step["working_directory"], "")
        self.assertLess(checkout_idx, node_idx)
        self.assertLess(node_idx, audit_idx)
        required_indices = [checkout_idx, node_idx, audit_idx]

        if required_pre_step_name is not None:
            pre_indices = [
                index for index, step in enumerate(steps) if step["name"] == required_pre_step_name
            ]
            self.assertEqual(len(pre_indices), 1, required_pre_step_name)
            pre_idx = pre_indices[0]
            self.assertIn("git rev-parse HEAD", steps[pre_idx]["run"])
            self.assertIn("refs/remotes/origin/main", steps[pre_idx]["run"])
            self.assertLess(checkout_idx, pre_idx)
            self.assertLess(pre_idx, node_idx)
            required_indices.append(pre_idx)

        for index in required_indices:
            self.assertNotRegex(
                steps[index]["raw"], r"(?m)^      (?:- |  )(?:if|continue-on-error):"
            )

        for post_name in required_post_step_names:
            post_indices = [
                index for index, step in enumerate(steps) if step["name"] == post_name
            ]
            self.assertEqual(len(post_indices), 1, post_name)
            self.assertLess(audit_idx, post_indices[0])

        return job_lines, steps, audit_idx

    def test_audit_contract_rejects_skipped_or_nonblocking_jobs_and_steps(self):
        for workflow, job, ref, pre_step in (
            (RELEASE_WORKFLOW, "release-quality", "${{ needs.validate.outputs.sha }}", None),
            (
                PREFLIGHT_WORKFLOW,
                "validate",
                "${{ github.sha }}",
                "Resolve one immutable candidate for the entire matrix",
            ),
            (
                PREFLIGHT_WORKFLOW,
                "seal",
                "${{ needs.validate.outputs.sha }}",
                "Refuse mixed-commit or stale preflight evidence",
            ),
        ):
            original = workflow.read_text(encoding="utf-8")
            block = "\n".join(extract_workflow_job_lines(original, job))
            _, steps, audit_idx = self.assert_job_invokes_shared_audit(
                original, job, expected_checkout_ref=ref, required_pre_step_name=pre_step
            )
            required_steps = [
                step
                for index, step in enumerate(steps)
                if index == audit_idx
                or step["uses"] in (PINNED_CHECKOUT_ACTION, PINNED_SETUP_NODE_ACTION)
                or (pre_step is not None and step["name"] == pre_step)
            ]
            for field in ("if: false", "continue-on-error: true"):
                mutations = [
                    ("job-before-steps", block.replace(f"  {job}:\n", f"  {job}:\n    {field}\n", 1)),
                    ("job-after-steps", block + f"\n    {field}\n"),
                ]
                for step in required_steps:
                    raw = step["raw"]
                    first_line, separator, rest = raw.partition("\n")
                    self.assertTrue(first_line.startswith("      - "))
                    for position, changed_step in (
                        ("first", f"      - {field}\n        {first_line[8:]}" + separator + rest),
                        ("after-first", first_line + f"\n        {field}" + separator + rest),
                    ):
                        mutations.append(
                            (f"{step['name'] or step['uses']}:{position}", block.replace(raw, changed_step, 1))
                        )
                for scope, changed in mutations:
                    with self.subTest(workflow=workflow.name, job=job, field=field, scope=scope):
                        self.assertNotEqual(changed, block)
                        with self.assertRaises(AssertionError):
                            self.assert_job_invokes_shared_audit(
                                original.replace(block, changed, 1),
                                job,
                                expected_checkout_ref=ref,
                                required_pre_step_name=pre_step,
                            )

    def test_release_quality_invokes_shared_script_without_inline_copy(self):
        release_text = RELEASE_WORKFLOW.read_text(encoding="utf-8")
        self.assertTrue(AUDIT_SCRIPT.is_file())
        self.assertNotIn("npm-audit-gate.py", release_text)
        _, steps, audit_idx = self.assert_job_invokes_shared_audit(
            release_text,
            "release-quality",
            expected_checkout_ref="${{ needs.validate.outputs.sha }}",
        )
        gate_indices = [
            index
            for index, step in enumerate(steps)
            if "./scripts/ci_check.sh --full" in step["run"]
        ]
        self.assertEqual(len(gate_indices), 1)
        self.assertLess(audit_idx, gate_indices[0])

    def test_preflight_validate_and_seal_invoke_shared_script_under_candidate(self):
        preflight_text = PREFLIGHT_WORKFLOW.read_text(encoding="utf-8")
        self.assertNotIn("npm-audit-gate.py", preflight_text)

        self.assert_job_invokes_shared_audit(
            preflight_text,
            "validate",
            expected_checkout_ref="${{ github.sha }}",
            required_pre_step_name="Resolve one immutable candidate for the entire matrix",
            forbid_secrets=True,
            forbid_npm_install=True,
        )

        seal_lines, _, _ = self.assert_job_invokes_shared_audit(
            preflight_text,
            "seal",
            expected_checkout_ref="${{ needs.validate.outputs.sha }}",
            required_pre_step_name="Refuse mixed-commit or stale preflight evidence",
            required_post_step_names=(
                "Seal all nine immutable artifact IDs and digests",
                "Reconfirm protected main after sealing artifact IDs",
            ),
            forbid_secrets=True,
            forbid_npm_install=True,
        )

        for downstream_job in (
            "backup-readiness",
            "manifest-key",
            "updater-key",
            "headless-runtime",
            "desktop-unsigned",
            "desktop-signer-handoff",
            "desktop-bundle",
            "seal",
        ):
            needs = parse_job_needs(extract_workflow_job_lines(preflight_text, downstream_job))
            self.assertIn("validate", needs, downstream_job)

        self.assertEqual(
            parse_job_needs(seal_lines),
            [
                "validate",
                "backup-readiness",
                "manifest-key",
                "updater-key",
                "headless-runtime",
                "desktop-bundle",
            ],
        )


if __name__ == "__main__":
    unittest.main(verbosity=2)
