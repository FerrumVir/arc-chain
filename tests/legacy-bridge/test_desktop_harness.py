import http.client
import importlib.util
import io
import ipaddress
import json
import os
from pathlib import Path
import re
import socket
import subprocess
import tempfile
import unittest
from unittest.mock import patch
import urllib.error
from urllib.parse import urlparse
import urllib.request


HERE = Path(__file__).resolve().parent
REPO_ROOT = HERE.parent.parent


def load_module(name: str, filename: str):
    spec = importlib.util.spec_from_file_location(name, HERE / filename)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


HARNESS = load_module("desktop_v07_harness", "desktop_v07_harness.py")
METADATA = load_module("fetch_release_metadata", "fetch_release_metadata.py")
READINESS = load_module("worker_startup_readiness", "worker_startup_readiness.py")


class FakeHttpResponse:
    def __init__(self, code, raw):
        self.code = code
        self._buffer = io.BytesIO(raw)

    def read(self, size=-1):
        return self._buffer.read(size)

    def __enter__(self):
        return self

    def __exit__(self, *_exc):
        return False


class FakeOpener:
    def __init__(self, responses):
        self._responses = list(responses)
        self.calls = []

    def open(self, url, timeout=None):
        self.calls.append((url, timeout))
        item = self._responses.pop(0)
        if isinstance(item, BaseException):
            raise item
        return item


class FakeClock:
    def __init__(self, step=0.25):
        self.now = 100.0
        self.step = step
        self.sleeps = []

    def monotonic(self):
        current = self.now
        self.now += self.step
        return current

    def sleep(self, duration):
        self.sleeps.append(duration)
        self.now += duration


class WorkerStartupReadinessTests(unittest.TestCase):
    model_id = "ab" * 32
    profile = "INT8 integer (per-row, cross-platform deterministic)"

    def snapshot(self, ready):
        return {
            "schema": "arc.inference.readiness.v1",
            "safe_to_dispatch": ready,
            "local_model_ready": ready,
            "community_dispatch_ready": False,
            "sharded_pipeline_ready": False,
            "live_community_workers": 0,
            "model_id": "0x" + self.model_id,
            "required_community_execution_profile": self.profile,
            "mutation_free_observation": True,
        }

    def loading_503_snapshot(self):
        return {
            "schema": "arc.inference.readiness.v1",
            "safe_to_dispatch": False,
            "local_model_ready": False,
            "community_dispatch_ready": False,
            "sharded_pipeline_ready": False,
            "live_community_workers": 0,
            "model_id": None,
            "required_community_execution_profile": self.profile,
            "mutation_free_observation": True,
        }

    def http_error(self, code, raw):
        return urllib.error.HTTPError(
            READINESS.READINESS_URL,
            code,
            f"HTTP {code}",
            {},
            io.BytesIO(raw),
        )

    def test_liveness_cannot_satisfy_model_readiness(self):
        self.assertEqual(
            READINESS.classify_readiness(503, self.loading_503_snapshot(), self.model_id, self.profile),
            "loading",
        )
        self.assertEqual(
            READINESS.classify_readiness(200, self.snapshot(False), self.model_id, self.profile),
            "loading",
        )
        for status in (200, 503):
            with self.subTest(status=status):
                with self.assertRaisesRegex(ValueError, "liveness is not inference readiness"):
                    READINESS.classify_readiness(status, {"status": "loading"}, self.model_id, self.profile)
        self.assertEqual(
            READINESS.classify_readiness(200, self.snapshot(True), self.model_id, self.profile),
            "ready",
        )

    def test_loading_503_requires_exact_schema_false_flags_profile_and_null_model(self):
        with self.assertRaisesRegex(ValueError, "JSON object"):
            READINESS.classify_readiness(503, ["not-an-object"], self.model_id, self.profile)
        for field, wrong in (
            ("schema", "arc.other.v1"),
            ("safe_to_dispatch", True),
            ("local_model_ready", True),
            ("community_dispatch_ready", True),
            ("sharded_pipeline_ready", True),
            ("local_model_ready", 0),
            ("live_community_workers", 1),
            ("live_community_workers", True),
            ("live_community_workers", -1),
            ("model_id", "0x" + self.model_id),
            ("required_community_execution_profile", "another-profile"),
            ("mutation_free_observation", False),
        ):
            with self.subTest(field=field, wrong=wrong):
                snapshot = self.loading_503_snapshot()
                snapshot[field] = wrong
                with self.assertRaises(ValueError):
                    READINESS.classify_readiness(503, snapshot, self.model_id, self.profile)

    def test_ready_requires_pinned_model_profile_and_dispatch(self):
        for field, wrong in (
            ("model_id", None),
            ("model_id", "0x" + "cd" * 32),
            ("required_community_execution_profile", "another-profile"),
            ("safe_to_dispatch", False),
            ("mutation_free_observation", False),
            ("local_model_ready", 1),
            ("community_dispatch_ready", "no"),
            ("sharded_pipeline_ready", 0),
            ("live_community_workers", True),
            ("live_community_workers", -1),
        ):
            with self.subTest(field=field, wrong=wrong):
                snapshot = self.snapshot(True)
                snapshot[field] = wrong
                with self.assertRaises(ValueError):
                    READINESS.classify_readiness(200, snapshot, self.model_id, self.profile)
        mismatched_loading = self.snapshot(False)
        mismatched_loading["model_id"] = "0x" + "cd" * 32
        with self.assertRaisesRegex(ValueError, "different model commitment"):
            READINESS.classify_readiness(200, mismatched_loading, self.model_id, self.profile)

    def test_response_bound_redirect_refusal_and_http_failures(self):
        handler = READINESS.RejectRedirects()
        request = urllib.request.Request(READINESS.READINESS_URL)
        self.assertIsNone(handler.redirect_request(request, None, 302, "redirect", {}, "https://example.invalid"))

        oversized_200 = FakeOpener([FakeHttpResponse(200, b" " * (READINESS.RESPONSE_LIMIT + 1))])
        with self.assertRaisesRegex(ValueError, "exceeds 64 KiB"):
            READINESS.read_snapshot(oversized_200, 1)

        oversized_503 = FakeOpener([self.http_error(503, b" " * (READINESS.RESPONSE_LIMIT + 1))])
        with self.assertRaisesRegex(ValueError, "exceeds 64 KiB"):
            READINESS.read_snapshot(oversized_503, 1)

        valid_503_body = self.loading_503_snapshot()
        valid_503 = FakeOpener([self.http_error(503, json.dumps(valid_503_body).encode("utf-8"))])
        self.assertEqual(READINESS.read_snapshot(valid_503, 1), (503, valid_503_body))

        for status in (301, 302, 401, 403, 404, 500):
            with self.subTest(status=status):
                unexpected = FakeOpener([self.http_error(status, b"")])
                with self.assertRaisesRegex(ValueError, f"unexpected HTTP {status}"):
                    READINESS.read_snapshot(unexpected, 1)
                with self.assertRaises(ValueError):
                    READINESS.classify_readiness(status, {}, self.model_id, self.profile)

        invalid_json_200 = FakeOpener([FakeHttpResponse(200, b"{not-json")])
        with self.assertRaisesRegex(ValueError, "HTTP 200 returned invalid JSON"):
            READINESS.read_snapshot(invalid_json_200, 1)

        invalid_json_503 = FakeOpener([self.http_error(503, b"plain text error")])
        with self.assertRaisesRegex(ValueError, "HTTP 503 returned invalid JSON"):
            READINESS.read_snapshot(invalid_json_503, 1)

        invalid_utf8_503 = FakeOpener([self.http_error(503, b"\xff\xfe")])
        with self.assertRaisesRegex(ValueError, "HTTP 503 returned invalid JSON"):
            READINESS.read_snapshot(invalid_utf8_503, 1)

    def test_wait_for_model_validates_inputs_before_creating_output(self):
        cases = (
            ("", self.profile, 10),
            ("AB" * 32, self.profile, 10),
            ("0x" + self.model_id, self.profile, 10),
            ("ab" * 31, self.profile, 10),
            (123, self.profile, 10),
            (self.model_id, "", 10),
            (self.model_id, None, 10),
            (self.model_id, self.profile, 0),
            (self.model_id, self.profile, -5),
            (self.model_id, self.profile, 601),
            (self.model_id, self.profile, True),
            (self.model_id, self.profile, 1.5),
        )
        with tempfile.TemporaryDirectory() as directory:
            for index, (model_id, profile, seconds) in enumerate(cases):
                with self.subTest(model_id=model_id, profile=profile, seconds=seconds):
                    output = Path(directory) / f"invalid-{index}.jsonl"
                    with self.assertRaises(ValueError):
                        READINESS.wait_for_model(model_id, profile, seconds, output)
                    self.assertFalse(output.exists())

    def test_wait_for_model_retries_transient_errors_and_records_readiness(self):
        opener = FakeOpener(
            [
                urllib.error.URLError("connection refused"),
                ConnectionResetError("peer reset"),
                http.client.RemoteDisconnected("closed before response"),
                TimeoutError("timed out"),
                self.http_error(503, json.dumps(self.loading_503_snapshot()).encode("utf-8")),
                FakeHttpResponse(200, json.dumps(self.snapshot(False)).encode("utf-8")),
                FakeHttpResponse(200, json.dumps(self.snapshot(True)).encode("utf-8")),
            ]
        )
        clock = FakeClock(step=0.25)
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory) / "readiness.jsonl"
            with patch.object(urllib.request, "build_opener", return_value=opener) as build:
                with patch.object(READINESS.time, "monotonic", side_effect=clock.monotonic):
                    with patch.object(READINESS.time, "sleep", side_effect=clock.sleep):
                        READINESS.wait_for_model(self.model_id, self.profile, 30, output)
            self.assertEqual(build.call_count, 1)
            proxy_handler, redirect_handler = build.call_args.args
            self.assertIsInstance(proxy_handler, urllib.request.ProxyHandler)
            self.assertEqual(proxy_handler.proxies, {})
            self.assertIsInstance(redirect_handler, READINESS.RejectRedirects)
            self.assertEqual(len(opener.calls), 7)
            for url, timeout in opener.calls:
                self.assertEqual(url, READINESS.READINESS_URL)
                self.assertGreaterEqual(timeout, 0.01)
                self.assertLessEqual(timeout, 2.0)
            self.assertEqual(len(clock.sleeps), 6)
            for sleep_for in clock.sleeps:
                self.assertGreater(sleep_for, 0)
                self.assertLessEqual(sleep_for, 1.0)
            records = [json.loads(line) for line in output.read_text(encoding="utf-8").splitlines()]
            self.assertEqual(
                [record["state"] for record in records],
                ["unreachable", "unreachable", "unreachable", "unreachable", "loading", "loading", "ready"],
            )
            self.assertEqual([record["http_status"] for record in records[4:]], [503, 200, 200])
            elapsed = [record["elapsed_seconds"] for record in records]
            self.assertTrue(all(value >= 0 for value in elapsed))
            self.assertEqual(elapsed, sorted(elapsed))

    def test_wait_for_model_times_out_and_does_not_retry_protocol_errors(self):
        with tempfile.TemporaryDirectory() as directory:
            timeout_output = Path(directory) / "timeout.jsonl"
            timeout_opener = FakeOpener(
                [self.http_error(503, json.dumps(self.loading_503_snapshot()).encode("utf-8")) for _ in range(10)]
            )
            clock = FakeClock(step=0.5)
            with patch.object(urllib.request, "build_opener", return_value=timeout_opener):
                with patch.object(READINESS.time, "monotonic", side_effect=clock.monotonic):
                    with patch.object(READINESS.time, "sleep", side_effect=clock.sleep):
                        with self.assertRaisesRegex(TimeoutError, "did not load the pinned inference model"):
                            READINESS.wait_for_model(self.model_id, self.profile, 3, timeout_output)
            records = [json.loads(line) for line in timeout_output.read_text(encoding="utf-8").splitlines()]
            self.assertGreaterEqual(len(records), 1)
            self.assertTrue(all(record["state"] == "loading" for record in records))

            redirect_output = Path(directory) / "redirect.jsonl"
            redirect_opener = FakeOpener(
                [
                    self.http_error(302, b""),
                    FakeHttpResponse(200, json.dumps(self.snapshot(True)).encode("utf-8")),
                ]
            )
            with patch.object(urllib.request, "build_opener", return_value=redirect_opener):
                with self.assertRaisesRegex(ValueError, "unexpected HTTP 302"):
                    READINESS.wait_for_model(self.model_id, self.profile, 10, redirect_output)
            self.assertEqual(len(redirect_opener.calls), 1)

            liveness_output = Path(directory) / "liveness.jsonl"
            liveness_opener = FakeOpener(
                [
                    self.http_error(503, json.dumps({"status": "loading"}).encode("utf-8")),
                    FakeHttpResponse(200, json.dumps(self.snapshot(True)).encode("utf-8")),
                ]
            )
            with patch.object(urllib.request, "build_opener", return_value=liveness_opener):
                with self.assertRaisesRegex(ValueError, "liveness is not inference readiness"):
                    READINESS.wait_for_model(self.model_id, self.profile, 10, liveness_output)
            self.assertEqual(len(liveness_opener.calls), 1)


