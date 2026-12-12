import os
import sys
import unittest

import lightgbm as lgb
import numpy as np
import onnxruntime as ort

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(os.path.dirname(HERE)))

from arc_antirug.calibrate import (IsotonicSteps, Platt, fit_isotonic, floor_float32,  # noqa: E402
                                   select_calibrator, sigmoid)
from arc_antirug.collect import classify, retry_delay  # noqa: E402
from arc_antirug.graph import wallet_risk  # noqa: E402
from arc_antirug.metrics import day_block_interval, recall_threshold, rejection_metrics  # noqa: E402
from arc_antirug.onnx_export import build_model  # noqa: E402
from arc_antirug.schema import FEATURES  # noqa: E402


def toy_booster(missing: bool) -> tuple[lgb.Booster, np.ndarray]:
    generator = np.random.default_rng(7)
    features = generator.normal(size=(4_000, len(FEATURES))).astype(np.float32)
    features[:, 5] = np.round(features[:, 5])
    target = (features[:, 0] + features[:, 5] > 0).astype(int)
    if missing:
        features[generator.random(features.shape) < 0.2] = np.nan
    options = {"objective": "binary", "num_leaves": 15, "verbosity": -1, "num_threads": 1, "seed": 1}
    return lgb.train(options, lgb.Dataset(features, target), 40), features


class ModelTest(unittest.TestCase):
    def assert_parity(self, booster: lgb.Booster, features: np.ndarray) -> None:
        calibrators = (Platt(1.3, -0.2), IsotonicSteps(np.array([-1.0, 0.5]), np.array([0.1, 0.4, 0.9])))
        for calibrator in calibrators:
            model = build_model("pregrad", [("rug", booster.dump_model(), calibrator)], {"phase": "pregrad"})
            session = ort.InferenceSession(model.SerializeToString(), providers=["CPUExecutionProvider"])
            margin, probability = session.run(["rug_margin", "rug_probability"], {"features": features})
            expected = np.asarray(booster.predict(features, raw_score=True))
            np.testing.assert_allclose(margin.ravel(), expected, atol=1e-5)
            np.testing.assert_allclose(probability.ravel(), calibrator.apply(margin.ravel().astype(float)), atol=1e-6)

    def test_onnx_matches_lightgbm_with_missing_values(self) -> None:
        self.assert_parity(*toy_booster(missing=True))

    def test_onnx_matches_lightgbm_when_training_had_no_missing_values(self) -> None:
        booster, features = toy_booster(missing=False)
        probe = features.copy()
        probe[::3, 0] = np.nan
        self.assert_parity(booster, probe)

    def test_thresholds_round_towards_the_same_decision(self) -> None:
        for value in (0.1, 1 / 3, -0.1, 1e300, -1e300):
            rounded = floor_float32(value)
            self.assertTrue(np.isfinite(np.float32(rounded)))
            self.assertLessEqual(np.float32(rounded), max(value, -float(np.finfo(np.float32).max)))

    def test_isotonic_is_monotonic_and_calibrated(self) -> None:
        generator = np.random.default_rng(3)
        margin = generator.normal(size=20_000)
        target = (generator.random(20_000) < sigmoid(margin * 2 - 1)).astype(float)
        steps = fit_isotonic(margin, target)
        self.assertTrue(np.all(np.diff(steps.values) > 0))
        self.assertAlmostEqual(float(steps.apply(margin).mean()), float(target.mean()), places=2)
        self.assertIsInstance(select_calibrator(margin, target, np.arange(20_000.0)), (Platt, IsotonicSteps))

    def test_pagerank_separates_rug_rings(self) -> None:
        mints = np.array([1, 1, 2, 2, 3, 3, 4, 4], dtype=np.uint64)
        wallets = np.array([10, 11, 10, 12, 20, 21, 20, 22], dtype=np.uint64)
        risk = wallet_risk(mints, wallets, np.ones(8), np.array([1], dtype=np.uint64))
        assert risk is not None
        score = dict(zip(risk.wallet.tolist(), risk.risk.tolist()))
        self.assertGreater(score[11], score[12])
        self.assertGreater(score[12], score[22])
        self.assertIsNone(wallet_risk(mints, wallets, np.ones(8), np.array([99], dtype=np.uint64)))

    def test_rejection_metrics_expose_the_trivial_baseline(self) -> None:
        margin, rug = np.array([4.0, 3.0, 2.0, 1.0, 0.0]), np.array([1.0, 1.0, 1.0, 1.0, 0.0])
        threshold = recall_threshold(margin, rug, 0.75)
        report = rejection_metrics(margin, rug, threshold)
        self.assertEqual((report["precision"], report["recall"]), (1.0, 0.75))
        self.assertEqual(report["precision_if_rejecting_everything"], 0.8)
        self.assertEqual(report["good_rate_after"], 0.5)

    def test_day_block_interval_brackets_the_mean(self) -> None:
        days = np.repeat(np.arange(10), 100)
        values = (np.arange(1_000) % 4 == 0).astype(float)
        interval = day_block_interval(values, np.ones(1_000), days)
        assert interval is not None
        self.assertLessEqual(interval["low"], 0.25)
        self.assertGreaterEqual(interval["high"], 0.25)

    def test_collector_groups_files_and_honours_retry_after(self) -> None:
        listing = [{"type": "file", "path": "p/2026/trade/trade_2.parquet", "size": 1},
                   {"type": "file", "path": "p/2026/trade/trade_1.parquet", "size": 1},
                   {"type": "directory", "path": "p/2026/trade", "size": 0},
                   {"type": "file", "path": "README.md", "size": 1}]
        self.assertEqual([f["path"][-9:-8] for f in classify(listing)["trade"]], ["1", "2"])
        self.assertEqual(retry_delay({"Retry-After": "79"}, 0), 81)
        self.assertEqual(retry_delay({}, 1), 10)


if __name__ == "__main__":
    unittest.main()
