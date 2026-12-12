from typing import Dict, Optional

import numpy as np
import numpy.typing as npt
from sklearn.metrics import average_precision_score, precision_recall_curve, roc_auc_score

FloatArray = npt.NDArray[np.float64]
Metrics = Dict[str, Optional[float]]

TARGET_RECALL = 0.80


def recall_threshold(score: FloatArray, target: FloatArray, recall: float = TARGET_RECALL) -> float:
    positives = np.sort(score[target > 0])[::-1]
    if len(positives) == 0:
        raise ValueError("no positive rows")
    return float(positives[int(np.ceil(recall * len(positives))) - 1])


def expected_calibration_error(probability: FloatArray, target: FloatArray, bins: int = 15) -> float:
    edges = np.unique(np.quantile(probability, np.linspace(0, 1, bins + 1)))
    index = np.clip(np.searchsorted(edges, probability, side="right") - 1, 0, max(len(edges) - 2, 0))
    total = 0.0
    for bucket in np.unique(index):
        inside = index == bucket
        total += float(inside.mean()) * abs(float(probability[inside].mean()) - float(target[inside].mean()))
    return total


def both_classes(target: FloatArray) -> bool:
    return 0 < float(target.sum()) < len(target)


def head_metrics(probability: FloatArray, margin: FloatArray, target: FloatArray) -> Metrics:
    base = float(target.mean()) if len(target) else None
    result: Metrics = {"rows": float(len(target)), "positives": float(target.sum()), "base_rate": base}
    if base is None or not both_classes(target):
        return result
    error = float(np.mean((probability - target) ** 2))
    return {**result, "roc_auc": float(roc_auc_score(target, margin)),
            "pr_auc": float(average_precision_score(target, margin)),
            "pr_auc_negative_class": float(average_precision_score(1 - target, -margin)),
            "brier": error, "brier_base_rate": base * (1 - base), "brier_skill": 1 - error / (base * (1 - base)),
            "calibration_error": expected_calibration_error(probability, target),
            "mean_probability": float(probability.mean())}


def rejection_metrics(margin: FloatArray, rug: FloatArray, threshold: float) -> Metrics:
    rejected = margin >= threshold
    good = rug == 0
    kept_rate = float(1 - rug[~rejected].mean()) if (~rejected).any() else None
    base_good = float(good.mean())
    return {
        "threshold": threshold, "rejected_share": float(rejected.mean()),
        "precision": float(rug[rejected].mean()) if rejected.any() else None,
        "recall": float(rejected[rug == 1].mean()) if (rug == 1).any() else None,
        "precision_if_rejecting_everything": float(rug.mean()),
        "good_tokens": float(good.sum()),
        "good_tokens_wrongly_rejected": float(rejected[good].mean()) if good.any() else None,
        "good_rate_before": base_good, "good_rate_after": kept_rate,
        "good_rate_lift": kept_rate / base_good if kept_rate is not None and base_good > 0 else None,
    }


def selection_metrics(margin: FloatArray, survive: FloatArray, threshold: float) -> Metrics:
    chosen = margin >= threshold
    base = float(survive.mean())
    hit = float(survive[chosen].mean()) if chosen.any() else None
    return {"threshold": threshold, "selected": float(chosen.sum()), "selected_share": float(chosen.mean()),
            "survival_rate": hit, "base_rate": base,
            "lift": hit / base if hit is not None and base > 0 else None,
            "recall": float(chosen[survive == 1].mean()) if survive.any() else None}


def top_share_threshold(margin: FloatArray, share: float) -> float:
    return float(np.quantile(margin, 1 - share))


def day_block_interval(values: FloatArray, weights: FloatArray, days: npt.NDArray[np.int64], draws: int = 1000,
                       seed: int = 1110) -> Optional[Dict[str, float]]:
    unique = np.unique(days)
    if len(unique) < 3:
        return None
    numerator = np.array([float((values[days == d] * weights[days == d]).sum()) for d in unique])
    denominator = np.array([float(weights[days == d].sum()) for d in unique])
    generator = np.random.default_rng(seed)
    picks = generator.integers(0, len(unique), size=(draws, len(unique)))
    bottom = denominator[picks].sum(axis=1)
    ratio = numerator[picks].sum(axis=1)[bottom > 0] / bottom[bottom > 0]
    if len(ratio) == 0:
        return None
    return {"low": float(np.quantile(ratio, 0.025)), "high": float(np.quantile(ratio, 0.975))}


def curve_points(margin: FloatArray, target: FloatArray, points: int = 100) -> Dict[str, FloatArray]:
    precision, recall, _ = precision_recall_curve(target, margin)
    index = np.unique(np.searchsorted(-recall[:-1], -np.linspace(1 / points, 1, points), side="right") - 1)
    return {"precision": precision[index], "recall": recall[index]}
