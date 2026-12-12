import argparse
import json
from pathlib import Path
from typing import Any, Dict, List, Optional, Sequence

from arc_antirug.dataset import PHASES, SPLITS
from arc_antirug.schema import EVENTS, SURVIVAL

Section = Dict[str, Any]
Rows = List[Sequence[str]]


def percent(value: Optional[float], digits: int = 1) -> str:
    return "n/a" if value is None else f"{100 * value:.{digits}f}%"


def number(value: Optional[float], digits: int = 3) -> str:
    return "n/a" if value is None else f"{value:.{digits}f}"


def count(value: Optional[float]) -> str:
    return "0" if value is None else f"{value:,.0f}"


def interval(value: Optional[Dict[str, float]]) -> str:
    return "" if value is None else f" ({percent(value['low'], 2)} to {percent(value['high'], 2)})"


def table(header: Sequence[str], rows: Sequence[Sequence[str]]) -> str:
    lines = ["| " + " | ".join(header) + " |", "|" + "---|" * len(header)]
    return "\n".join(lines + ["| " + " | ".join(row) + " |" for row in rows])


def rejection_table(evaluation: Section, window: str, segment: str) -> str:
    rows: Rows = []
    for phase in PHASES:
        for snapshot, report in evaluation[phase][window].items():
            part = report["rejection"][segment]
            frozen = part["frozen"]
            rows.append((snapshot, count(part["rows"]), percent(part["ranking"]["base_rate"], 2),
                         percent(frozen["precision"], 2) + interval(part["precision_interval"]),
                         percent(frozen["recall"]), percent(frozen["good_tokens_wrongly_rejected"]),
                         f"{percent(frozen['good_rate_before'], 2)} to {percent(frozen['good_rate_after'], 2)}",
                         f"{number(part['ranking'].get('roc_auc'))} / {number(part['baseline']['roc_auc'])}"))
    return table(("Snapshot", "Rows", "Precision if you reject everything", "Precision", "Recall", "Good tokens lost",
                  "Good-token rate before and after", "ROC-AUC, model / best single feature"), rows)


def metric_row(metrics: Section) -> Sequence[str]:
    return (count(metrics["rows"]), count(metrics["positives"]), percent(metrics["base_rate"], 2),
            number(metrics.get("roc_auc")), number(metrics.get("pr_auc")), number(metrics.get("brier"), 4),
            percent(metrics.get("brier_skill")), number(metrics.get("calibration_error"), 4))


METRIC_HEADER = ("Rows", "Events", "Base rate", "ROC-AUC", "PR-AUC", "Brier", "Brier skill", "Calibration error")


def head_table(evaluation: Section, window: str) -> str:
    rows: Rows = [(snapshot, f"`{head.name}`", *metric_row(report["heads"]["live"][head.name]))
                  for phase in PHASES for snapshot, report in evaluation[phase][window].items()
                  for head in EVENTS[phase]]
    return table(("Snapshot", "Head", *METRIC_HEADER), rows)


def survival_table(evaluation: Section, window: str) -> str:
    rows: Rows = [(snapshot, f"`{name}`", *metric_row(report["survival"]["live"][name]))
                  for phase in PHASES for snapshot, report in evaluation[phase][window].items() for name in SURVIVAL]
    return table(("Snapshot", "Output", *METRIC_HEADER), rows)


def drawdown_table(evaluation: Section) -> str:
    rows: Rows = []
    for phase in PHASES:
        for window in ("test", "external"):
            for snapshot, report in evaluation[phase][window].items():
                part = report["drawdown"]["live"]
                rows.append((snapshot, window, count(part["rows"]), percent(part["covered"]), percent(part["median_bound"]),
                             percent(part["median_observed"]), percent(part["bound_below_half"]),
                             percent(part["covered_when_bound_below_half"])))
    return table(("Snapshot", "Data", "Rows", "Drawdown stayed within the bound (aim 80%)", "Median bound",
                  "Median drawdown", "Share with a bound under 50%", "Stayed within it, when under 50%"), rows)


def ablation_table(evaluation: Section, segment: str) -> str:
    rows: Rows = []
    for phase in PHASES:
        for snapshot, report in evaluation[phase]["test"].items():
            early, late = (report["ablation"][segment][name] for name in ("rug_0_15m", "survival_24h"))
            rows.append((snapshot, percent(early["multi_horizon"]["base_rate"]),
                         *(number(early[name].get("pr_auc")) for name in ("multi_horizon", "single_4h")),
                         percent(late["multi_horizon"]["base_rate"], 2),
                         *(number(late[name].get("calibration_error"), 4) for name in ("multi_horizon", "single_4h")),
                         *(number(late[name].get("brier"), 4) for name in ("multi_horizon", "single_4h"))))
    return table(("Snapshot", "Rugs in 0-15m", "PR-AUC 0-15m, multi-horizon", "PR-AUC 0-15m, single 4h", "Alive at 24h",
                  "24h calibration error, multi-horizon", "24h calibration error, single 4h",
                  "24h Brier, multi-horizon", "24h Brier, single 4h"), rows)


