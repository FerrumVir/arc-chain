import argparse
import hashlib
import json
from pathlib import Path
from typing import Any, Dict, List, Tuple

import duckdb
import lightgbm as lgb
import matplotlib
import numpy as np
import onnxruntime as ort
import pandas as pd

from arc_antirug import config
from arc_antirug.dataset import PHASES, SPLITS, Split, split_rows
from arc_antirug.metrics import (curve_points, day_block_interval, head_metrics, recall_threshold,
                                 rejection_metrics, selection_metrics)
from arc_antirug.schema import FEATURES, HEADS

matplotlib.use("Agg")
import matplotlib.pyplot as plt  # noqa: E402

EXTERNAL = Split("external", config.EXTERNAL_DAY, config.EXTERNAL_DAY)
BASELINES: Tuple[Tuple[str, float], ...] = (("liquidity_usd", -1.0), ("mcap_usd", -1.0), ("distinct_buyers", -1.0),
                                            ("top10_share", 1.0), ("creator_prior_rug_rate", 1.0))
Scores = Dict[str, np.ndarray]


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


def baseline_auc(frame: pd.DataFrame, target: np.ndarray) -> Dict[str, Any]:
    result = {}
    for name, sign in BASELINES:
        score = sign * frame[name].fillna(frame[name].median()).to_numpy(dtype=np.float64)
        metrics = head_metrics(np.full(len(score), target.mean()), score, target)
        result[name] = {key: metrics.get(key) for key in ("roc_auc", "pr_auc_negative_class")}
    return result


def policy_report(part: pd.DataFrame, rejected: np.ndarray) -> Dict[str, Any]:
    kept = ~rejected & ~part["insider_control"].to_numpy(dtype=bool)
    rug = part["y_rug_4h"].to_numpy(dtype=np.float64)
    safe = (1 - rug) * (~part["insider_control"].to_numpy(dtype=bool))
    return {"kept": float(kept.sum()), "kept_share": float(kept.mean()),
            "not_rug_and_not_controlled_before": float(safe.mean()),
            "not_rug_and_not_controlled_after": float(safe[kept].mean()) if kept.any() else None,
            "retained_share_of_safe": float(kept[safe == 1].mean()) if safe.any() else None}


def head_report(part: pd.DataFrame, scores: Scores, rows: np.ndarray, name: str, target: str,
                threshold: float, days: np.ndarray) -> Dict[str, Any]:
    truth = part[target].to_numpy(dtype=np.float64)
    margin = scores[f"{name}_margin"][rows]
    chosen = (margin >= threshold).astype(np.float64)
    return {"metrics": head_metrics(scores[f"{name}_probability"][rows], margin, truth),
            "frozen_selection": selection_metrics(margin, truth, threshold),
            "selected_insider_controlled_share": float(part["insider_control"][chosen == 1].mean())
            if chosen.any() else None,
            "selected_interval": day_block_interval(truth, chosen, days)}


def segment_report(frame: pd.DataFrame, scores: Scores, rows: np.ndarray, phase: str,
                   thresholds: Dict[str, float], reject_key: str) -> Dict[str, Any]:
    part = frame[rows]
    if len(part) == 0:
        return {"rows": 0}
    rug, dump = (part[name].to_numpy(dtype=np.float64) for name in ("y_rug_4h", "y_dump_4h"))
    margin = scores["rug_margin"][rows]
    days = part["cut"].to_numpy(dtype=np.int64) // config.DAY
    rejected = margin >= thresholds[reject_key]
    result: Dict[str, Any] = {
        "rows": len(part), "insider_control_rate": float(part["insider_control"].mean()),
        "rug": head_metrics(scores["rug_probability"][rows], margin, rug),
        "rug_frozen_threshold": rejection_metrics(margin, rug, thresholds[reject_key]),
        "rug_at_80_recall_here": rejection_metrics(margin, rug, recall_threshold(margin, rug)) if rug.any() else None,
        "precision_interval": day_block_interval(rug, rejected.astype(np.float64), days),
        "good_tokens_wrongly_rejected_interval": day_block_interval(rejected.astype(np.float64), 1 - rug, days),
        "dump_from_rug_head": head_metrics(np.full(len(dump), dump.mean()), margin, dump),
        "baselines_rug": baseline_auc(part, rug), "policy": policy_report(part, rejected),
    }
    for name, target in HEADS[phase].items():
        if name != "rug":
            result[name] = head_report(part, scores, rows, name, target, thresholds[f"{name}_select_margin"], days)
    return result


