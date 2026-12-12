from dataclasses import dataclass
from pathlib import Path
from typing import Dict, List, Tuple

import duckdb
import pandas as pd

from arc_antirug import config
from arc_antirug.build import day_window
LIVE = (f"(CASE WHEN snapshot LIKE 'grad%' THEN liquidity_usd >= {config.LABELS.liquidity_floor_usd}"
        f" ELSE distinct_buyers >= {config.LIVE_MIN_BUYERS} AND liquidity_usd >= {config.LIVE_MIN_LIQUIDITY_USD} END)")


@dataclass(frozen=True)
class Split:
    name: str
    first_day: str
    last_day: str


SPLITS: Tuple[Split, ...] = (
    Split("train", "2026-08-17", "2026-09-18"),
    Split("validation", "2026-09-19", "2026-09-22"),
    Split("calibration", "2026-09-23", "2026-09-27"),
    Split("test", "2026-09-28", "2026-10-07"),
)
PHASES: Dict[str, Tuple[str, ...]] = {
    "pregrad": tuple(s.name for s in config.PRE_SNAPSHOTS),
    "postgrad": tuple(s.name for s in config.POST_SNAPSHOTS),
}
CONTROLLED = (f"(snapshot LIKE 'grad%' AND coalesce(top10_share, 0) >= {config.INSIDER_GATE.top10_share}"
              f" AND coalesce(buy_sol_ratio, 0) >= {config.INSIDER_GATE.buy_sol_ratio})")


def split_rows(folder: Path, split: Split, phase: str) -> pd.DataFrame:
    start, _ = day_window(split.first_day)
    _, end = day_window(split.last_day)
    names = ",".join(f"'{name}'" for name in PHASES[phase])
    con = duckdb.connect()
    con.execute("SET threads=2")
    frame = con.execute(f"""
        SELECT *, {CONTROLLED} AS insider_control, {LIVE} AS live, y_survive_4h AND NOT {CONTROLLED} AS y_organic_4h
        FROM '{folder}/*.parquet'
        WHERE snapshot IN ({names}) AND t0 >= {start - config.DAY} AND cut >= {start}
          AND cut + {config.HORIZON} < {end}
        ORDER BY cut, mint, snapshot""").df()
    con.close()
    return frame


def active_rows(frame: pd.DataFrame, phase: str) -> pd.DataFrame:
    if phase == "postgrad":
        return frame
    active = (frame["distinct_buyers"] >= config.ACTIVE_MIN_BUYERS) & (
        frame["liquidity_usd"] >= config.ACTIVE_MIN_LIQUIDITY_USD)
    return frame[active]


def describe(folder: Path, phase: str) -> List[Dict[str, object]]:
    rows: List[Dict[str, object]] = []
    for split in SPLITS:
        frame = split_rows(folder, split, phase)
        rows.append({"split": split.name, "from": split.first_day, "to": split.last_day, "rows": len(frame),
                     "fitted_rows": len(active_rows(frame, phase)),
                     "tokens": int(frame["mint"].nunique()), "rug_rate": float(frame["y_rug_4h"].mean()),
                     "survive_rate": float(frame["y_survive_4h"].mean()),
                     "organic_rate": float(frame["y_organic_4h"].mean()),
                     "insider_control_rate": float(frame["insider_control"].mean())})
    return rows
