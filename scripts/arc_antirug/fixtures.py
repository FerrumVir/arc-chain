import argparse
import json
from pathlib import Path
from typing import Any, Dict, List

import lightgbm as lgb
import numpy as np

from arc_antirug.dataset import PHASES, SPLITS, split_rows
from arc_antirug.evaluate import onnx_scores, session
from arc_antirug.schema import FEATURES, VERDICT_HAZARDS

ROWS_PER_SNAPSHOT = 20


def phase_fixtures(dataset: Path, models: Path, phase: str) -> List[Dict[str, Any]]:
    frame = split_rows(dataset, SPLITS[3], phase)
    picked = frame[frame["live"]].groupby("snapshot").sample(ROWS_PER_SNAPSHOT, random_state=1110)
    scores = onnx_scores(session(models / f"{phase}.onnx"), picked)
    names = [head.name for head in VERDICT_HAZARDS]
    contributions = {name: np.asarray(lgb.Booster(model_file=str(models / f"{phase}_{name}.txt")).predict(
        picked[FEATURES], pred_contrib=True, num_threads=2))[:, :-1] for name in names}
    fixtures = []
    for index, (_, row) in enumerate(picked.iterrows()):
        leading = max(names, key=lambda name: float(scores[name][index]))
        fixtures.append({
            "snapshot": row["snapshot"],
            "features": {name: None if np.isnan(row[name]) else float(row[name]) for name in FEATURES},
            "expected": {name: float(value[index]) for name, value in scores.items()},
            "leading_hazard": leading,
            "contributions": [round(float(v), 7) for v in contributions[leading][index]],
        })
    return fixtures


def main() -> None:
    parser = argparse.ArgumentParser(prog="arc_antirug.fixtures")
    parser.add_argument("--dataset", type=Path, required=True)
    parser.add_argument("--models", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    fixtures = [row for phase in PHASES for row in phase_fixtures(args.dataset, args.models, phase)]
    args.out.write_text(json.dumps(fixtures, separators=(",", ":")) + "\n")


if __name__ == "__main__":
    main()