def label_mix(frame: pd.DataFrame) -> Dict[str, float]:
    names = ["y_rug_4h", "y_dump_4h", "y_survive_4h", "y_organic_4h", "insider_control", "rug_price_drop", "rug_drawdown", "rug_liquidity_drain",
             "rug_liquidity_floor", "rug_sell_lock"]
    return {name: float(frame[name].mean()) for name in names}


def evaluate_split(folder: Path, split: Split, phase: str, model: ort.InferenceSession,
                   thresholds: Dict[str, Dict[str, float]]) -> Tuple[Dict[str, Any], pd.DataFrame, Scores]:
    frame = split_rows(folder, split, phase)
    scores = onnx_scores(model, frame)
    report: Dict[str, Any] = {}
    for snapshot in PHASES[phase]:
        rows = (frame["snapshot"] == snapshot).to_numpy()
        live = rows & frame["live"].to_numpy(dtype=bool)
        report[snapshot] = {"labels": label_mix(frame[rows]),
                            "all": segment_report(frame, scores, rows, phase, thresholds[snapshot], "reject_margin"),
                            "live": segment_report(frame, scores, live, phase, thresholds[snapshot],
                                                   "live_reject_margin")}
    return report, frame, scores


def later_outcomes(folder: Path, frame: pd.DataFrame, scores: Scores, thresholds: Dict[str, float]) -> Dict[str, Any]:
    keep = (frame["snapshot"] == "grad_10m").to_numpy()
    picks = frame.loc[keep, ["mint", "cut", "y_survive_4h", "insider_control"]].assign(
        survive_pick=scores["survive_margin"][keep] >= thresholds["survive_select_margin"],
        organic_pick=scores["organic_margin"][keep] >= thresholds["organic_select_margin"])
    con = duckdb.connect()
    con.register("picks", picks)
    followed = con.execute(f"""
        WITH bar AS (SELECT mint, tick, sum(sol) / sum(tok) AS price FROM '{folder}/*.parquet' GROUP BY mint, tick)
        SELECT p.mint, any_value(p.y_survive_4h) AS survived, any_value(p.insider_control) AS controlled,
               any_value(p.survive_pick) AS survive_pick, any_value(p.organic_pick) AS organic_pick,
               arg_max(b.price, b.tick) / arg_max(b.price, b.tick) FILTER (b.tick <= p.cut + {config.HORIZON}) - 1
                 AS later_return
        FROM picks p JOIN bar b USING (mint) GROUP BY p.mint, p.cut""").df()
    con.close()
    groups = {
        "survived_4h_insider_controlled": followed["survived"] & followed["controlled"],
        "survived_4h_not_controlled": followed["survived"] & ~followed["controlled"],
        "picked_by_locked_survive_head": followed["survive_pick"],
        "picked_by_organic_head": followed["organic_pick"],
    }
    result: Dict[str, Any] = {}
    for name, rows in groups.items():
        later = followed.loc[rows, "later_return"].dropna()
        result[name] = {"tokens": len(later), "lost_70_percent_after_4h": float((later <= -0.7).mean()) if len(later) else None,
                        "median_return_after_4h": float(later.median()) if len(later) else None}
    return result


def parity(models: Path, phase: str, frame: pd.DataFrame, scores: Scores, model: ort.InferenceSession) -> Dict[str, Any]:
    result: Dict[str, Any] = {}
    for name in HEADS[phase]:
        booster = lgb.Booster(model_file=str(models / f"{phase}_{name}.txt"))
        reference = np.asarray(booster.predict(frame[FEATURES], raw_score=True, num_threads=2))
        result[f"{name}_max_margin_error"] = float(np.abs(reference - scores[f"{name}_margin"]).max())
    sample = frame.head(5_000)
    digests = {hashlib.sha256(b"".join(v.tobytes() for v in onnx_scores(model, sample).values())).hexdigest()
               for _ in range(5)}
    return {**result, "rows": len(frame), "identical_repeat_runs": len(digests) == 1}