class PortAvailableTests(unittest.TestCase):
    def test_port_available_rejects_active_listener(self):
        with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as active:
            active.bind(("127.0.0.1", 0))
            active.listen(1)
            port = active.getsockname()[1]
            self.assertFalse(HARNESS.port_available(port))
        self.assertTrue(HARNESS.port_available(port))

        if not HARNESS.WINDOWS:
            with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as reused:
                reused.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
                reused.bind(("127.0.0.1", 0))
                reused.listen(1)
                reused_port = reused.getsockname()[1]
                self.assertFalse(HARNESS.port_available(reused_port))
            self.assertTrue(HARNESS.port_available(reused_port))

    def test_port_available_accepts_rapid_time_wait_restarts(self):
        with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as seed:
            seed.bind(("127.0.0.1", 0))
            port = seed.getsockname()[1]

        saw_raw_time_wait_refusal = False
        for _ in range(6):
            server = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
            if not HARNESS.WINDOWS:
                server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
            try:
                server.bind(("127.0.0.1", port))
                server.listen(128)
                self.assertFalse(HARNESS.port_available(port))
                with socket.create_connection(("127.0.0.1", port), timeout=5) as client:
                    conn, _ = server.accept()
                    try:
                        client.sendall(b"x")
                        self.assertEqual(conn.recv(1), b"x")
                    finally:
                        conn.close()
                    server.close()
                    self.assertEqual(client.recv(1), b"")
            finally:
                server.close()

            if not HARNESS.WINDOWS:
                with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as raw:
                    try:
                        raw.bind(("127.0.0.1", port))
                    except OSError:
                        saw_raw_time_wait_refusal = True

            self.assertTrue(HARNESS.port_available(port))

        if not HARNESS.WINDOWS:
            self.assertTrue(
                saw_raw_time_wait_refusal,
                "expected rapid server-close cycle to produce TIME_WAIT against non-REUSEADDR bind",
            )

    def test_port_available_matches_rust_tcplistener_socket_options(self):
        for is_windows in (False, True):
            events: list[tuple[object, ...]] = []

            class SpySocket:
                def __enter__(self):
                    return self

                def __exit__(self, *_exc):
                    return False

                def setsockopt(self, level, optname, value):
                    events.append(("setsockopt", level, optname, value))

                def bind(self, address):
                    events.append(("bind", address))

                def listen(self, backlog):
                    events.append(("listen", backlog))

            with patch.object(HARNESS, "WINDOWS", is_windows):
                with patch.object(HARNESS.socket, "socket", return_value=SpySocket()):
                    self.assertTrue(HARNESS.port_available(19944))

            expected = [("bind", ("127.0.0.1", 19944)), ("listen", 128)]
            if not is_windows:
                expected.insert(0, ("setsockopt", socket.SOL_SOCKET, socket.SO_REUSEADDR, 1))
            self.assertEqual(events, expected)

    def test_port_available_returns_false_when_listen_fails(self):
        class FailingListenSocket:
            def __enter__(self):
                return self

            def __exit__(self, *_exc):
                return False

            def setsockopt(self, *_args):
                return None

            def bind(self, _address):
                return None

            def listen(self, _backlog):
                raise OSError("address in use")

        for is_windows in (False, True):
            with patch.object(HARNESS, "WINDOWS", is_windows):
                with patch.object(HARNESS.socket, "socket", return_value=FailingListenSocket()):
                    self.assertFalse(HARNESS.port_available(19944))


class HarnessSafetyHelperTests(unittest.TestCase):
    def test_stop_and_verify_child_exit_waits_for_exit_and_fails_on_leak(self):
        class FakeNode:
            def __init__(self):
                self.stopped = 0

            def stop(self):
                self.stopped += 1

        node = FakeNode()
        with patch.object(HARNESS, "pid_alive", side_effect=[True, False]):
            with patch.object(HARNESS.time, "sleep", return_value=None):
                HARNESS.stop_and_verify_child_exit(node, 4242, timeout_seconds=5.0)
        self.assertEqual(node.stopped, 1)

        leaking_node = FakeNode()
        with patch.object(HARNESS, "pid_alive", return_value=True):
            with patch.object(HARNESS.time, "monotonic", side_effect=[0.0, 0.0, 1.0]):
                with patch.object(HARNESS.time, "sleep", return_value=None):
                    with self.assertRaisesRegex(AssertionError, "4242"):
                        HARNESS.stop_and_verify_child_exit(leaking_node, 4242, timeout_seconds=0.5)
        self.assertEqual(leaking_node.stopped, 1)

    def test_stop_and_verify_tree_exit_checks_every_descendant_and_fails_on_orphan(self):
        class FakeNode:
            def __init__(self):
                self.stopped = 0

            def stop(self):
                self.stopped += 1

        node = FakeNode()
        alive_state = {1001: [True, False], 1002: [True, False]}

        def fake_alive(pid):
            return alive_state[pid].pop(0)

        with patch.object(HARNESS, "pid_alive", side_effect=fake_alive):
            with patch.object(HARNESS.time, "sleep", return_value=None):
                HARNESS.stop_and_verify_tree_exit(node, [1001, 1002, 1001], timeout_seconds=5.0)
        self.assertEqual(node.stopped, 1)

        leaking_node = FakeNode()
        with patch.object(HARNESS, "pid_alive", side_effect=lambda pid: pid == 2002):
            with patch.object(HARNESS.time, "monotonic", side_effect=[0.0, 0.0, 1.0]):
                with patch.object(HARNESS.time, "sleep", return_value=None):
                    with self.assertRaisesRegex(AssertionError, "2002"):
                        HARNESS.stop_and_verify_tree_exit(
                            leaking_node,
                            [2001, 2002],
                            timeout_seconds=0.5,
                        )
        self.assertEqual(leaking_node.stopped, 1)

    def test_collect_descendant_pids_walks_helper_observer_and_prep_grandchildren(self):
        pairs = [
            (200, 100),
            (300, 200),
            (301, 200),
            (400, 301),
            (999, 1),
            (100, 100),
        ]
        self.assertEqual(
            HARNESS.collect_descendant_pids(100, pairs),
            {100, 200, 300, 301, 400},
        )
        self.assertEqual(HARNESS.collect_descendant_pids(999, pairs), {999})

    def test_headless_acceptance_covers_default_enrolled_automatic_activation(self):
        headless = (HERE / "headless-v07-acceptance.sh").read_text(encoding="utf-8")
        default_start = headless.index(
            "An installed worker with missing consent automatically reuses the pinned model and activates partial shards without opt-in"
        )
        block = headless[default_start:]
        for required in (
            'rm -- "$node_dir/compute-consent" "$node_dir/compute-model.json"',
            'assert_absent_path "$node_dir/compute-consent"',
            "sudo systemctl start arc-updater.service",
            "wait_promoted_shard_worker",
            "--community-shard-worker",
            '--threads)" = 1',
            'assert_regular_file "$node_dir/compute-model.json"',
            "assert_wal_prefix_preserved",
        ):
            self.assertIn(required, block)

    def test_wal_prefix_retention_checks(self):
        with tempfile.TemporaryDirectory() as directory:
            data_dir = Path(directory)
            with self.assertRaises(AssertionError):
                HARNESS.read_wal_snapshot(data_dir)
            wal_path = data_dir / "state.wal"
            wal_path.write_bytes(b"")
            with self.assertRaises(AssertionError):
                HARNESS.read_wal_snapshot(data_dir)
            wal_path.write_bytes(b"arc-wal-prefix-v1")
            snapshot = HARNESS.read_wal_snapshot(data_dir)
            self.assertEqual(snapshot, b"arc-wal-prefix-v1")
            self.assertEqual(
                HARNESS.assert_wal_prefix_retained(data_dir, snapshot, "identical"),
                b"arc-wal-prefix-v1",
            )
            wal_path.write_bytes(b"arc-wal-prefix-v1-appended")
            self.assertEqual(
                HARNESS.assert_wal_prefix_retained(data_dir, snapshot, "appended"),
                b"arc-wal-prefix-v1-appended",
            )
            wal_path.write_bytes(b"arc-wal-prefix")
            with self.assertRaises(AssertionError):
                HARNESS.assert_wal_prefix_retained(data_dir, snapshot, "truncated")
            wal_path.write_bytes(b"mutated-prefix-v1-appended")
            with self.assertRaises(AssertionError):
                HARNESS.assert_wal_prefix_retained(data_dir, snapshot, "mutated")


