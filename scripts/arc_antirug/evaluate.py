import argparse
import hashlib
import json
from pathlib import Path
from typing import Any, Dict, Tuple

import lightgbm as lgb
import matplotlib
import numpy as np
import onnxruntime as ort
import pandas as pd

from arc_antirug import config
from arc_antirug.calibrate import Platt
from arc_antirug.dataset import PHASES, SPLITS, Split, at_risk, split_rows
from arc_antirug.metrics import (Metrics, curve_points, day_block_interval, head_metrics, reliability,
                                 rejection_metrics)
from arc_antirug.reserves import verify_reserves
from arc_antirug.schema import DRAWDOWN, EVENTS, FEATURES, HAZARDS, SINGLE, SURVIVAL

matplotlib.use("Agg")
import matplotlib.pyplot as plt  # noqa: E402

EXTERNAL = Split("external", config.EXTERNAL_DAY, config.EXTERNAL_DAY)
BASELINES: Tuple[Tuple[str, float], ...] = (("liquidity_usd", -1.0), ("mcap_usd", -1.0), ("distinct_buyers", -1.0),
                                            ("top10_share", 1.0), ("creator_prior_rug_rate", 1.0))
Scores = Dict[str, np.ndarray]
Report = Dict[str, Any]


def session(path: Path) -> ort.InferenceSession:
    options = ort.SessionOptions()
    options.intra_op_num_threads = 1
    options.inter_op_num_threads = 1
    return ort.InferenceSession(str(path), options, providers=["CPUExecutionProvider"])


def onnx_scores(model: ort.InferenceSession, frame: pd.DataFrame) -> Scores:
    features = frame[FEATURES].to_numpy(dtype=np.float32)
    names = [output.name for output in model.get_outputs()]
    chunks = [model.run(names, {"features": features[i:i + 50_000]}) for i in range(0, len(features), 50_000)]
    return {name: np.concatenate([chunk[i] for chunk in chunks]).ravel().astype(np.float64)
            for i, name in enumerate(names)}


def single_scores(models: Path, summary: Report, phase: str, frame: pd.DataFrame) -> np.ndarray:
    booster = lgb.Booster(model_file=str(models / f"{phase}_{SINGLE.name}.txt"))
    calibrator = Platt(**summary[phase]["heads"][SINGLE.name]["calibration"])
    return calibrator.apply(np.asarray(booster.predict(frame[FEATURES], raw_score=True, num_threads=2)))


def values(frame: pd.DataFrame, name: str) -> np.ndarray:
    return frame[name].to_numpy(dtype=np.float64)


def best_baseline(frame: pd.DataFrame, target: np.ndarray) -> Dict[str, Any]:
    ranked = []
    for name, sign in BASELINES:
        score = sign * values(frame.fillna({name: frame[name].median()}), name)
        ranked.append((head_metrics(np.full(len(score), target.mean()), score, target).get("roc_auc") or 0.0, name))
    auc, name = max(ranked)
    return {"feature": name, "roc_auc": auc}


def rejection_report(frame: pd.DataFrame, scores: Scores, rows: np.ndarray, cut: float) -> Report:
    part = frame[rows]
    if len(part) == 0:
        return {"rows": 0}
    rug, risk = values(part, "y_rug_4h"), -scores["survive_4h"][rows]
    rejected = risk >= -cut
    days = part["cut"].to_numpy(dtype=np.int64) // config.DAY
    return {"rows": len(part), "ranking": head_metrics(1 + risk, risk, rug),
            "frozen": rejection_metrics(risk, rug, -cut),
            "precision_interval": day_block_interval(rug, rejected.astype(np.float64), days),
            "baseline": best_baseline(part, rug)}


def head_reports(frame: pd.DataFrame, scores: Scores, rows: np.ndarray, phase: str) -> Dict[str, Metrics]:
    result: Dict[str, Metrics] = {}
    for head in EVENTS[phase]:
        keep = rows & at_risk(frame, head)
        predicted = scores[head.name][keep]
        result[head.name] = head_metrics(predicted, predicted, values(frame[keep], head.target))
    return result


def survival_reports(frame: pd.DataFrame, scores: Scores, rows: np.ndarray) -> Dict[str, Metrics]:
    result: Dict[str, Metrics] = {}
    for head, name in zip(HAZARDS, SURVIVAL):
        keep = rows & frame[head.target].notna().to_numpy()
        predicted = scores[name][keep]
        result[name] = head_metrics(predicted, predicted, 1 - values(frame[keep], head.target))
    return result