def late_failure_table(evaluation: Section) -> str:
    rows: Rows = []
    for snapshot, report in evaluation["postgrad"]["test"].items():
        groups, policy = report["failure_after_4h"], report["policy"]
        rows.append((snapshot, *(f"{percent(groups[name]['failed_by_24h'])} of {groups[name]['alive_at_4h']}"
                                 for name in ("insider_controlled", "not_controlled")),
                     f"{percent(policy['alive_24h_before'], 2)} to {percent(policy['alive_24h_after'], 2)}"))
    return table(("Snapshot", "Insider-controlled and alive at 4h: failed by 24h", "Not controlled and alive at 4h: failed by 24h",
                  "Alive at 24h, before and after rejection and insider gate"), rows)


def micro_table(evaluation: Section) -> str:
    return table(("Snapshot", "Rows", "Mayhem share", "Median liquidity", "Rug rate at 4h", "Rejected by the model"),
                 [(snapshot, count(part["rows"]), percent(part["mayhem_share"]), f"${part['median_liquidity_usd']:,.0f}",
                   percent(part["rug_rate"], 2), percent(part["rejected_by_model"]))
                  for snapshot, part in evaluation["micro_pools"].items()])


def reserve_text(evaluation: Section) -> str:
    part = evaluation["reserves"]
    low, middle, high = part["ratio_p05_p50_p95"]
    return (f"Pool liquidity in the main data is rebuilt from swap prices. On {count(part['swaps'])} swaps in {part['pools']} "
            f"pools with exact reserves, rebuilt over exact liquidity has a median of {number(middle)} (5th to 95th "
            f"percentile {number(low)} to {number(high)}). Both sides agree on the $5,000 floor at the last swap within "
            f"4h for {percent(part['floor_agreement'])} of pools.")


def split_table(training: Section) -> str:
    names = ("fail_15m_rate", "fail_1h_rate", "fail_4h_rate", "grad_real_4h_rate")
    return table(("Model", "Split", "Days (UTC)", "Tokens", "Snapshots", "Fitted on", "Failed by 15m", "Failed by 1h",
                  "Failed by 4h", "On a real pool by 4h"),
                 [(phase, row["split"], f"{row['from']} to {row['to']}", f"{row['tokens']:,}", f"{row['rows']:,}",
                   f"{row['fitted_rows']:,}", *(percent(row[name], 2) for name in names))
                  for phase in PHASES for row in training[phase]["splits"]])


def gain_list(training: Section) -> str:
    return "\n".join(
        f"- **{phase} / `{name}`** ({head['trees']} trees, {head['train_rows']:,} rows): "
        + ", ".join(f"`{row['feature']}` {percent(row['share'])}" for row in head["gain"][:6])
        for phase in PHASES for name, head in training[phase]["heads"].items())


def render(evaluation: Section, training: Section, manifest: Section) -> str:
    artifacts = table(("File", "Bytes", "SHA-256"), [(f"`{name}`", f"{item['bytes']:,}", f"`{item['sha256']}`")
                                                    for name, item in manifest["artifacts"].items()])
    sections = (
        ("Artifacts", artifacts),
        ("Data splits", split_table(training)),
        ("Rejection by 4h risk, all tokens, out-of-time test", rejection_table(evaluation, "test", "all")),
        ("Rejection by 4h risk, live tokens, out-of-time test", rejection_table(evaluation, "test", "live")),
        ("Rejection by 4h risk, all tokens, independent day", rejection_table(evaluation, "external", "all")),
        ("Rejection by 4h risk, live tokens, independent day", rejection_table(evaluation, "external", "live")),
        ("Each head, live tokens, out-of-time test", head_table(evaluation, "test")),
        ("Each head, live tokens, independent day", head_table(evaluation, "external")),
        ("Survival curve, live tokens, out-of-time test", survival_table(evaluation, "test")),
        ("Drawdown bound, live tokens", drawdown_table(evaluation)),
        ("Ablation: multi-horizon against a single 4h model, all tokens", ablation_table(evaluation, "all")),
        ("Ablation: multi-horizon against a single 4h model, live tokens", ablation_table(evaluation, "live")),
        ("What happens between 4h and 24h", late_failure_table(evaluation)),
        ("Micro-pool graduations, kept out of training", micro_table(evaluation)),
        ("Exact reserve check, independent day", reserve_text(evaluation)),
        ("What the models use", gain_list(training)),
    )
    intro = (f"Generated by `python -m arc_antirug.report`. The out-of-time test runs from {SPLITS[3].first_day} to "
             f"{SPLITS[3].last_day}; the independent day is 2026-10-15. Thresholds were frozen on the calibration split. "
             "Ranges in brackets are 95% day-block bootstrap intervals. The independent day has no data past 24:00 UTC, "
             "so its 24h outcomes are unknown. Read [README.md](README.md) for what the numbers do and do not mean.")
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
