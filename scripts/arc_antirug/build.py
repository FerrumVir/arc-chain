import argparse
import time
from datetime import datetime, timezone
from pathlib import Path
from typing import Tuple

from arc_antirug import config, events, features, labels

PARTS = ("local", "outcome", "early")


def day_window(day: str) -> Tuple[int, int]:
    start = int(datetime.strptime(day, "%Y-%m-%d").replace(tzinfo=timezone.utc).timestamp())
    return start, start + config.DAY


def day_name(start: int) -> str:
    return datetime.fromtimestamp(start, timezone.utc).strftime("%Y-%m-%d")


def build_day(data: Path, out: Path, day: str, threads: int) -> int:
    con = events.local_connection(threads)
    window = day_window(day)
    events.load_tokens(con, data, window)
    events.load_events(con, data, window)
    events.load_bars(con, data)
    events.load_gaps(con, data)
    events.load_price_feed(con, data)
    labels.load_snapshots(con)
    labels.load_labels(con)
    labels.load_outcomes(con)
    features.load_snapshot_events(con)
    features.load_holder_features(con)
    features.load_flow_features(con)
    features.load_bundle_features(con, str(data))
    features.load_early_wallets(con)
    queries = {"local": features.local_feature_query(), "outcome": "SELECT * FROM outcome",
               "early": "SELECT * FROM early"}
    for part in PARTS:
        folder = out / part
        folder.mkdir(parents=True, exist_ok=True)
        partial = folder / f"{day}.partial"
        con.execute(f"COPY ({queries[part]}) TO '{partial}' (FORMAT parquet, COMPRESSION zstd)")
        partial.rename(folder / f"{day}.parquet")
    count = con.execute("SELECT count(*) FROM snapshot").fetchone()
    con.close()
    return int(count[0]) if count else 0


def main() -> None:
    parser = argparse.ArgumentParser(prog="arc_antirug.build")
    parser.add_argument("--data", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--first-day", required=True)
    parser.add_argument("--last-day", required=True)
    parser.add_argument("--threads", type=int, default=2)
    args = parser.parse_args()
    first, last = day_window(args.first_day)[0], day_window(args.last_day)[0]
    for start in range(first, last + 1, config.DAY):
        day = day_name(start)
        if all((args.out / part / f"{day}.parquet").exists() for part in PARTS):
            continue
        began = time.time()
        rows = build_day(args.data, args.out, day, args.threads)
        print(f"{day} snapshots={rows} {time.time() - began:.0f}s", flush=True)


if __name__ == "__main__":
    main()
