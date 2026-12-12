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
from arc_antirug.calibrate import Platt, fit_platt, quantile_shift
from arc_antirug.dataset import PHASES, SPLITS, at_risk, describe, fitting_rows, split_rows
from arc_antirug.metrics import TARGET_RECALL, recall_threshold
from arc_antirug.onnx_export import build_model, explanation_trees
from arc_antirug.schema import DRAWDOWN, EVENTS, FEATURES, SINGLE, VERDICT_HAZARDS, Head

SEED = 1110
MAX_ROUNDS = 1500
PATIENCE = 75
DRAWDOWN_ALPHA = 0.80
LEAVES = {"pregrad": 31, "postgrad": 15}
LEAF_ROWS = {"pregrad": 200, "postgrad": 100}
LEAF_SHARE = 0.02
MIN_CALIBRATION_ROWS = 30
MIN_TRAINING_ROWS = 400
IDENTITY = Platt(1.0, 0.0)
LEARNING_RATE = {"pregrad": 0.03, "postgrad": 0.02}

Fold = Tuple[pd.DataFrame, pd.DataFrame, pd.DataFrame]


def parameters(phase: str, rows: int, threads: int) -> Dict[str, Any]:
    return {
        "objective": "binary", "metric": "binary_logloss", "learning_rate": LEARNING_RATE[phase],
        "num_leaves": LEAVES[phase], "min_data_in_leaf": min(LEAF_ROWS[phase], max(20, int(LEAF_SHARE * rows))),
        "feature_fraction": 0.7, "bagging_fraction": 0.8, "bagging_freq": 1, "lambda_l2": 10.0, "max_bin": 255,
        "seed": SEED, "deterministic": True, "force_row_wise": True, "num_threads": threads, "verbosity": -1,
    }


def fit(train: pd.DataFrame, valid: pd.DataFrame, target: str, options: Dict[str, Any]) -> lgb.Booster:
    fitting = lgb.Dataset(train[FEATURES], train[target], weight=train["weight"])
    checking = lgb.Dataset(valid[FEATURES], valid[target], weight=valid["weight"], reference=fitting)
    return lgb.train(options, fitting, MAX_ROUNDS, valid_sets=[checking], valid_names=["validation"],
                     callbacks=[lgb.early_stopping(PATIENCE, verbose=False)])


def predict(booster: lgb.Booster, frame: pd.DataFrame, threads: int) -> np.ndarray:
    return np.asarray(booster.predict(frame[FEATURES], raw_score=True, num_threads=threads), dtype=np.float64)


def gain_table(booster: lgb.Booster) -> List[Dict[str, float | str]]:
    gain = booster.feature_importance("gain")
    total = float(gain.sum()) or 1.0
    order = np.argsort(gain, kind="stable")[::-1]
    return [{"feature": FEATURES[i], "share": round(float(gain[i]) / total, 5)} for i in order]


def calibrate(margin: np.ndarray, target: np.ndarray) -> Platt:
    enough = min(target.sum(), len(target) - target.sum()) >= MIN_CALIBRATION_ROWS
    return fit_platt(margin, target) if enough else IDENTITY


def train_event(fold: Fold, head: Head, phase: str, threads: int) -> Tuple[lgb.Booster, Platt, Dict[str, Any]]:
    train, valid, calibration = (frame[at_risk(frame, head)] for frame in fold)
    learnable = len(train) >= MIN_TRAINING_ROWS
    options = parameters(phase, len(train), threads)
    booster = fit(train, valid, head.target, options if learnable else {**options, "min_data_in_leaf": len(train)})
    calibration = calibration[calibration["active"]]
    margin = predict(booster, calibration, threads)
    target = calibration[head.target].to_numpy(dtype=np.float64)
    calibrator = calibrate(margin, target) if learnable else IDENTITY
    summary = {"trees": booster.best_iteration, "base_rate_only": not learnable,
               "calibration": asdict(calibrator), "train_rows": len(train),
               "train_events": int(train[head.target].sum()), "calibration_rows": len(calibration),
               "gain": gain_table(booster)}
    print(f"{phase} {head.name} rows={len(train)} trees={booster.best_iteration}", flush=True)
    return booster, calibrator, summary


