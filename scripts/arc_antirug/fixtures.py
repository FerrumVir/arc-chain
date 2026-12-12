import argparse
import json
from pathlib import Path
from typing import Any, Dict, List

import lightgbm as lgb
import numpy as np

from arc_antirug.dataset import PHASES, SPLITS, split_rows
from arc_antirug.evaluate import onnx_scores, session
from arc_antirug.schema import FEATURES, HEADS

ROWS_PER_SNAPSHOT = 20


def phase_fixtures(dataset: Path, models: Path, phase: str) -> List[Dict[str, Any]]:
    frame = split_rows(dataset, SPLITS[3], phase)
    picked = frame[frame["live"]].groupby("snapshot").sample(ROWS_PER_SNAPSHOT, random_state=1110)
    scores = onnx_scores(session(models / f"{phase}.onnx"), picked)
    booster = lgb.Booster(model_file=str(models / f"{phase}_rug.txt"))
    contributions = np.asarray(booster.predict(picked[FEATURES], pred_contrib=True, num_threads=2))[:, :-1]
    fixtures = []
    for index, (_, row) in enumerate(picked.iterrows()):
        values = [float(row[name]) for name in FEATURES]
        fixtures.append({
            "snapshot": row["snapshot"],
            "features": {name: None if np.isnan(v) else v for name, v in zip(FEATURES, values)},
            "expected": {f"{head}_probability": float(scores[f"{head}_probability"][index]) for head in HEADS[phase]},
            "rug_contributions": [round(float(v), 7) for v in contributions[index]],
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
