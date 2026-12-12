from dataclasses import dataclass
from pathlib import Path
from typing import Dict, List, Tuple

import duckdb
import numpy as np
import numpy.typing as npt
import pandas as pd

from arc_antirug import config
from arc_antirug.build import day_window
from arc_antirug.schema import TARGETS, Head

LIVE = (f"(CASE WHEN snapshot LIKE 'grad%' THEN liquidity_usd >= {config.LABELS.liquidity_floor_usd}"
        f" ELSE distinct_buyers >= {config.LIVE_MIN_BUYERS} AND liquidity_usd >= {config.LIVE_MIN_LIQUIDITY_USD} END)")
CONTROLLED = (f"(snapshot LIKE 'grad%' AND coalesce(top10_share, 0) >= {config.INSIDER_GATE.top10_share}"
              f" AND coalesce(buy_sol_ratio, 0) >= {config.INSIDER_GATE.buy_sol_ratio})")


@dataclass(frozen=True)
class Split:
    name: str
    first_day: str
    last_day: str


SPLITS: Tuple[Split, ...] = (
    Split("train", "2026-08-17", "2026-09-17"),
    Split("validation", "2026-09-19", "2026-09-21"),
    Split("calibration", "2026-09-23", "2026-09-26"),
    Split("test", "2026-09-28", "2026-10-07"),
)
PHASES: Dict[str, Tuple[str, ...]] = {
    "pregrad": tuple(s.name for s in config.PRE_SNAPSHOTS),
    "postgrad": tuple(s.name for s in config.POST_SNAPSHOTS),
}

for earlier, later in zip(SPLITS, SPLITS[1:]):
    if day_window(later.first_day)[0] - day_window(earlier.last_day)[1] < config.DAY:
        raise RuntimeError(f"{earlier.name} and {later.name} need a 24h embargo between them")


def split_rows(folder: Path, split: Split, phase: str, micro_pools: bool = False) -> pd.DataFrame:
    start, _ = day_window(split.first_day)
    _, end = day_window(split.last_day)
    names = ",".join(f"'{name}'" for name in PHASES[phase])
    quarantine = f"(snapshot LIKE 'grad%' AND micro_pool) = {str(micro_pools).lower()}"
    targets = ", ".join(f"{name}::DOUBLE AS {name}" for name in TARGETS)
    con = duckdb.connect()
    con.execute("SET threads=2")
    frame = con.execute(f"""
        SELECT * REPLACE ({targets}), {CONTROLLED} AS insider_control, {LIVE} AS live
        FROM '{folder}/*.parquet'
        WHERE snapshot IN ({names}) AND t0 >= {start - config.DAY} AND cut >= {start} AND cut < {end} AND {quarantine}
        ORDER BY cut, mint, snapshot""").df()
    con.close()
    return frame


def is_active(frame: pd.DataFrame, phase: str) -> npt.NDArray[np.bool_]:
    if phase == "postgrad":
        return np.ones(len(frame), dtype=bool)
    return ((frame["distinct_buyers"] >= config.ACTIVE_MIN_BUYERS)
            & (frame["liquidity_usd"] >= config.ACTIVE_MIN_LIQUIDITY_USD)).to_numpy()


def fitting_rows(frame: pd.DataFrame, phase: str) -> pd.DataFrame:
    active = is_active(frame, phase)
    common = ~active & (frame["fail_4h"] == 1).to_numpy()
    sampled = ~common | (np.arange(len(frame)) % config.IDLE_SAMPLE_STEP == 0)
    weights = np.where(common, float(config.IDLE_SAMPLE_STEP), 1.0)
    return frame.assign(weight=weights, active=active)[sampled]


def at_risk(frame: pd.DataFrame, head: Head) -> npt.NDArray[np.bool_]:
    known = frame[head.target].notna().to_numpy()
    return known if head.alive_at is None else known & (frame[head.alive_at] == 0).to_numpy()


def describe(folder: Path, phase: str) -> List[Dict[str, object]]:
    rows: List[Dict[str, object]] = []
    for split in SPLITS:
        frame = split_rows(folder, split, phase)
        rows.append({"split": split.name, "from": split.first_day, "to": split.last_day, "rows": len(frame),
                     "fitted_rows": len(fitting_rows(frame, phase)), "tokens": int(frame["mint"].nunique()),
                     **{f"{name}_rate": float(frame[name].mean()) for name in TARGETS}})
    return rows