class FixtureAndHeadlessContractTests(unittest.TestCase):
    def test_previous_release_fixture_is_valid_and_single_source_for_headless(self):
        fixture = json.loads((HERE / "previous-release.json").read_text(encoding="utf-8"))
        self.assertEqual(fixture["schema"], "arc.legacy-bridge.previous-release.v1")
        self.assertTrue(fixture["bridge_tag"].startswith("v"))
        self.assertTrue(fixture["node_tag"].startswith("v"))
        expected_assets = {
            "arc-node-linux-aarch64",
            "arc-node-linux-x86_64",
            "arc-node-macos-arm64",
            "arc-node-macos-x86_64",
            "arc-node-windows-x86_64.exe",
        }
        self.assertEqual(set(fixture["assets"]), expected_assets)
        for name, entry in fixture["assets"].items():
            digest = entry["sha256"]
            self.assertEqual(len(digest), 64, name)
            self.assertTrue(all(ch in "0123456789abcdef" for ch in digest), name)
            self.assertTrue(0 < entry["size"] <= 4 * 1024 * 1024, name)

        headless = (HERE / "headless-v07-acceptance.sh").read_text(encoding="utf-8")
        self.assertIn("previous-release.json", headless)
        self.assertNotIn(fixture["assets"]["arc-node-linux-x86_64"]["sha256"], headless)
        self.assertNotIn("https://api.github.com/", headless)
        self.assertIn("fetch_release_metadata.py", headless)
        self.assertIn("unset GH_TOKEN GITHUB_TOKEN", headless)
        self.assertLess(
            headless.index("unset GH_TOKEN GITHUB_TOKEN"),
            headless.index("releases/download/$legacy_node_tag/$asset"),
        )
        self.assertIn('"$first_bridge_sha"', headless)
        compute_start = headless.index("An opted-in existing worker must pass")
        compute_block = headless[compute_start:]
        self.assertLess(
            compute_block.index("sudo systemctl stop arc-node"),
            compute_block.index("MemAvailable"),
        )
        self.assertLess(
            compute_block.index('"$arc_dir/bin/arc-node" --legacy-bridge-worker-mode full'),
            compute_block.index('install -m 0755 "$state/releases/$prior_tag/$asset" "$arc_dir/bin/arc-node"'),
        )
        self.assertNotIn('"$kept" --legacy-bridge-worker-mode', compute_block)
        self.assertLess(
            compute_block.index('rm -rf "${arc_dir:?}/legacy-bridge/releases/${node_tag:?}"'),
            compute_block.index("sudo systemctl start arc-updater.service"),
        )

    def test_headless_latest_metadata_auth_and_redirect_boundaries(self):
        with patch.dict(os.environ, {"GH_TOKEN": "fixture-headless-credential"}, clear=True):
            with patch.object(urllib.request, "build_opener") as build:
                build.return_value.open.return_value = io.BytesIO(b'{"tag_name": "v0.7.14"}')
                self.assertEqual(
                    METADATA.fetch_latest_release_metadata(attempts=1),
                    {"tag_name": "v0.7.14"},
                )
                request = build.return_value.open.call_args.args[0]
                self.assertEqual(
                    request.full_url,
                    "https://api.github.com/repos/FerrumVir/arc-chain/releases/latest",
                )
                self.assertEqual(request.get_header("Authorization"), "Bearer fixture-headless-credential")
                self.assertIsInstance(build.call_args.args[0], METADATA.RejectMetadataRedirects)

        with patch.dict(os.environ, {}, clear=True):
            with patch.object(urllib.request, "build_opener") as build:
                build.return_value.open.return_value = io.BytesIO(b'{"tag_name": "v0.7.14"}')
                self.assertEqual(
                    METADATA.fetch_latest_release_metadata(attempts=1),
                    {"tag_name": "v0.7.14"},
                )
                self.assertIsNone(build.return_value.open.call_args.args[0].get_header("Authorization"))
                failure = urllib.error.HTTPError("https://api.github.com", 403, "rate limit exceeded", {}, None)
                build.return_value.open.side_effect = failure
                with self.assertRaises(urllib.error.HTTPError) as raised:
                    METADATA.fetch_latest_release_metadata(attempts=3)
                self.assertIs(raised.exception, failure)
                self.assertEqual(build.return_value.open.call_count, 2)

        handler = METADATA.RejectMetadataRedirects()
        request = urllib.request.Request(METADATA.LATEST_RELEASE_URL)
        for url in ("https://api.github.com/redirect", "https://objects.githubusercontent.com/asset"):
            self.assertIsNone(handler.redirect_request(request, None, 302, "Found", {}, url))

        with patch.object(urllib.request, "build_opener") as build:
            build.return_value.open.return_value = io.BytesIO(b" " * (4 * 1024 * 1024 + 1))
            with self.assertRaisesRegex(ValueError, "exceeds 4 MiB"):
                METADATA.fetch_latest_release_metadata(attempts=1)

        with patch.object(urllib.request, "build_opener") as build:
            build.return_value.open.return_value = io.BytesIO(b"{}")
            with self.assertRaisesRegex(ValueError, "tag_name"):
                METADATA.fetch_latest_release_metadata(attempts=1)

    def test_headless_canonical_profile_matches_rust_constant(self):
        transaction_rs = (REPO_ROOT / "crates/arc-types/src/transaction.rs").read_text(encoding="utf-8")
        match = re.search(
            r'pub const CANONICAL_REWARD_INFERENCE_PROFILE:\s*&str\s*=\s*"([^"]+)";',
            transaction_rs,
        )
        self.assertIsNotNone(match)
        rust_profile = match.group(1)
        self.assertEqual(WorkerStartupReadinessTests.profile, rust_profile)
        headless = (HERE / "headless-v07-acceptance.sh").read_text(encoding="utf-8")
        self.assertIn(f"--profile '{rust_profile}'", headless)
        self.assertIn(f"--arg profile '{rust_profile}'", headless)
        v0715_scenario = (HERE / "headless-v0715-upgrade-scenario.sh").read_text(encoding="utf-8")
        self.assertIn(f"--arg profile '{rust_profile}'", v0715_scenario)

    def test_headless_prior_node_sha256_pin_contract(self):
        fixture = json.loads((HERE / "previous-release.json").read_text(encoding="utf-8"))
        headless = (HERE / "headless-v07-acceptance.sh").read_text(encoding="utf-8")
        match = re.search(r"^\s*prior_node_sha256=([0-9a-f]{64})\s*$", headless, re.MULTILINE)
        self.assertIsNotNone(match)
        prior_node_sha = match.group(1)
        bridge_digests = {entry["sha256"] for entry in fixture["assets"].values()}
        self.assertNotIn(prior_node_sha, bridge_digests)
        self.assertIn('prior_node_tag="$(jq -er \'.node_tag\' "$previous_release")"', headless)

    def test_headless_on_exit_stops_owned_units_before_removing_firewall(self):
        headless = (HERE / "headless-v07-acceptance.sh").read_text(encoding="utf-8")
        start = headless.index("on_exit() {")
        end = headless.index("\ntrap on_exit EXIT", start)
        body = headless[start:end]
        timer_stop = body.index("sudo systemctl stop arc-updater.timer")
        updater_stop = body.index("sudo systemctl stop arc-updater.service")
        node_stop = body.index("sudo systemctl stop arc-node.service")
        self.assertLess(timer_stop, updater_stop)
        self.assertLess(updater_stop, node_stop)
        self.assertIn("systemctl is-active arc-updater.timer", body)
        self.assertIn("systemctl is-active arc-updater.service", body)
        self.assertIn("systemctl is-active arc-node.service", body)
        self.assertIn("systemctl show -p MainPID --value arc-updater.service", body)
        self.assertIn("systemctl show -p MainPID --value arc-node.service", body)
        self.assertIn('if [ "$updater_pid" != 0 ]; then', body)
        self.assertIn('if [ "$pid" != 0 ]; then', body)
        status_capture = body.index('systemctl status arc-node --no-pager > "$evidence/final/arc-node.status"')
        log_capture = body.index('tail -n 400 "$arc_dir/node.log" > "$evidence/final/node.log.tail"')
        firewall_gate = body.index('if [ "$stop_ok" = true ]; then')
        firewall_remove = body.index('sudo iptables -D OUTPUT -d "$ip" -j REJECT')
        failure_branch = body.index("\n    else\n", firewall_gate)
        self.assertLess(node_stop, status_capture)
        self.assertLess(node_stop, log_capture)
        self.assertLess(log_capture, firewall_gate)
        self.assertLess(firewall_gate, firewall_remove)
        self.assertLess(firewall_remove, failure_branch)
        self.assertNotIn("iptables -D", body[failure_branch:])
        self.assertIn("status=1", body[failure_branch:])

    def test_headless_ip_inventory_covers_shard_coordinator_with_strict_ipv4(self):
        headless = (HERE / "headless-v07-acceptance.sh").read_text(encoding="utf-8")
        live_match = re.search(r"^live_ips=\(([^)]+)\)$", headless, re.MULTILINE)
        self.assertIsNotNone(live_match)
        live_ips = set(live_match.group(1).split())
        self.assertTrue(live_ips)
        for entry in live_ips:
            ipaddress.IPv4Address(entry)

        pins = json.loads((REPO_ROOT / "crates/arc-legacy-bridge/pins/active.json").read_text(encoding="utf-8"))
        for origin in pins["community_rpc_origins"]:
            parsed = urlparse(origin)
            self.assertEqual(parsed.scheme, "https")
            self.assertIn(str(ipaddress.IPv4Address(parsed.hostname)), live_ips)
        shard_worker = pins.get("shard_worker")
        if shard_worker is not None:
            parsed = urlparse(shard_worker["coordinator_url"])
            self.assertEqual(parsed.scheme, "https")
            self.assertIn(str(ipaddress.IPv4Address(parsed.hostname)), live_ips)

        inventory_start = headless.index('seed_ips="$(')
        inventory_end = headless.index('done <<< "$seed_ips"', inventory_start)
        inventory = headless[inventory_start:inventory_end]
        self.assertIn('pins.get("shard_worker")', inventory)
        self.assertIn('shard_worker["coordinator_url"]', inventory)
        self.assertIn("ipaddress.IPv4Address", inventory)
        self.assertIn('[ -n "$seed_ips" ]', inventory)

    def test_headless_local_curl_bounds_wall_clock_deadlines_and_partial_guards(self):
        headless = (HERE / "headless-v07-acceptance.sh").read_text(encoding="utf-8")
        local_curl_start = headless.index("local_curl() {")
        local_curl_end = headless.index("\n}\n", local_curl_start)
        local_curl_body = headless[local_curl_start:local_curl_end]
        for flag in ("--noproxy '*'", "--max-redirs 0", "--connect-timeout 2", '-m "$timeout"'):
            self.assertIn(flag, local_curl_body)
        outside_local_curl = headless[:local_curl_start] + headless[local_curl_end:]
        self.assertIsNone(re.search(r"/usr/bin/curl[^\n]*(?:127\.0\.0\.1|\$url/health)", outside_local_curl))

        for fn_name in ("wait_health", "wait_node_info"):
            fn_start = headless.index(f"{fn_name}() {{")
            fn_end = headless.index("\n}\n", fn_start)
            fn_body = headless[fn_start:fn_end]
            self.assertIn("deadline=$(( $(date +%s) + seconds ))", fn_body)
            self.assertIn("local_curl 2", fn_body)
            self.assertNotIn("seq ", fn_body)
        self.assertIn('seconds="${4:-600}"', headless)
        self.assertIn(
            'wait_node_info "$evidence/node-info.auto-shard.startup.json" "$node_version" "$prior_address" 600',
            headless,
        )

        self.assertIn('if [ -L "$path" ] || [ ! -f "$path" ]; then', headless)
        self.assertIn('if [ -e "$path" ] || [ -L "$path" ]; then', headless)

        clear_needle = 'rm -rf "${arc_dir:?}/legacy-bridge/releases/${node_tag:?}"'
        first_clear = headless.index(clear_needle)
        second_clear = headless.index(clear_needle, first_clear + len(clear_needle))
        for clear_pos in (first_clear, second_clear):
            window = headless[clear_pos : clear_pos + 450]
            self.assertIn('assert_absent_path "$arc_dir/legacy-bridge/releases/$node_tag"', window)
            self.assertIn('assert_regular_file "$arc_dir/legacy-bridge/releases/$prior_node_tag/$asset"', window)
            self.assertIn('assert_regular_file "$expected_model_path"', window)

        auto_start = headless.index("An existing consenting worker without a mode preference automatically qualifies a partial shard")
        auto_block = headless[auto_start:]
        for forbidden in ("--full-integer-worker", "--community-mode", "--community-rpc-url", "--no-community"):
            self.assertIn(forbidden, auto_block)
        self.assertIn('[ "$(argv_value_in "$evidence/updated-auto-shard.argv" --threads)" = 1 ]', auto_block)
        self.assertIn("--community-shard-max-working-set-bytes", auto_block)
        self.assertIn("^[1-9][0-9]*$", auto_block)
        self.assertIn('assert_absent_path "$node_dir/compute-worker-mode"', auto_block)
        for path_expr in (
            '"$expected_model_path"',
            '"$node_dir/compute-consent"',
            '"$node_dir/compute-model.json"',
            '"$prior_keyfile"',
            '"$node_data/genesis.network-hash"',
            '"$arc_dir/legacy-bridge/preserved/arc-node.before-bridge"',
        ):
            self.assertIn(f"assert_regular_file {path_expr}", auto_block)
        for field in (
            '.schema == "arc.inference.readiness.v1"',
            ".safe_to_dispatch == false",
            ".community_dispatch_ready == false",
            ".local_model_ready == false",
            ".sharded_pipeline_ready == false",
            ".live_community_workers == 0",
            ".model_id == null",
            ".required_community_execution_profile == $profile",
            ".mutation_free_observation == true",
        ):
            self.assertIn(field, auto_block)

    def test_headless_fresh_acceptance_waits_for_readiness_and_proves_default_activation(self):
        headless = (HERE / "headless-v07-acceptance.sh").read_text(encoding="utf-8")

        promoted_start = headless.index("wait_promoted_shard_worker() {")
        promoted_end = headless.index("\n}\n", promoted_start)
        promoted_body = headless[promoted_start:promoted_end]
        self.assertIn("deadline=$(( $(date +%s) + seconds ))", promoted_body)
        self.assertIn("local_curl 2", promoted_body)
        self.assertNotIn("seq ", promoted_body)

        self.assertIn('has_shard_pin="$(jq -er', headless)
        self.assertIn('if [ "$scenario" = fresh ] && [ "$privacy_safe" = true ] && [ "$has_shard_pin" = true ]; then', headless)

        fresh_start = headless.index('log "The running node is the pinned v0.8 binary, stake 0, fresh state"')
        idempotent_start = headless.index('log "Idempotent: the updater sees nothing new; a restart reuses the verified cache"')
        fresh_block = headless[fresh_start:idempotent_start]
        self.assertNotRegex(fresh_block, r"local_curl[^\n]*/node/info")
        self.assertIn(
            'wait_promoted_shard_worker "$node_tag" "$node_version" "$node_sha256" "$address" \\\n'
            '        "$evidence/node-info.json" "$evidence/bridged-node.argv" 600',
            fresh_block,
        )
        self.assertIn(
            'wait_node_info "$evidence/node-info.json" "$node_version" "$address" 60',
            fresh_block,
        )
        health_fetch = fresh_block.index('local_curl 5 http://127.0.0.1:9944/health > "$evidence/health.json"')
        self.assertLess(fresh_block.index("wait_promoted_shard_worker"), health_fetch)
        self.assertLess(fresh_block.index("wait_node_info"), health_fetch)
        self.assertIn(
            "'.chain_participation_enabled == false and .status != \"loading\" and (.startup_phase // null) == null'",
            fresh_block,
        )
        for required in (
            'grep -qx -- --community-shard-worker "$evidence/bridged-node.argv"',
            '[ "$(argv_value_in "$evidence/bridged-node.argv" --threads)" = 1 ]',
            "--community-shard-max-working-set-bytes",
            "^[1-9][0-9]*$",
            "coordinator-url:coordinator_url",
            "coordinator-id:coordinator_id",
            "transaction-domain:transaction_domain",
            "expected-model-id:expected_model_id",
            'assert_absent_path "$node_dir/compute-consent"',
            'assert_absent_path "$node_dir/compute-worker-mode"',
            'assert_regular_file "$node_dir/compute-model.json"',
            '[ "$(argv_value_in "$evidence/bridged-node.argv" --model)" = "$fresh_model_path" ]',
            'local_curl 5 http://127.0.0.1:9944/inference/readiness > "$evidence/fresh-auto-shard-isolated-readiness.json"',
            '(.compute | startswith("on (partial shard, "))',
            "gracefully draining observer before worker promotion",
        ):
            self.assertIn(required, fresh_block)
        for forbidden in ("--full-integer-worker", "--community-mode", "--community-rpc-url", "--no-community"):
            self.assertIn(forbidden, fresh_block)

        compute_upgrade_start = headless.index('log "An opted-in existing worker must pass')
        downstream_block = headless[idempotent_start:compute_upgrade_start]
        self.assertNotRegex(downstream_block, r"local_curl[^\n]*/node/info")
        for required in (
            '"$evidence/node-info.after-restart.json" "$evidence/after-restart.argv" 600',
            'wait_node_info "$evidence/node-info.after-restart.json" "$node_version" "$address" 60',
            'assert_absent_path "$node_dir/compute-consent" "restart must not fabricate compute consent"',
            '[ "$(sha "$node_dir/compute-model.json")" = "$fresh_model_record_sha256" ]',
            '"$evidence/node-info.after-corrupt-cache.json" "$evidence/after-corrupt-cache.argv" 600',
            'wait_node_info "$evidence/node-info.after-corrupt-cache.json" "$node_version" "$address" 60',
            'assert_absent_path "$node_dir/compute-consent" "consent was recorded for an unverified model"',
            'wait_node_info "$evidence/node-info.after-reinstall.json" "$node_version" "$address" 60',
            'for forbidden in --model --community-shard-worker --full-integer-worker; do',
            '[ "$(cat "$node_dir/compute-consent")" = no ] || fail "reinstall discarded the saved compute opt-out"',
            'opted-out reinstall did not record observer compute state',
        ):
            self.assertIn(required, downstream_block)

    @staticmethod
    def parse_strict_sha256sums_manifest(raw_text: str) -> tuple[list[str], dict[str, str]]:
        if "\r" in raw_text:
            raise ValueError("release manifest must use LF line endings")
        if not raw_text.endswith("\n"):
            raise ValueError("release manifest must end with a newline")
        lines = raw_text.splitlines()
        if len(lines) <= 4:
            raise ValueError("release manifest is truncated")
        header = lines[:4]
        digests: dict[str, str] = {}
        for line in lines[4:]:
            if line.startswith("#"):
                raise ValueError(f"unexpected metadata line in manifest body: {line}")
            if "  " not in line:
                raise ValueError(f"malformed manifest record: {line}")
            digest, name = line.split("  ", 1)
            if not re.fullmatch(r"[0-9a-f]{64}", digest):
                raise ValueError(f"invalid SHA-256 digest in manifest record: {line}")
            if not re.fullmatch(r"[A-Za-z0-9_-][A-Za-z0-9_.-]*", name):
                raise ValueError(f"invalid asset name in manifest record: {line}")
            if name in digests:
                raise ValueError(f"duplicate manifest asset entry: {name}")
            digests[name] = digest
        return header, digests

    def test_strict_sha256sums_manifest_parser_rejects_malformed_and_duplicate_entries(self):
        valid_digest_a = "79d2d79e10ff89cbd9b6d8f6686214e80c7b066bcb43af7d90c4e5156bf04fea"
        valid_digest_b = "b71ffb1c81d000a9ff0b78adb315dea290f447a9110f2fc68b5d243b829abf2f"
        valid_header = (
            "# ARC release manifest v1\n"
            "# repository=FerrumVir/arc-chain\n"
            "# tag=v0.8.29\n"
            "# commit=380d83ca34a433da9775ff427afc8311229a21d4\n"
        )
        valid_text = (
            f"{valid_header}"
            f"{valid_digest_a}  arc-node-linux-arm64\n"
            f"{valid_digest_b}  arc-node-linux-x86_64\n"
        )
        header, digests = self.parse_strict_sha256sums_manifest(valid_text)
        self.assertEqual(len(header), 4)
        self.assertEqual(
            digests,
            {
                "arc-node-linux-arm64": valid_digest_a,
                "arc-node-linux-x86_64": valid_digest_b,
            },
        )

        invalid_cases = [
            (
                "duplicate_asset",
                f"{valid_text}{valid_digest_a}  arc-node-linux-x86_64\n",
                "duplicate manifest asset entry",
            ),
            (
                "single_space_separator",
                f"{valid_header}{valid_digest_b} arc-node-linux-x86_64\n",
                "malformed manifest record",
            ),
            (
                "leading_space_in_asset_name",
                f"{valid_header}{valid_digest_b}   arc-node-linux-x86_64\n",
                "invalid asset name",
            ),
            (
                "uppercase_digest",
                f"{valid_header}{valid_digest_b.upper()}  arc-node-linux-x86_64\n",
                "invalid SHA-256 digest",
            ),
            (
                "short_digest",
                f"{valid_header}{valid_digest_b[:-1]}  arc-node-linux-x86_64\n",
                "invalid SHA-256 digest",
            ),
            (
                "path_traversal_name",
                f"{valid_header}{valid_digest_b}  ../arc-node-linux-x86_64\n",
                "invalid asset name",
            ),
            (
                "slash_in_name",
                f"{valid_header}{valid_digest_b}  bin/arc-node\n",
                "invalid asset name",
            ),
            (
                "dot_prefixed_name",
                f"{valid_header}{valid_digest_b}  .arc-node\n",
                "invalid asset name",
            ),
            (
                "empty_name",
                f"{valid_header}{valid_digest_b}  \n",
                "invalid asset name",
            ),
            (
                "body_metadata_line",
                f"{valid_text}# extra=1\n",
                "unexpected metadata line",
            ),
            (
                "crlf_line_endings",
                valid_text.replace("\n", "\r\n"),
                "LF line endings",
            ),
            (
                "missing_trailing_newline",
                valid_text.rstrip("\n"),
                "end with a newline",
            ),
            (
                "truncated_header_only",
                valid_header,
                "truncated",
            ),
        ]
        for label, bad_text, expected_error in invalid_cases:
            with self.subTest(case=label):
                with self.assertRaisesRegex(ValueError, expected_error):
                    self.parse_strict_sha256sums_manifest(bad_text)

    def test_previous_release_v0715_fixture_is_valid_and_single_source(self):
        historical = json.loads((HERE / "previous-release.json").read_text(encoding="utf-8"))
        self.assertEqual(historical["bridge_tag"], "v0.7.14")
        self.assertEqual(historical["node_tag"], "v0.8.13")

        fixture = json.loads((HERE / "previous-release-v0715.json").read_text(encoding="utf-8"))
        self.assertEqual(fixture["schema"], "arc.legacy-bridge.previous-release.v2")
        self.assertEqual(fixture["bridge_tag"], "v0.7.15")
        self.assertEqual(fixture["node_tag"], "v0.8.29")
        self.assertRegex(fixture["node_commit"], r"^[0-9a-f]{40}$")

        expected_bridge_assets = {
            "arc-node-linux-aarch64",
            "arc-node-linux-x86_64",
            "arc-node-macos-arm64",
            "arc-node-macos-x86_64",
            "arc-node-windows-x86_64.exe",
        }
        expected_node_assets = {
            "arc-node-linux-arm64",
            "arc-node-linux-x86_64",
            "arc-node-macos-arm64",
            "arc-node-macos-x86_64",
            "arc-node-windows-x86_64.exe",
        }
        self.assertEqual(set(fixture["assets"]), expected_bridge_assets)
        self.assertEqual(set(fixture["node_assets"]), expected_node_assets)

        bridge_digests = set()
        for name, entry in fixture["assets"].items():
            digest = entry["sha256"]
            self.assertEqual(len(digest), 64, name)
            self.assertTrue(all(ch in "0123456789abcdef" for ch in digest), name)
            self.assertTrue(0 < entry["size"] <= 4 * 1024 * 1024, name)
            bridge_digests.add(digest)

        node_digests = set()
        for name, entry in fixture["node_assets"].items():
            digest = entry["sha256"]
            self.assertEqual(len(digest), 64, name)
            self.assertTrue(all(ch in "0123456789abcdef" for ch in digest), name)
            self.assertTrue(4 * 1024 * 1024 < entry["size"] <= 64 * 1024 * 1024, name)
            node_digests.add(digest)
        self.assertTrue(bridge_digests.isdisjoint(node_digests))

        manifest_path = REPO_ROOT / "crates/arc-legacy-bridge/fixtures/v0.8.29/SHA256SUMS"
        self.assertTrue(
            manifest_path.is_file() and not manifest_path.is_symlink(),
            "missing required authentic historical manifest fixture "
            "crates/arc-legacy-bridge/fixtures/v0.8.29/SHA256SUMS; "
            "retain this historical v0.8.29 release manifest when repinning active.json "
            "so previous-release-v0715.json provenance remains verified",
        )
        sig_path = REPO_ROOT / "crates/arc-legacy-bridge/fixtures/v0.8.29/SHA256SUMS.sig"
        self.assertTrue(
            sig_path.is_file() and not sig_path.is_symlink(),
            "missing required authentic historical manifest signature fixture "
            "crates/arc-legacy-bridge/fixtures/v0.8.29/SHA256SUMS.sig; "
            "retain both v0.8.29 SHA256SUMS and SHA256SUMS.sig when repinning active.json "
            "so cryptographic provenance remains verified",
        )
        sig_lines = sig_path.read_text(encoding="utf-8").splitlines()
        self.assertGreaterEqual(len(sig_lines), 3)
        self.assertEqual(sig_lines[0], "-----BEGIN SSH SIGNATURE-----")
        self.assertEqual(sig_lines[-1], "-----END SSH SIGNATURE-----")
        self.assertTrue(all(line.strip() for line in sig_lines[1:-1]))

        manifest_header, manifest_digests = self.parse_strict_sha256sums_manifest(
            manifest_path.read_text(encoding="utf-8")
        )
        self.assertEqual(
            manifest_header,
            [
                "# ARC release manifest v1",
                "# repository=FerrumVir/arc-chain",
                f"# tag={fixture['node_tag']}",
                f"# commit={fixture['node_commit']}",
            ],
        )
        for name, entry in fixture["node_assets"].items():
            self.assertIn(name, manifest_digests, name)
            self.assertEqual(entry["sha256"], manifest_digests[name], name)

        pins_rs = (REPO_ROOT / "crates/arc-legacy-bridge/src/pins.rs").read_text(encoding="utf-8")
        for required_rust_check in (
            'const HISTORICAL_V0829_MANIFEST: &[u8] = include_bytes!("../fixtures/v0.8.29/SHA256SUMS");',
            'const HISTORICAL_V0829_SIGNATURE: &[u8] = include_bytes!("../fixtures/v0.8.29/SHA256SUMS.sig");',
            'const HISTORICAL_V0829_TAG: &str = "v0.8.29";',
            'const HISTORICAL_V0829_COMMIT: &str = "380d83ca34a433da9775ff427afc8311229a21d4";',
            "fn historical_v0829_manifest_signature_and_v0715_fixture_remain_verified()",
            "fn historical_v0829_manifest_rejects_tampering_and_duplicates()",
        ):
            self.assertIn(
                required_rust_check,
                pins_rs,
                "historical v0.8.29 Rust signature verification in crates/arc-legacy-bridge/src/pins.rs "
                "must stay pinned to v0.8.29 across future active.json repins",
            )

        headless = (HERE / "headless-v07-acceptance.sh").read_text(encoding="utf-8")
        scenario_script = (HERE / "headless-v0715-upgrade-scenario.sh").read_text(encoding="utf-8")
        self.assertIn("fresh|previous-bridge|previous-bridge-v0715)", headless)
        bootstrap_end = headless.index('seed="$(cat "$arc_dir/identity.seed")"')
        v0715_branch = headless.index('if [ "$scenario" = previous-bridge-v0715 ]; then')
        v0714_branch = headless.index('if [ "$scenario" = previous-bridge ]; then')
        self.assertLess(bootstrap_end, v0715_branch)
        self.assertLess(v0715_branch, v0714_branch)
        dispatch_block = headless[v0715_branch:v0714_branch]
        self.assertIn('source "$here/headless-v0715-upgrade-scenario.sh"', dispatch_block)
        self.assertIn("run_previous_bridge_v0715_scenario", dispatch_block)
        self.assertIn("exit 0", dispatch_block)
        self.assertIsNone(re.search(r"^run_previous_bridge_v0715_scenario(?:\s|$)", scenario_script, re.MULTILINE))

        self.assertIn("previous-release-v0715.json", scenario_script)
        self.assertNotIn("https://api.github.com/", scenario_script)
        self.assertIsNone(re.search(r"^\s*privacy_safe=", scenario_script, re.MULTILINE))
        for digest in bridge_digests | node_digests:
            self.assertNotIn(digest, headless)
            self.assertNotIn(digest, scenario_script)

    def test_headless_v0715_direct_upgrade_scenario_contract(self):
        scenario_script = (HERE / "headless-v0715-upgrade-scenario.sh").read_text(encoding="utf-8")
        self.assertIsNone(re.search(r"/usr/bin/curl[^\n]*(?:127\.0\.0\.1|\$url/health)", scenario_script))
        for required in (
            '"$total_kib" -lt 14260634',
            '"$available_kib" -lt 6291456',
            '"$disk_kib" -lt 6291456',
            '"$sc_bridge_tag" != "$prior_tag"',
            '"$sc_node_tag" != "$prior_node_tag"',
            '"$sc_bridge_sha" != "$prior_bridge_sha256"',
            '"$sc_node_sha256" != "$prior_node_sha256"',
            'assert_absent_path "$sc_arc_dir/legacy-bridge/releases/$sc_node_tag"',
            "wait_promoted_shard_worker",
            "wait_node_info",
            "stop_arc_node_cleanly",
            "assert_no_running_node_release",
            '"$retired_exe (deleted)"',
            '"$bridge_exe (deleted)"',
            '"$prev_bridge_exe (deleted)"',
            'stat -c %s "$node_data/state.wal"',
            "8388608",
            "assert_wal_prefix_preserved",
            "coordinator-url:coordinator_url",
            "coordinator-id:coordinator_id",
            "transaction-domain:transaction_domain",
            "expected-model-id:expected_model_id",
            '--threads)" = 1',
            'assert_absent_path "$node_dir/compute-consent"',
            'assert_absent_path "$node_dir/compute-worker-mode"',
            '[ "$(sha "$node_dir/compute-model.json")" = "$prior_model_record_sha256" ]',
            '[ "$(sha "$sc_arc_dir/legacy-bridge/preserved/arc-node.before-bridge")" = "$sc_legacy_node_sha256" ]',
            'snapshot_tree.py" compare "$pre_bridge"',
            '--legacy-bridge-verify-archive --hash',
            'http://127.0.0.1:9944/inference/readiness',
            '.schema == "arc.inference.readiness.v1"',
            ".safe_to_dispatch == false",
            ".community_dispatch_ready == false",
            ".local_model_ready == false",
            ".sharded_pipeline_ready == false",
            ".live_community_workers == 0",
            ".model_id == null",
            ".mutation_free_observation == true",
            '"$sc_arc_dir/bin/arc-node" --legacy-bridge-compute off',
            'grep -qx -- --no-model-autodiscovery "$sc_evidence/v0715-optout.argv"',
            'grep -qx -- --no-model-autodiscovery "$sc_evidence/candidate-optout.argv"',
            '[ "$(cat "$node_dir/compute-consent")" = no ]',
        ):
            self.assertIn(required, scenario_script)

        for excluded_scope in (
            "--legacy-bridge-worker-mode full",
            "--legacy-bridge-rollback",
            "cached $asset does not match its pinned digest",
        ):
            self.assertNotIn(excluded_scope, scenario_script)

        stop_fn_match = re.search(
            r"(?ms)^stop_arc_node_cleanly\(\) \{\n.*?\n\}\n",
            scenario_script,
        )
        self.assertIsNotNone(stop_fn_match)
        stop_fn_body = stop_fn_match.group(0)
        outside_stop_fn = (
            scenario_script[: stop_fn_match.start()]
            + scenario_script[stop_fn_match.end() :]
        )
        self.assertEqual(
            len(re.findall(r"(?m)^\s*if\s+!\s+sudo\s+systemctl\s+stop\s+arc-node\.service\b", stop_fn_body)),
            1,
        )
        self.assertEqual(
            len(re.findall(r"(?m)^\s*(?:if\s+!\s+)?(?:sudo\s+)?systemctl\s+stop\b", stop_fn_body)),
            1,
        )
        self.assertNotIn("systemctl stop", outside_stop_fn)

        stage1 = scenario_script.index('log "Install authentic $prior_tag')
        stage2 = scenario_script.index('log "Direct live upgrade from active $prior_tag')
        stage3 = scenario_script.index('log "Explicit compute opt-out on $prior_tag')
        self.assertLess(stage1, stage2)
        self.assertLess(stage2, stage3)

        stage2_block = scenario_script[stage2:stage3]
        stage2_stop = stage2_block.index("stop_arc_node_cleanly")
        stage2_wal_copy = stage2_block.index('cp "$node_data/state.wal" "$sc_evidence/prior-v0715-state.wal"')
        stage2_start_node = stage2_block.index("sudo systemctl start arc-node.service")
        stage2_cold_cache = stage2_block.index('assert_absent_path "$sc_arc_dir/legacy-bridge/releases/$sc_node_tag"')
        stage2_start_updater = stage2_block.index("sudo systemctl start arc-updater.service")
        stage2_no_retired = stage2_block.index('assert_no_running_node_release "$sc_arc_dir" "$prior_node_tag"')
        stage2_wal_check = stage2_block.index('assert_wal_prefix_preserved "$sc_evidence/prior-v0715-state.wal"')
        self.assertLess(stage2_stop, stage2_wal_copy)
        self.assertLess(stage2_wal_copy, stage2_start_node)
        self.assertLess(stage2_start_node, stage2_cold_cache)
        self.assertLess(stage2_cold_cache, stage2_start_updater)
        self.assertLess(stage2_start_updater, stage2_no_retired)
        self.assertLess(stage2_start_updater, stage2_wal_check)

        stage3_block = scenario_script[stage3:]
        stage3_stops = [
            match.start()
            for match in re.finditer(r"(?m)^\s*stop_arc_node_cleanly\b", stage3_block)
        ]
        self.assertEqual(len(stage3_stops), 2)
        stage3_optout = stage3_block.index("--legacy-bridge-compute off")
        stage3_start_node = stage3_block.index("sudo systemctl start arc-node.service")
        stage3_start_updater = stage3_block.index("sudo systemctl start arc-updater.service")
        stage3_no_retired = stage3_block.index('assert_no_running_node_release "$sc_arc_dir" "$prior_node_tag"')
        stage3_wal_check = stage3_block.index('assert_wal_prefix_preserved "$sc_evidence/prior-v0715-state.wal"')
        self.assertLess(stage3_stops[0], stage3_optout)
        self.assertLess(stage3_optout, stage3_start_node)
        self.assertLess(stage3_start_node, stage3_start_updater)
        self.assertLess(stage3_start_updater, stage3_no_retired)
        self.assertLess(stage3_start_updater, stage3_wal_check)
        self.assertLess(stage3_no_retired, stage3_stops[1])
        self.assertLess(stage3_wal_check, stage3_stops[1])


