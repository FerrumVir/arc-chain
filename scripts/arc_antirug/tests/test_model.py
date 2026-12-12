import os
import sys
import unittest

import lightgbm as lgb
import numpy as np
import onnxruntime as ort

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(os.path.dirname(HERE)))

from arc_antirug.calibrate import Platt, fit_platt, floor_float32, quantile_shift, sigmoid  # noqa: E402
from arc_antirug.collect import classify, retry_delay  # noqa: E402
from arc_antirug.dataset import SPLITS  # noqa: E402
from arc_antirug.build import day_window  # noqa: E402
from arc_antirug.graph import wallet_risk  # noqa: E402
from arc_antirug.metrics import day_block_interval, recall_threshold, rejection_metrics  # noqa: E402
from arc_antirug.onnx_export import build_model  # noqa: E402
from arc_antirug.schema import EVENTS, FEATURES, HAZARDS, SURVIVAL  # noqa: E402


def toy_features(missing: bool) -> np.ndarray:
    generator = np.random.default_rng(7)
    features = generator.normal(size=(4_000, len(FEATURES))).astype(np.float32)
    features[:, 5] = np.round(features[:, 5])
    if missing:
        features[generator.random(features.shape) < 0.2] = np.nan
    return features


def toy_booster(features: np.ndarray, column: int, objective: str = "binary") -> lgb.Booster:
    filled = np.nan_to_num(features)
    target = (filled[:, column] + filled[:, 5] > 0).astype(int)
    options = {"objective": objective, "num_leaves": 15, "verbosity": -1, "num_threads": 1, "seed": 1, "alpha": 0.8}
    return lgb.train(options, lgb.Dataset(features, target), 40)


class ModelTest(unittest.TestCase):
    def assert_parity(self, trained: np.ndarray, probe: np.ndarray) -> None:
        boosters = {head.name: toy_booster(trained, index) for index, head in enumerate(EVENTS["pregrad"])}
        drawdown = toy_booster(trained, 9, "quantile")
        calibrator = Platt(1.3, -0.2)
        model = build_model("pregrad", [(name, b.dump_model(), calibrator) for name, b in boosters.items()],
                            (drawdown.dump_model(), 0.05), {"phase": "pregrad"})
        session = ort.InferenceSession(model.SerializeToString(), providers=["CPUExecutionProvider"])
        names = [output.name for output in session.get_outputs()]
        scores = {name: value.ravel() for name, value in zip(names, session.run(names, {"features": probe}))}
        survive = np.ones(len(probe))
        for name, booster in boosters.items():
            expected = calibrator.apply(np.asarray(booster.predict(probe, raw_score=True)))
            np.testing.assert_allclose(scores[name], expected, atol=1e-5)
        for head, name in zip(HAZARDS, SURVIVAL):
            survive = survive * (1 - scores[head.name].astype(float))
            np.testing.assert_allclose(scores[name], survive, atol=1e-6)
        curve = np.stack([scores[name] for name in SURVIVAL])
        self.assertTrue((np.diff(curve, axis=0) <= 0).all())
        bound = np.clip(np.asarray(drawdown.predict(probe)) + 0.05, 0, 1)
        np.testing.assert_allclose(scores["q_mdd_4h"], bound, atol=1e-5)

    def test_onnx_matches_lightgbm_with_missing_values(self) -> None:
        features = toy_features(missing=True)
        self.assert_parity(features, features)

    def test_onnx_matches_lightgbm_when_training_had_no_missing_values(self) -> None:
        features = toy_features(missing=False)
        probe = features.copy()
        probe[::3, 0] = np.nan
        self.assert_parity(features, probe)

    def test_thresholds_round_towards_the_same_decision(self) -> None:
        for value in (0.1, 1 / 3, -0.1, 1e300, -1e300):
            rounded = floor_float32(value)
            self.assertTrue(np.isfinite(np.float32(rounded)))
            self.assertLessEqual(rounded, max(value, -float(np.finfo(np.float32).max)))

    def test_calibration_recovers_known_probabilities(self) -> None:
        generator = np.random.default_rng(3)
        margin = generator.normal(size=50_000)
        target = (generator.random(50_000) < sigmoid(margin * 2 - 1)).astype(float)
        fitted = fit_platt(margin, target)
        self.assertAlmostEqual(fitted.slope, 2.0, delta=0.1)
        self.assertAlmostEqual(fitted.intercept, -1.0, delta=0.1)

    def test_quantile_shift_restores_coverage(self) -> None:
        observed = np.random.default_rng(5).normal(size=10_000)
        shift = quantile_shift(np.zeros(10_000), observed, 0.8)
        self.assertAlmostEqual(float((observed <= shift).mean()), 0.8, places=3)

    def test_splits_keep_a_full_day_between_them(self) -> None:
        for earlier, later in zip(SPLITS, SPLITS[1:]):
            self.assertGreaterEqual(day_window(later.first_day)[0] - day_window(earlier.last_day)[1], 86_400)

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
