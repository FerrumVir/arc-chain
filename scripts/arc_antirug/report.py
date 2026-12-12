import argparse
import json
from pathlib import Path
from typing import Any, Dict, List, Optional, Sequence

from arc_antirug.dataset import PHASES, SPLITS

Section = Dict[str, Any]


def percent(value: Optional[float], digits: int = 1) -> str:
    return "n/a" if value is None else f"{100 * value:.{digits}f}%"


def number(value: Optional[float], digits: int = 3) -> str:
    return "n/a" if value is None else f"{value:.{digits}f}"


def interval(value: Optional[Dict[str, float]], digits: int = 1) -> str:
    return "" if value is None else f" ({percent(value['low'], digits)} to {percent(value['high'], digits)})"


def table(header: Sequence[str], rows: Sequence[Sequence[str]]) -> str:
    lines = ["| " + " | ".join(header) + " |", "|" + "---|" * len(header)]
    return "\n".join(lines + ["| " + " | ".join(row) + " |" for row in rows])


def rejection_table(evaluation: Section, window: str, segment: str) -> str:
    rows: List[Sequence[str]] = []
    for phase in PHASES:
        for snapshot, report in evaluation[phase][window].items():
            part = report[segment]
            frozen = part["rug_frozen_threshold"]
            best = max(part["baselines_rug"].values(), key=lambda item: item["roc_auc"] or 0)
            rows.append((snapshot, f"{part['rows']:,}", percent(part["rug"]["base_rate"], 2),
                         percent(frozen["precision"], 2) + interval(part["precision_interval"], 2),
                         percent(frozen["recall"]), percent(frozen["good_tokens_wrongly_rejected"]),
                         f"{percent(frozen['good_rate_before'], 2)} to {percent(frozen['good_rate_after'], 2)}"
                         f" ({number(frozen['good_rate_lift'], 1)}x)",
                         f"{number(part['rug']['roc_auc'])} / {number(best['roc_auc'])}"))
    return table(("Snapshot", "Rows", "Precision if you reject everything", "Precision", "Recall",
                  "Good tokens lost", "Good-token rate before and after", "ROC-AUC, model / best single feature"), rows)


def calibration_table(evaluation: Section, window: str) -> str:
    rows: List[Sequence[str]] = []
    for phase in PHASES:
        for snapshot, report in evaluation[phase][window].items():
            heads = {"rug": report["live"]["rug"]}
            heads.update({name: report["live"][name]["metrics"] for name in ("survive", "organic") if name in report["live"]})
            for name, metrics in heads.items():
                rows.append((snapshot, name, percent(metrics["base_rate"], 2), number(metrics.get("brier"), 4),
                             number(metrics.get("brier_base_rate"), 4), percent(metrics.get("brier_skill")),
                             number(metrics.get("calibration_error"), 4), number(metrics.get("roc_auc"))))
    return table(("Snapshot", "Head", "Base rate", "Brier", "Brier of the base rate", "Brier skill",
                  "Calibration error", "ROC-AUC"), rows)


def survival_table(evaluation: Section, window: str) -> str:
    rows: List[Sequence[str]] = []
    for snapshot, report in evaluation["postgrad"][window].items():
        for name in ("survive", "organic"):
            head = report["all"][name]
            chosen = head["frozen_selection"]
            rows.append((snapshot, name, percent(chosen["base_rate"], 2), f"{chosen['selected']:.0f}",
                         percent(chosen["survival_rate"]) + interval(head["selected_interval"]),
                         f"{number(chosen['lift'], 1)}x" if chosen["lift"] is not None else "n/a",
                         percent(head["selected_insider_controlled_share"])))
    return table(("Snapshot", "Head", "Base rate", "Picks", "Survived 4h", "Lift", "Picks that are insider-controlled"), rows)


def followup_table(evaluation: Section) -> str:
    names = {"survived_4h_insider_controlled": "Survived 4h, insider-controlled",
             "survived_4h_not_controlled": "Survived 4h, not controlled",
             "picked_by_locked_survive_head": "Top picks of the locked survive head",
             "picked_by_organic_head": "Top picks of the organic head"}
    followup = evaluation["postgrad"]["followup_48h"]
    return table(("Group", "Tokens", "Lost a further 70% or more by 48h", "Median further return"),
                 [(label, str(followup[key]["tokens"]), percent(followup[key]["lost_70_percent_after_4h"]),
                   percent(followup[key]["median_return_after_4h"])) for key, label in names.items()])


def split_table(training: Section) -> str:
    rows = [(phase, row["split"], f"{row['from']} to {row['to']}", f"{row['tokens']:,}", f"{row['rows']:,}",
             f"{row['fitted_rows']:,}", percent(row["rug_rate"], 2), percent(row["survive_rate"], 3))
            for phase in PHASES for row in training[phase]["splits"]]
    return table(("Model", "Split", "Days (UTC)", "Tokens", "Snapshots", "Fitted on", "Rug rate", "Survive rate"), rows)


def gain_list(training: Section) -> str:
    lines = []
    for phase in PHASES:
        for name, head in training[phase]["heads"].items():
            top = ", ".join(f"`{row['feature']}` {percent(row['share'])}" for row in head["gain"][:8])
            lines.append(f"- **{phase} / {name}** ({head['trees']} trees, {head['calibration']['method']}): {top}")
    return "\n".join(lines)


def render(evaluation: Section, training: Section, manifest: Section) -> str:
    artifacts = table(("File", "Bytes", "SHA-256"), [(f"`{name}`", f"{item['bytes']:,}", f"`{item['sha256']}`")
                                                    for name, item in manifest["artifacts"].items()])
    test = f"{SPLITS[3].first_day} to {SPLITS[3].last_day}"
    sections = (
        ("Artifacts", artifacts),
        ("Data splits", split_table(training)),
        (f"Rug rejection, all tokens, out-of-time test {test}", rejection_table(evaluation, "test", "all")),
        ("Rug rejection, tokens still live at the snapshot, same test", rejection_table(evaluation, "test", "live")),
        ("Rug rejection, all tokens, independent day 2026-10-15", rejection_table(evaluation, "external", "all")),
        ("Rug rejection, live tokens, independent day 2026-10-15", rejection_table(evaluation, "external", "live")),
        ("4h survival picks, out-of-time test", survival_table(evaluation, "test")),
        ("4h survival picks, independent day", survival_table(evaluation, "external")),
        ("What happens between 4h and 48h, tokens that graduated 2026-09-28 to 2026-10-04", followup_table(evaluation)),
        ("Calibration on live tokens, out-of-time test", calibration_table(evaluation, "test")),
        ("What the models use", gain_list(training)),
    )
    intro = ("Generated by `python -m arc_antirug.report` from `evaluation.json` and `training_summary.json`. "
             "Thresholds were frozen on the calibration split before the test was scored. Ranges in brackets are 95% "
             "day-block bootstrap intervals. Read [README.md](README.md) for what the numbers do and do not mean.")
    return "# Anti-rug model v2: evaluation\n\n" + intro + "\n\n" + "\n\n".join(
        f"## {title}\n\n{body}" for title, body in sections) + "\n"


def main() -> None:
    parser = argparse.ArgumentParser(prog="arc_antirug.report")
    parser.add_argument("--evaluation", type=Path, required=True)
    parser.add_argument("--models", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    evaluation = json.loads(args.evaluation.read_text())
    training = json.loads((args.models / "training_summary.json").read_text())
    manifest = json.loads((args.models / "manifest.json").read_text())
    args.out.write_text(render(evaluation, training, manifest))


if __name__ == "__main__":
    main()