@unittest.skipIf(HARNESS.WINDOWS, "POSIX bash helper test")
class HeadlessV0715StopHelperTests(unittest.TestCase):
    SCENARIO_PATH = HERE / "headless-v0715-upgrade-scenario.sh"

    def _write_fake_systemd_bin(self, fake_bin: Path) -> None:
        fake_bin.mkdir(parents=True, exist_ok=True)
        fake_sudo = fake_bin / "sudo"
        fake_sudo.write_text(
            "#!/usr/bin/env bash\n"
            "set -euo pipefail\n"
            'printf \'sudo %s\\n\' "$*" >> "$FAKE_CALL_LOG"\n'
            'exec "$@"\n',
            encoding="utf-8",
        )
        os.chmod(fake_sudo, 0o755)

        fake_systemctl = fake_bin / "systemctl"
        fake_systemctl.write_text(
            "#!/usr/bin/env bash\n"
            "set -euo pipefail\n"
            'printf \'systemctl %s\\n\' "$*" >> "$FAKE_CALL_LOG"\n'
            'if [ "${1:-}" = stop ]; then\n'
            '    exit "${FAKE_STOP_EXIT:-0}"\n'
            "fi\n"
            'if [ "${1:-}" = show ]; then\n'
            '    if [ -n "${FAKE_SHOW_FILE:-}" ] && [ -f "$FAKE_SHOW_FILE" ]; then\n'
            '        cat "$FAKE_SHOW_FILE"\n'
            "    fi\n"
            '    exit "${FAKE_SHOW_EXIT:-0}"\n'
            "fi\n"
            'printf \'unexpected systemctl invocation: %s\\n\' "$*" >&2\n'
            "exit 99\n",
            encoding="utf-8",
        )
        os.chmod(fake_systemctl, 0o755)

    def _run_stop_helper(
        self,
        show_lines: list[str],
        *,
        stop_exit: int = 0,
        show_exit: int = 0,
    ) -> tuple[subprocess.CompletedProcess, bool, list[str]]:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            fake_bin = root / "bin"
            self._write_fake_systemd_bin(fake_bin)
            call_log = root / "calls.log"
            call_log.write_text("", encoding="utf-8")
            show_file = root / "systemctl-show.out"
            show_file.write_text(
                "".join(f"{line}\n" for line in show_lines),
                encoding="utf-8",
            )
            after_stop_marker = root / "after-stop-action.marker"
            env = {
                "PATH": f"{fake_bin}{os.pathsep}{os.environ.get('PATH', '/usr/bin:/bin')}",
                "FAKE_CALL_LOG": str(call_log),
                "FAKE_STOP_EXIT": str(stop_exit),
                "FAKE_SHOW_EXIT": str(show_exit),
                "FAKE_SHOW_FILE": str(show_file),
            }
            snippet = (
                'fail() { printf \'ACCEPTANCE FAILURE: %s\\n\' "$*" >&2; exit 1; }\n'
                'source "$1"\n'
                'stop_arc_node_cleanly "unit-test-stop"\n'
                'printf \'NEXT_ACTION_RAN\\n\' > "$2"\n'
            )
            result = subprocess.run(
                [
                    "bash",
                    "-Eeuo",
                    "pipefail",
                    "-c",
                    snippet,
                    "stop-helper-test",
                    str(self.SCENARIO_PATH),
                    str(after_stop_marker),
                ],
                stdin=subprocess.DEVNULL,
                capture_output=True,
                text=True,
                env=env,
                timeout=15,
            )
            calls = [line for line in call_log.read_text(encoding="utf-8").splitlines() if line]
            return result, after_stop_marker.exists(), calls

    def _run_no_running_helper(
        self,
        proc_root: Path,
        arc_root: str,
        retired_tag: str,
        binary_asset: str,
        context: str,
    ) -> subprocess.CompletedProcess:
        env = {
            "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
            "ARC_PROC_ROOT": str(proc_root),
        }
        snippet = (
            'fail() { printf \'ACCEPTANCE FAILURE: %s\\n\' "$*" >&2; exit 1; }\n'
            'source "$1"\n'
            'assert_no_running_node_release "$2" "$3" "$4" "$5"\n'
            "printf 'NO_RETIRED_OK\\n'\n"
        )
        return subprocess.run(
            [
                "bash",
                "-Eeuo",
                "pipefail",
                "-c",
                snippet,
                "proc-helper-test",
                str(self.SCENARIO_PATH),
                arc_root,
                retired_tag,
                binary_asset,
                context,
            ],
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            env=env,
            timeout=15,
        )

    def test_scenario_script_is_sourceable_without_autorun_and_rejects_direct_exec(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            fake_bin = root / "bin"
            self._write_fake_systemd_bin(fake_bin)
            call_log = root / "calls.log"
            call_log.write_text("", encoding="utf-8")
            env = {
                "PATH": f"{fake_bin}{os.pathsep}{os.environ.get('PATH', '/usr/bin:/bin')}",
                "FAKE_CALL_LOG": str(call_log),
            }
            sourced = subprocess.run(
                [
                    "bash",
                    "-Eeuo",
                    "pipefail",
                    "-c",
                    'source "$1"\n'
                    "declare -F log_line_count >/dev/null\n"
                    "declare -F stop_arc_node_cleanly >/dev/null\n"
                    "declare -F assert_no_running_node_release >/dev/null\n"
                    "declare -F run_previous_bridge_v0715_scenario >/dev/null\n"
                    "printf 'SOURCED_ONLY_OK\\n'\n",
                    "source-only-test",
                    str(self.SCENARIO_PATH),
                ],
                stdin=subprocess.DEVNULL,
                capture_output=True,
                text=True,
                env=env,
                timeout=15,
            )
            self.assertEqual(sourced.returncode, 0, sourced.stderr)
            self.assertEqual(sourced.stdout, "SOURCED_ONLY_OK\n")
            self.assertEqual(call_log.read_text(encoding="utf-8"), "")

            direct = subprocess.run(
                ["bash", str(self.SCENARIO_PATH)],
                stdin=subprocess.DEVNULL,
                capture_output=True,
                text=True,
                env=env,
                timeout=15,
            )
            self.assertNotEqual(direct.returncode, 0)
            self.assertIn("must be sourced", direct.stderr)
            self.assertEqual(call_log.read_text(encoding="utf-8"), "")

    def test_stop_arc_node_cleanly_enforces_systemd_properties_before_next_action(self):
        clean_properties = [
            "ActiveState=inactive",
            "SubState=dead",
            "MainPID=0",
            "Result=success",
            "ExecMainCode=1",
            "ExecMainStatus=0",
        ]
        expected_stop_only_calls = [
            "sudo systemctl stop arc-node.service",
            "systemctl stop arc-node.service",
        ]
        expected_full_calls = [
            *expected_stop_only_calls,
            "systemctl show -p ActiveState -p SubState -p MainPID -p Result -p ExecMainCode -p ExecMainStatus arc-node.service",
        ]
        clean_result, next_ran, calls = self._run_stop_helper(clean_properties)
        self.assertEqual(clean_result.returncode, 0, clean_result.stderr)
        self.assertTrue(next_ran)
        self.assertEqual(calls, expected_full_calls)

        def replace(overrides: dict[str, str]) -> list[str]:
            updated = []
            for line in clean_properties:
                key = line.split("=", 1)[0]
                updated.append(f"{key}={overrides[key]}" if key in overrides else line)
            return updated

        def omit(excluded_key: str) -> list[str]:
            return [line for line in clean_properties if not line.startswith(f"{excluded_key}=")]

        failure_cases = [
            ("timeout_failed", replace({"ActiveState": "failed", "SubState": "failed", "Result": "timeout", "ExecMainCode": "2", "ExecMainStatus": "9"}), 0, 0, "Result=timeout"),
            ("timeout_inactive", replace({"Result": "timeout", "ExecMainCode": "2", "ExecMainStatus": "9"}), 0, 0, "Result=timeout"),
            ("signal_kill", replace({"Result": "signal", "ExecMainCode": "2", "ExecMainStatus": "9"}), 0, 0, "ExecMainCode=2"),
            ("signal_with_success_result", replace({"ExecMainCode": "2", "ExecMainStatus": "15"}), 0, 0, "ExecMainCode=2"),
            ("never_started_exec_main_code_zero", replace({"ExecMainCode": "0"}), 0, 0, "ExecMainCode=0"),
            ("nonzero_exit_failed", replace({"ActiveState": "failed", "SubState": "failed", "Result": "exit-code", "ExecMainStatus": "78"}), 0, 0, "ExecMainStatus=78"),
            ("nonzero_exit_inactive", replace({"ExecMainStatus": "1"}), 0, 0, "ExecMainStatus=1"),
            ("active_running_pid", replace({"ActiveState": "active", "SubState": "running", "MainPID": "4242"}), 0, 0, "ActiveState=active"),
            ("stale_main_pid", replace({"MainPID": "4242"}), 0, 0, "MainPID=4242"),
            ("non_dead_substate", replace({"SubState": "stop-sigterm"}), 0, 0, "SubState=stop-sigterm"),
            ("missing_active_state", omit("ActiveState"), 0, 0, "omitted required shutdown properties (ActiveState)"),
            ("missing_substate", omit("SubState"), 0, 0, "omitted required shutdown properties (SubState)"),
            ("missing_main_pid", omit("MainPID"), 0, 0, "omitted required shutdown properties (MainPID)"),
            ("missing_result", omit("Result"), 0, 0, "omitted required shutdown properties (Result)"),
            ("missing_exec_main_code", omit("ExecMainCode"), 0, 0, "omitted required shutdown properties (ExecMainCode)"),
            ("missing_exec_main_status", omit("ExecMainStatus"), 0, 0, "omitted required shutdown properties (ExecMainStatus)"),
            ("empty_show_output", [], 0, 0, "returned no properties"),
            ("malformed_line_no_equals", [*omit("ExecMainStatus"), "ExecMainStatus 0"], 0, 0, "malformed systemctl show line"),
            ("embedded_blank_line", [*clean_properties[:3], "", *clean_properties[3:]], 0, 0, "malformed systemctl show line"),
            ("empty_property_value", replace({"ExecMainStatus": ""}), 0, 0, "empty key or value"),
            ("empty_property_key", [*omit("ExecMainStatus"), "=0"], 0, 0, "empty key or value"),
            ("duplicate_property", [*clean_properties, "Result=success"], 0, 0, "duplicate Result property"),
            ("unexpected_property", [*clean_properties, "Type=simple"], 0, 0, "unexpected systemctl show property Type=simple"),
            ("systemctl_show_error", clean_properties, 0, 1, "systemctl show arc-node.service failed"),
            ("systemctl_stop_error", clean_properties, 1, 0, "sudo systemctl stop arc-node.service failed"),
        ]
        for label, lines, stop_exit, show_exit, expected_error in failure_cases:
            with self.subTest(case=label):
                result, ran_after_stop, failure_calls = self._run_stop_helper(
                    lines,
                    stop_exit=stop_exit,
                    show_exit=show_exit,
                )
                self.assertNotEqual(result.returncode, 0, label)
                self.assertFalse(ran_after_stop, f"{label} proceeded past unclean stop")
                self.assertIn("ACCEPTANCE FAILURE:", result.stderr, label)
                self.assertIn(expected_error, result.stderr, label)
                expected_calls = expected_stop_only_calls if stop_exit != 0 else expected_full_calls
                self.assertEqual(failure_calls, expected_calls, label)

    def test_assert_no_running_node_release_checks_proc_root_and_leaked_bridge_binaries(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            arc_root_raw = root / "arc"
            arc_root_raw.mkdir()
            arc_root = arc_root_raw.resolve()
            retired_tag = "v0.8.29"
            candidate_tag = "v0.8.31"
            asset = "arc-node-linux-x86_64"
            retired_exe = str(arc_root / "legacy-bridge/releases" / retired_tag / asset)
            candidate_exe = str(arc_root / "legacy-bridge/releases" / candidate_tag / asset)
            bridge_exe = str(arc_root / "bin/arc-node")
            prev_bridge_exe = str(arc_root / "bin/arc-node.prev")

            proc_pass = root / "proc-pass"
            (proc_pass / "100").mkdir(parents=True)
            os.symlink(candidate_exe, proc_pass / "100/exe")
            (proc_pass / "101").mkdir()
            os.symlink("/usr/bin/python3", proc_pass / "101/exe")
            (proc_pass / "102").mkdir()
            (proc_pass / "103abc").mkdir()
            os.symlink(retired_exe, proc_pass / "103abc/exe")
            (proc_pass / "self").mkdir()
            os.symlink("/bin/bash", proc_pass / "self/exe")
            unreadable_in_pass = proc_pass / "104"
            unreadable_in_pass.mkdir()
            os.symlink("/usr/sbin/sshd", unreadable_in_pass / "exe")
            os.chmod(unreadable_in_pass, 0o000)
            try:
                passed = self._run_no_running_helper(
                    proc_pass,
                    str(arc_root_raw),
                    retired_tag,
                    asset,
                    "unit-test-pass",
                )
            finally:
                os.chmod(unreadable_in_pass, 0o700)
            self.assertEqual(passed.returncode, 0, passed.stderr)
            self.assertEqual(passed.stdout, "NO_RETIRED_OK\n")

            leaked_cases = [
                ("retired_release", retired_exe, "retired release v0.8.29 still running as pid 200"),
                ("retired_release_deleted", f"{retired_exe} (deleted)", "retired release v0.8.29 still running as pid 200"),
                ("bridge_launcher", bridge_exe, "leaked bridge launcher or helper still running as pid 200"),
                ("bridge_launcher_deleted", f"{bridge_exe} (deleted)", "leaked bridge launcher or helper still running as pid 200"),
                ("prev_bridge_launcher", prev_bridge_exe, "leaked bridge launcher or helper still running as pid 200"),
                ("prev_bridge_launcher_deleted", f"{prev_bridge_exe} (deleted)", "leaked bridge launcher or helper still running as pid 200"),
            ]
            for label, leaked_target, expected_error in leaked_cases:
                with self.subTest(case=label):
                    proc_dir = root / f"proc-{label}"
                    (proc_dir / "100").mkdir(parents=True)
                    os.symlink(candidate_exe, proc_dir / "100/exe")
                    (proc_dir / "200").mkdir()
                    os.symlink(leaked_target, proc_dir / "200/exe")
                    failed = self._run_no_running_helper(
                        proc_dir,
                        str(arc_root_raw),
                        retired_tag,
                        asset,
                        f"unit-test-{label}",
                    )
                    self.assertNotEqual(failed.returncode, 0, label)
                    self.assertEqual(failed.stdout, "", label)
                    self.assertIn("ACCEPTANCE FAILURE:", failed.stderr, label)
                    self.assertIn(expected_error, failed.stderr, label)

            proc_empty = root / "proc-empty"
            proc_empty.mkdir()
            empty_res = self._run_no_running_helper(
                proc_empty,
                str(arc_root_raw),
                retired_tag,
                asset,
                "unit-test-empty-proc",
            )
            self.assertNotEqual(empty_res.returncode, 0)
            self.assertIn("inspected zero readable process executables", empty_res.stderr)

            proc_kthreads = root / "proc-kthreads"
            (proc_kthreads / "2").mkdir(parents=True)
            (proc_kthreads / "self").mkdir()
            kthread_res = self._run_no_running_helper(
                proc_kthreads,
                str(arc_root_raw),
                retired_tag,
                asset,
                "unit-test-kthreads-only",
            )
            self.assertNotEqual(kthread_res.returncode, 0)
            self.assertIn("inspected zero readable process executables", kthread_res.stderr)

            if os.geteuid() != 0:
                proc_unreadable = root / "proc-unreadable"
                unreadable_pid = proc_unreadable / "300"
                unreadable_pid.mkdir(parents=True)
                os.symlink("/usr/bin/python3", unreadable_pid / "exe")
                os.chmod(unreadable_pid, 0o000)
                try:
                    unreadable_res = self._run_no_running_helper(
                        proc_unreadable,
                        str(arc_root_raw),
                        retired_tag,
                        asset,
                        "unit-test-unreadable-proc",
                    )
                finally:
                    os.chmod(unreadable_pid, 0o700)
                self.assertNotEqual(unreadable_res.returncode, 0)
                self.assertIn("inspected zero readable process executables", unreadable_res.stderr)

            missing_res = self._run_no_running_helper(
                root / "proc-missing",
                str(arc_root_raw),
                retired_tag,
                asset,
                "unit-test-missing-proc",
            )
            self.assertNotEqual(missing_res.returncode, 0)
            self.assertIn("is not an accessible directory", missing_res.stderr)

            bad_arg_cases = [
                ("empty_arc_root", "", retired_tag, asset, "ctx", "requires a non-empty arc_root"),
                ("missing_arc_root", str(root / "missing-arc"), retired_tag, asset, "ctx", "is not an existing directory"),
                ("root_arc_root", "/", retired_tag, asset, "ctx", "arc_root must not be /"),
                ("empty_retired_tag", str(arc_root_raw), "", asset, "ctx", "requires a non-empty retired_tag"),
                ("empty_binary_asset", str(arc_root_raw), retired_tag, "", "ctx", "requires a non-empty binary_asset"),
                ("empty_context", str(arc_root_raw), retired_tag, asset, "", "requires a non-empty context"),
            ]
            for label, bad_arc_root, bad_tag, bad_asset, bad_ctx, expected_error in bad_arg_cases:
                with self.subTest(case=label):
                    arg_res = self._run_no_running_helper(
                        proc_pass,
                        bad_arc_root,
                        bad_tag,
                        bad_asset,
                        bad_ctx,
                    )
                    self.assertNotEqual(arg_res.returncode, 0, label)
                    self.assertEqual(arg_res.stdout, "", label)
                    self.assertIn("ACCEPTANCE FAILURE:", arg_res.stderr, label)
                    self.assertIn(expected_error, arg_res.stderr, label)

    def test_log_line_count_handles_missing_empty_multiline_and_delta_slicing(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            missing = root / "missing.log"
            empty = root / "empty.log"
            empty.write_text("", encoding="utf-8")
            multi = root / "auto-update.log"
            multi.write_text("line-1\nline-2\nline-3\n", encoding="utf-8")
            first_delta = root / "first-delta.log"
            multi_delta = root / "multi-delta.log"
            env = {"PATH": os.environ.get("PATH", "/usr/bin:/bin")}
            snippet = (
                'source "$1"\n'
                'c_missing="$(log_line_count "$2")"\n'
                'printf \'first-entry\\n\' >> "$2"\n'
                'tail -n +"$((c_missing + 1))" "$2" > "$5"\n'
                'c_empty="$(log_line_count "$3")"\n'
                'c_before="$(log_line_count "$4")"\n'
                'printf \'line-4\\nline-5\\n\' >> "$4"\n'
                'c_after="$(log_line_count "$4")"\n'
                'tail -n +"$((c_before + 1))" "$4" > "$6"\n'
                'printf \'%s,%s,%s,%s\\n\' "$c_missing" "$c_empty" "$c_before" "$c_after"\n'
            )
            result = subprocess.run(
                [
                    "bash",
                    "-Eeuo",
                    "pipefail",
                    "-c",
                    snippet,
                    "log-line-count-test",
                    str(self.SCENARIO_PATH),
                    str(missing),
                    str(empty),
                    str(multi),
                    str(first_delta),
                    str(multi_delta),
                ],
                stdin=subprocess.DEVNULL,
                capture_output=True,
                text=True,
                env=env,
                timeout=15,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(result.stdout, "0,0,3,5\n")
            self.assertEqual(first_delta.read_text(encoding="utf-8"), "first-entry\n")
            self.assertEqual(multi_delta.read_text(encoding="utf-8"), "line-4\nline-5\n")


class PublishedCanaryWorkflowContractTests(unittest.TestCase):
    def workflow_job(self, workflow: str, name: str) -> str:
        match = re.search(
            rf"(?ms)^  {re.escape(name)}:\n(.*?)(?=^  [A-Za-z0-9_-]+:\n|\Z)",
            workflow,
        )
        self.assertIsNotNone(match, f"missing workflow job {name}")
        return match.group(0)

    def assert_published_canary_job(
        self,
        workflow: str,
        job_name: str,
        *,
        expected_scenario: str,
        expected_artifact_name: str,
        expected_evidence_dir: str,
        expected_upload_step_name: str,
    ) -> None:
        canary = self.workflow_job(workflow, job_name)
        self.assertIn("github.event_name == 'workflow_dispatch'", canary)
        self.assertIn("(inputs.published_bridge_tag != '' || inputs.expected_linux_sha256 != '')", canary)
        self.assertIn("runs-on: ubuntu-24.04", canary)
        self.assertNotIn("needs:", canary)
        self.assertNotIn("matrix:", canary)
        self.assertNotIn("cargo build", canary)
        self.assertNotIn("cargo test", canary)
        self.assertIn(
            "- uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1\n"
            "        with:\n"
            "          persist-credentials: false",
            canary,
        )
        self.assertIn(
            f"- name: {expected_upload_step_name}\n"
            "        if: always()\n"
            "        uses: actions/upload-artifact@043fb46d1a93c77aae656e7c1c64a875d1fc6a0a\n"
            "        with:\n"
            f"          name: {expected_artifact_name}\n"
            f"          path: {expected_evidence_dir}/",
            canary,
        )
        self.assertIn('sudo iptables -I OUTPUT -d "$ip" -j REJECT', canary)
        self.assertIn(f"ARC_BRIDGE_ACCEPTANCE_SCENARIO: {expected_scenario}", canary)
        self.assertIn('--expected-linux-sha256 "$EXPECTED_LINUX_SHA256"', canary)
        self.assertIn("--out-binary published/arc-node-linux-x86_64", canary)
        self.assertIn(f"--receipt {expected_evidence_dir}/published-asset.json", canary)
        self.assertIn(f"--error-out {expected_evidence_dir}/fetch-error.json", canary)
        self.assertIn(
            f"bash tests/legacy-bridge/headless-v07-acceptance.sh published/arc-node-linux-x86_64 {expected_evidence_dir}/headless",
            canary,
        )
        isolate_pos = canary.index('sudo iptables -I OUTPUT -d "$ip" -j REJECT')
        fetch_pos = canary.index("python3 tests/legacy-bridge/fetch_published_bridge_canary.py")
        accept_pos = canary.index("bash tests/legacy-bridge/headless-v07-acceptance.sh")
        self.assertLess(isolate_pos, fetch_pos)
        self.assertLess(fetch_pos, accept_pos)
        run_blocks = re.findall(r"(?ms)^        run: \|\n(.*?)(?=^      - |\Z)", canary)
        self.assertEqual(len(run_blocks), 3)
        for run_block in run_blocks:
            self.assertNotIn("${{ inputs.", run_block)

    def test_legacy_bridge_workflow_published_canary_boundaries(self):
        workflow = (REPO_ROOT / ".github/workflows/legacy-bridge.yml").read_text(encoding="utf-8")
        for required in (
            "published_bridge_tag:",
            "expected_linux_sha256:",
            "permissions:\n  contents: read",
            "'published-canary' || 'ci'",
            "cancel-in-progress: ${{ !(github.event_name == 'workflow_dispatch' && (inputs.published_bridge_tag != '' || inputs.expected_linux_sha256 != '')) }}",
            "tests/legacy-bridge/fetch_published_bridge_canary.py",
            "tests/legacy-bridge/test_published_bridge_canary.py",
            "python3 tests/legacy-bridge/test_published_bridge_canary.py -v",
        ):
            self.assertIn(required, workflow)

        for forbidden in (
            "contents: write",
            "${{ secrets.",
            "environment: release",
            "gh release create",
            "gh release edit",
        ):
            self.assertNotIn(forbidden, workflow)

        jobs_section = workflow[workflow.index("\njobs:\n") + len("\njobs:\n") :]
        discovered_jobs = set(re.findall(r"^  ([A-Za-z0-9_-]+):\n", jobs_section, re.MULTILINE))
        self.assertEqual(
            discovered_jobs,
            {
                "unit",
                "scripts",
                "build-linux",
                "headless-linux",
                "desktop-linux",
                "desktop-windows",
                "desktop-macos",
                "published-canary-linux",
                "published-canary-v0715-linux",
            },
        )
        for job_name in (
            "unit",
            "scripts",
            "build-linux",
            "headless-linux",
            "desktop-linux",
            "desktop-windows",
            "desktop-macos",
        ):
            block = self.workflow_job(workflow, job_name)
            self.assertIn(
                "inputs.published_bridge_tag == '' && inputs.expected_linux_sha256 == ''",
                block,
                job_name,
            )

        scripts_job = self.workflow_job(workflow, "scripts")
        self.assertIn("tests/legacy-bridge/headless-v0715-upgrade-scenario.sh", scripts_job)
        headless_job = self.workflow_job(workflow, "headless-linux")
        self.assertIn("scenario: [fresh, previous-bridge, previous-bridge-v0715]", headless_job)

        self.assert_published_canary_job(
            workflow,
            "published-canary-linux",
            expected_scenario="previous-bridge",
            expected_artifact_name="evidence-published-canary-linux",
            expected_evidence_dir="evidence/published-canary",
            expected_upload_step_name="Keep the published canary evidence",
        )
        self.assert_published_canary_job(
            workflow,
            "published-canary-v0715-linux",
            expected_scenario="previous-bridge-v0715",
            expected_artifact_name="evidence-published-canary-v0715-linux",
            expected_evidence_dir="evidence/published-canary-v0715",
            expected_upload_step_name="Keep the published v0.7.15 canary evidence",
        )


if __name__ == "__main__":
    unittest.main()
