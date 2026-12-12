import argparse
import gzip
import hashlib
import json
from dataclasses import asdict
from pathlib import Path
from typing import Any, Dict, List, Tuple

import lightgbm as lgb
import numpy as np
import pandas as pd

from arc_antirug import config
from arc_antirug.calibrate import Calibrator, Platt, select_calibrator
from arc_antirug.dataset import PHASES, SPLITS, active_rows, describe, split_rows
from arc_antirug.metrics import recall_threshold, top_share_threshold
from arc_antirug.onnx_export import build_model, explanation_trees
from arc_antirug.schema import FEATURES, HEADS

SEED = 1110
MAX_ROUNDS = 1500
PATIENCE = 75
SELECT_SHARE = 0.01
LEAVES = {"pregrad": 31, "postgrad": 15}
LEAF_ROWS = {"pregrad": 200, "postgrad": 100}
LEARNING_RATE = {"pregrad": 0.03, "postgrad": 0.02}


def parameters(phase: str, threads: int) -> Dict[str, Any]:
    return {
        "objective": "binary", "metric": "binary_logloss", "learning_rate": LEARNING_RATE[phase],
        "num_leaves": LEAVES[phase], "min_data_in_leaf": LEAF_ROWS[phase], "feature_fraction": 0.7,
        "bagging_fraction": 0.8, "bagging_freq": 1, "lambda_l2": 10.0, "max_bin": 255, "seed": SEED,
        "deterministic": True, "force_row_wise": True, "num_threads": threads, "verbosity": -1,
    }


def train_head(train: pd.DataFrame, valid: pd.DataFrame, target: str, phase: str, threads: int) -> lgb.Booster:
    fit = lgb.Dataset(train[FEATURES], train[target].astype("int8"))
    check = lgb.Dataset(valid[FEATURES], valid[target].astype("int8"), reference=fit)
    return lgb.train(parameters(phase, threads), fit, MAX_ROUNDS, valid_sets=[check], valid_names=["validation"],
                     callbacks=[lgb.early_stopping(PATIENCE, verbose=False), lgb.log_evaluation(100)])


def margin_of(booster: lgb.Booster, frame: pd.DataFrame, threads: int) -> np.ndarray:
    return np.asarray(booster.predict(frame[FEATURES], raw_score=True, num_threads=threads), dtype=np.float64)


def calibration_summary(calibrator: Calibrator) -> Dict[str, Any]:
    if isinstance(calibrator, Platt):
        return {"method": "platt", "slope": calibrator.slope, "intercept": calibrator.intercept}
    return {"method": "isotonic", "steps": len(calibrator.values)}


def gain_table(booster: lgb.Booster) -> List[Dict[str, float | str]]:
    gain = booster.feature_importance("gain")
    total = float(gain.sum()) or 1.0
    order = np.argsort(gain)[::-1]
    return [{"feature": FEATURES[i], "share": round(float(gain[i]) / total, 5)} for i in order]


def thresholds_for(phase: str, frame: pd.DataFrame, margins: Dict[str, np.ndarray]) -> Dict[str, Dict[str, float]]:
    result: Dict[str, Dict[str, float]] = {}
    for snapshot in PHASES[phase]:
        rows = (frame["snapshot"] == snapshot).to_numpy()
        target = frame["y_rug_4h"].to_numpy(dtype=np.float64)[rows]
        live = frame["live"].to_numpy(dtype=bool)[rows]
        result[snapshot] = {"reject_margin": recall_threshold(margins["rug"][rows], target),
                            "live_reject_margin": recall_threshold(margins["rug"][rows][live], target[live])}
        for name in HEADS[phase]:
            if name != "rug":
                result[snapshot][f"{name}_select_margin"] = top_share_threshold(margins[name][rows], SELECT_SHARE)
    return result