def train_drawdown(fold: Fold, phase: str, threads: int) -> Tuple[lgb.Booster, float, Dict[str, Any]]:
    train, valid, calibration = (frame[frame["active"]] for frame in fold)
    options = {**parameters(phase, len(train), threads), "objective": "quantile", "metric": "quantile",
               "alpha": DRAWDOWN_ALPHA}
    booster = fit(train, valid, DRAWDOWN.target, options)
    shift = quantile_shift(predict(booster, calibration, threads),
                           calibration[DRAWDOWN.target].to_numpy(dtype=np.float64), DRAWDOWN_ALPHA)
    print(f"{phase} {DRAWDOWN.name} rows={len(train)} trees={booster.best_iteration} shift={shift:.4f}", flush=True)
    return booster, shift, {"trees": booster.best_iteration, "alpha": DRAWDOWN_ALPHA, "shift": shift,
                            "train_rows": len(train), "gain": gain_table(booster)}


def risk_score(hazards: Dict[str, np.ndarray]) -> np.ndarray:
    survive = np.ones_like(hazards[VERDICT_HAZARDS[0].name])
    for head in VERDICT_HAZARDS:
        survive = survive * (np.float32(1) - hazards[head.name].astype(np.float32))
    return -survive.astype(np.float64)


def thresholds_for(phase: str, frame: pd.DataFrame, risk: np.ndarray) -> Dict[str, Dict[str, float]]:
    result: Dict[str, Dict[str, float]] = {}
    for snapshot in PHASES[phase]:
        rows = (frame["snapshot"] == snapshot).to_numpy()
        target = frame["y_rug_4h"].to_numpy(dtype=np.float64)[rows]
        live = frame["live"].to_numpy(dtype=bool)[rows]
        result[snapshot] = {"reject_survive_4h": -recall_threshold(risk[rows], target),
                            "live_reject_survive_4h": -recall_threshold(risk[rows][live], target[live])}
    return result


def train_phase(folder: Path, out: Path, phase: str, threads: int) -> Dict[str, Any]:
    train, valid, calibration = (split_rows(folder, split, phase) for split in SPLITS[:3])
    fold = (fitting_rows(train, phase), fitting_rows(valid, phase), fitting_rows(calibration, phase))
    summary: Dict[str, Any] = {"splits": describe(folder, phase), "heads": {}}
    events: List[Tuple[str, Dict[str, Any], Platt]] = []
    hazards: Dict[str, np.ndarray] = {}
    for head in EVENTS[phase] + (SINGLE,):
        booster, calibrator, details = train_event(fold, head, phase, threads)
        booster.save_model(str(out / f"{phase}_{head.name}.txt"), num_iteration=booster.best_iteration)
        summary["heads"][head.name] = details
        if head is not SINGLE:
            events.append((head.name, booster.dump_model(num_iteration=booster.best_iteration), calibrator))
            hazards[head.name] = calibrator.apply(predict(booster, calibration, threads))
    booster, shift, details = train_drawdown(fold, phase, threads)
    booster.save_model(str(out / f"{phase}_{DRAWDOWN.name}.txt"), num_iteration=booster.best_iteration)
    summary["heads"][DRAWDOWN.name] = details
    summary["thresholds"] = thresholds_for(phase, calibration, risk_score(hazards))
    metadata = {"phase": phase, "snapshots": PHASES[phase], "thresholds": summary["thresholds"],
                "target_recall": TARGET_RECALL, "source_revision": config.SOURCE_REVISION,
                "horizons": dict(config.HORIZONS), "insider_gate": asdict(config.INSIDER_GATE)}
    model = build_model(phase, events, (booster.dump_model(num_iteration=booster.best_iteration), shift), metadata)
    (out / f"{phase}.onnx").write_bytes(model.SerializeToString(deterministic=True))
    verdict = {head.name for head in VERDICT_HAZARDS}
    explain = {"features": FEATURES,
               "heads": {name: explanation_trees(dump) for name, dump, _ in events if name in verdict}}
    with gzip.GzipFile(out / f"{phase}.explain.json.gz", "wb", mtime=0) as handle:
        handle.write(json.dumps(explain, separators=(",", ":")).encode())
    return summary


def write_manifest(out: Path, summary: Dict[str, Any]) -> None:
    artifacts = {}
    for phase in PHASES:
        for name in (f"{phase}.onnx", f"{phase}.explain.json.gz"):
            content = (out / name).read_bytes()
            artifacts[name] = {"bytes": len(content), "sha256": hashlib.sha256(content).hexdigest()}
    manifest = {"version": "2.1.0", "features": FEATURES, "artifacts": artifacts,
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