def reliability(probability: np.ndarray, target: np.ndarray, bins: int = 10) -> Tuple[List[float], List[float]]:
    edges = np.unique(np.quantile(probability, np.linspace(0, 1, bins + 1)))
    index = np.clip(np.searchsorted(edges, probability, side="right") - 1, 0, max(len(edges) - 2, 0))
    buckets = np.unique(index)
    return ([float(probability[index == b].mean()) for b in buckets], [float(target[index == b].mean()) for b in buckets])


def plot_phase(frame: pd.DataFrame, scores: Scores, phase: str, target: Path) -> None:
    panels = [("rug", "Finding the tokens that are not rugs"), ("rug", "Rug probability calibration")]
    if "organic" in HEADS[phase]:
        panels += [("survive", "4h survival, locked label"), ("organic", "4h survival, insider-controlled excluded")]
    figure, axes = plt.subplots(1, len(panels), figsize=(5.2 * len(panels), 4.6))
    for snapshot in PHASES[phase]:
        rows = (frame["snapshot"] == snapshot).to_numpy()
        for index, (axis, (head, _)) in enumerate(zip(axes, panels)):
            truth = frame[HEADS[phase][head]].to_numpy(dtype=np.float64)[rows]
            if index == 1:
                axis.plot(*reliability(1 - scores["rug_probability"][rows], 1 - truth), marker="o", label=snapshot)
                continue
            sign, truth = (-1.0, 1 - truth) if head == "rug" else (1.0, truth)
            if truth.any():
                points = curve_points(sign * scores[f"{head}_margin"][rows], truth)
                axis.plot(points["recall"], points["precision"], label=f"{snapshot} (base {truth.mean():.2%})")
    limit = max(axes[1].get_xlim()[1], axes[1].get_ylim()[1])
    axes[1].plot([0, limit], [0, limit], color="grey", linestyle="--", linewidth=1)
    for index, (axis, (_, title)) in enumerate(zip(axes, panels)):
        labels = ("Predicted not-rug probability", "Observed rate") if index == 1 else ("Recall", "Precision")
        axis.set(title=title, xlabel=labels[0], ylabel=labels[1])
        axis.legend(fontsize=8)
        axis.grid(alpha=0.25)
    figure.suptitle(f"{phase}: out-of-time test {SPLITS[3].first_day} to {SPLITS[3].last_day}")
    figure.tight_layout()
    figure.savefig(target, dpi=130)
    plt.close(figure)


def main() -> None:
    parser = argparse.ArgumentParser(prog="arc_antirug.evaluate")
    parser.add_argument("--dataset", type=Path, required=True)
    parser.add_argument("--external", type=Path, required=True)
    parser.add_argument("--models", type=Path, required=True)
    parser.add_argument("--followup", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)
    summary = json.loads((args.models / "training_summary.json").read_text())
    report: Dict[str, Any] = {}
    for phase in PHASES:
        model = session(args.models / f"{phase}.onnx")
        thresholds = summary[phase]["thresholds"]
        test, frame, scores = evaluate_split(args.dataset, SPLITS[3], phase, model, thresholds)
        external, _, _ = evaluate_split(args.external, EXTERNAL, phase, model, thresholds)
        report[phase] = {"test": test, "external": external, "parity": parity(args.models, phase, frame, scores, model)}
        if phase == "postgrad":
            report[phase]["followup_48h"] = later_outcomes(args.followup, frame, scores, thresholds["grad_10m"])
        plot_phase(frame, scores, phase, args.out / f"{phase}.png")
    (args.out / "evaluation.json").write_text(json.dumps(report, indent=1) + "\n")


if __name__ == "__main__":
    main()