def train_phase(folder: Path, out: Path, phase: str, threads: int) -> Dict[str, Any]:
    train, valid, calibration = (split_rows(folder, split, phase) for split in SPLITS[:3])
    fit_train, fit_valid, fit_calibration = (active_rows(frame, phase) for frame in (train, valid, calibration))
    print(f"{phase} train={len(fit_train)} validation={len(fit_valid)} calibration={len(fit_calibration)}", flush=True)
    when = fit_calibration["cut"].to_numpy(dtype=np.float64)
    heads: List[Tuple[str, Dict[str, Any], Calibrator]] = []
    margins: Dict[str, np.ndarray] = {}
    summary: Dict[str, Any] = {"splits": describe(folder, phase), "heads": {}}
    for name, target in HEADS[phase].items():
        booster = train_head(fit_train, fit_valid, target, phase, threads)
        margins[name] = margin_of(booster, calibration, threads)
        calibrator = select_calibrator(margin_of(booster, fit_calibration, threads),
                                       fit_calibration[target].to_numpy(dtype=np.float64), when)
        dump = booster.dump_model(num_iteration=booster.best_iteration)
        heads.append((name, dump, calibrator))
        booster.save_model(str(out / f"{phase}_{name}.txt"), num_iteration=booster.best_iteration)
        summary["heads"][name] = {"trees": booster.best_iteration, "calibration": calibration_summary(calibrator),
                                  "gain": gain_table(booster)}
        print(f"{phase} {name} trees={booster.best_iteration} {calibration_summary(calibrator)}", flush=True)
    summary["thresholds"] = thresholds_for(phase, calibration, margins)
    metadata = {"phase": phase, "snapshots": PHASES[phase], "thresholds": summary["thresholds"],
                "source_revision": config.SOURCE_REVISION, "horizon_seconds": config.HORIZON,
                "insider_gate": asdict(config.INSIDER_GATE)}
    model = build_model(phase, heads, metadata)
    (out / f"{phase}.onnx").write_bytes(model.SerializeToString(deterministic=True))
    explain = {"features": FEATURES, "heads": {name: explanation_trees(dump) for name, dump, _ in heads}}
    with gzip.GzipFile(out / f"{phase}.explain.json.gz", "wb", mtime=0) as handle:
        handle.write(json.dumps(explain, separators=(",", ":")).encode())
    return summary


def write_manifest(out: Path, summary: Dict[str, Any]) -> None:
    artifacts = {}
    for phase in PHASES:
        for name in (f"{phase}.onnx", f"{phase}.explain.json.gz"):
            content = (out / name).read_bytes()
            artifacts[name] = {"bytes": len(content), "sha256": hashlib.sha256(content).hexdigest()}
    manifest = {"version": "2.0.0", "features": FEATURES, "artifacts": artifacts,
                "thresholds": {phase: summary[phase]["thresholds"] for phase in PHASES},
                "insider_gate": asdict(config.INSIDER_GATE),
                "live_rule": {"min_curve_buyers": config.LIVE_MIN_BUYERS,
                              "min_curve_liquidity_usd": config.LIVE_MIN_LIQUIDITY_USD,
                              "min_pool_liquidity_usd": config.LABELS.liquidity_floor_usd},
                "training_data": {"repo": config.SOURCE_REPO, "revision": config.SOURCE_REVISION,
                                  "license": "CC-BY-4.0",
                                  "credit": "Data provided by [Slink21]. Pumpfun Solana Dataset (2026)."}}
    (out / "manifest.json").write_text(json.dumps(manifest, indent=1) + "\n")


def main() -> None:
    parser = argparse.ArgumentParser(prog="arc_antirug.train")
    parser.add_argument("--dataset", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--threads", type=int, default=2)
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)
    summary = {phase: train_phase(args.dataset, args.out, phase, args.threads) for phase in PHASES}
    (args.out / "training_summary.json").write_text(json.dumps(summary, indent=1) + "\n")
    write_manifest(args.out, summary)


if __name__ == "__main__":
    main()