def drawdown_report(frame: pd.DataFrame, scores: Scores, rows: np.ndarray) -> Report:
    observed, bound = values(frame[rows], DRAWDOWN.target), scores[DRAWDOWN.name][rows]
    if len(observed) == 0:
        return {"rows": 0}
    return {"rows": len(observed), "covered": float((observed <= bound).mean()), "median_bound": float(np.median(bound)),
            "median_observed": float(np.median(observed)),
            "bound_below_half": float((bound < 0.5).mean()),
            "covered_when_bound_below_half": float((observed <= bound)[bound < 0.5].mean()) if (bound < 0.5).any()
            else None}


def ablation_report(frame: pd.DataFrame, scores: Scores, single: np.ndarray, rows: np.ndarray) -> Report:
    early = values(frame[rows], "fail_15m")
    multi_risk, single_risk = scores["h_15m"][rows], single[rows]
    keep = rows & frame["fail_24h"].notna().to_numpy()
    alive = 1 - values(frame[keep], "fail_24h")
    return {"rug_0_15m": {"multi_horizon": head_metrics(multi_risk, multi_risk, early),
                          "single_4h": head_metrics(single_risk, single_risk, early)},
            "survival_24h": {"multi_horizon": head_metrics(scores["survive_24h"][keep], scores["survive_24h"][keep], alive),
                             "single_4h": head_metrics(1 - single[keep], 1 - single[keep], alive)}}


def failure_after_4h(frame: pd.DataFrame, rows: np.ndarray) -> Report:
    part = frame[rows & at_risk(frame, HAZARDS[3])]
    controlled = part["insider_control"].to_numpy(dtype=bool)
    result: Report = {}
    for name, inside in (("insider_controlled", controlled), ("not_controlled", ~controlled)):
        failed = values(part[inside], "fail_24h")
        result[name] = {"alive_at_4h": len(failed), "failed_by_24h": float(failed.mean()) if len(failed) else None}
    return result


def policy_report(frame: pd.DataFrame, scores: Scores, rows: np.ndarray, cut: float) -> Report:
    known = rows & frame["fail_24h"].notna().to_numpy()
    part = frame[known]
    alive = 1 - values(part, "fail_24h")
    kept = (scores["survive_4h"][known] > cut) & ~part["insider_control"].to_numpy(dtype=bool)
    return {"rows": len(part), "kept": int(kept.sum()), "alive_24h_before": float(alive.mean()) if len(alive) else None,
            "alive_24h_after": float(alive[kept].mean()) if kept.any() else None}


def evaluate_split(folder: Path, split: Split, phase: str, models: Path,
                   summary: Report) -> Tuple[Report, pd.DataFrame, Scores]:
    frame = split_rows(folder, split, phase)
    scores = onnx_scores(session(models / f"{phase}.onnx"), frame)
    single = single_scores(models, summary, phase, frame)
    report: Report = {}
    for snapshot in PHASES[phase]:
        rows = (frame["snapshot"] == snapshot).to_numpy()
        live = rows & frame["live"].to_numpy(dtype=bool)
        cuts = summary[phase]["thresholds"][snapshot]
        report[snapshot] = {
            "rejection": {"all": rejection_report(frame, scores, rows, cuts["reject_survive_4h"]),
                          "live": rejection_report(frame, scores, live, cuts["live_reject_survive_4h"])},
            "heads": {"all": head_reports(frame, scores, rows, phase), "live": head_reports(frame, scores, live, phase)},
            "survival": {"all": survival_reports(frame, scores, rows), "live": survival_reports(frame, scores, live)},
            "drawdown": {"all": drawdown_report(frame, scores, rows), "live": drawdown_report(frame, scores, live)},
            "ablation": {"all": ablation_report(frame, scores, single, rows),
                         "live": ablation_report(frame, scores, single, live)},
            "policy": policy_report(frame, scores, rows, cuts["reject_survive_4h"]),
            "failure_after_4h": failure_after_4h(frame, rows)}
    return report, frame, scores


def mayhem_report(folder: Path, split: Split, models: Path, summary: Report) -> Report:
    frame = split_rows(folder, split, "postgrad", micro_pools=True)
    scores = onnx_scores(session(models / "postgrad.onnx"), frame)
    result: Report = {}
    for snapshot in PHASES["postgrad"]:
        rows = (frame["snapshot"] == snapshot).to_numpy()
        cut = summary["postgrad"]["thresholds"][snapshot]["reject_survive_4h"]
        result[snapshot] = {"rows": int(rows.sum()), "mayhem_share": float(frame["is_mayhem_mode"][rows].mean()),
                            "rug_rate": float(frame["y_rug_4h"][rows].mean()),
                            "median_liquidity_usd": float(frame["liquidity_usd"][rows].median()),
                            "rejected_by_model": float((scores["survive_4h"][rows] <= cut).mean())}
    return result


def parity(models: Path, phase: str, frame: pd.DataFrame, scores: Scores, summary: Report) -> Report:
    result: Report = {"rows": len(frame)}
    for head in EVENTS[phase]:
        booster = lgb.Booster(model_file=str(models / f"{phase}_{head.name}.txt"))
        calibrator = Platt(**summary[phase]["heads"][head.name]["calibration"])
        expected = calibrator.apply(np.asarray(booster.predict(frame[FEATURES], raw_score=True, num_threads=2)))
        result[f"{head.name}_max_error"] = float(np.abs(expected - scores[head.name]).max())
    curves = np.stack([scores[name] for name in SURVIVAL])
    result["survival_never_rises"] = bool((np.diff(curves, axis=0) <= 0).all())
    model = session(models / f"{phase}.onnx")
    digests = {hashlib.sha256(b"".join(v.tobytes() for v in onnx_scores(model, frame.head(5_000)).values())).hexdigest()
               for _ in range(5)}
    return {**result, "identical_repeat_runs": len(digests) == 1}


def plot_phase(frame: pd.DataFrame, scores: Scores, phase: str, target: Path) -> None:
    figure, (finding, calibration) = plt.subplots(1, 2, figsize=(11.5, 4.8))
    for snapshot in PHASES[phase]:
        rows = (frame["snapshot"] == snapshot).to_numpy()
        good = 1 - values(frame[rows], "y_rug_4h")
        points = curve_points(scores["survive_4h"][rows], good)
        finding.plot(points["recall"], points["precision"], label=f"{snapshot} (base {good.mean():.2%})")
    live = frame["live"].to_numpy(dtype=bool)
    for head, name in zip(HAZARDS, SURVIVAL):
        rows = live & frame[head.target].notna().to_numpy()
        calibration.plot(*reliability(scores[name][rows], 1 - values(frame[rows], head.target)), marker="o",
                         label=name.replace("_", " "))
    calibration.plot([0, 1], [0, 1], color="grey", linestyle="--", linewidth=1)
    finding.set(title="Finding the tokens that are not rugs at 4h", xlabel="Recall", ylabel="Precision")
    calibration.set(title="Survival calibration by horizon, live tokens", xlabel="Predicted survival",
                    ylabel="Observed survival")
    for axis in (finding, calibration):
        axis.legend(fontsize=8)
        axis.grid(alpha=0.25)
    figure.suptitle(f"{phase}: out-of-time test {SPLITS[3].first_day} to {SPLITS[3].last_day}")
    figure.tight_layout()
    figure.savefig(target, dpi=130)
    plt.close(figure)


def main() -> None:
    parser = argparse.ArgumentParser(prog="arc_antirug.evaluate")
    for name in ("dataset", "external", "external-data", "models", "out"):
        parser.add_argument(f"--{name}", type=Path, required=True)
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)
    summary = json.loads((args.models / "training_summary.json").read_text())
    report: Report = {"reserves": verify_reserves(args.external_data),
                      "micro_pools": mayhem_report(args.dataset, SPLITS[3], args.models, summary)}
    for phase in PHASES:
        test, frame, scores = evaluate_split(args.dataset, SPLITS[3], phase, args.models, summary)
        external, _, _ = evaluate_split(args.external, EXTERNAL, phase, args.models, summary)
        report[phase] = {"test": test, "external": external,
                         "parity": parity(args.models, phase, frame, scores, summary)}
        plot_phase(frame, scores, phase, args.out / f"{phase}.png")
    (args.out / "evaluation.json").write_text(json.dumps(report, indent=1) + "\n")


if __name__ == "__main__":
    main()
