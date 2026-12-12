import argparse
import time
from pathlib import Path

from arc_antirug import config
from arc_antirug.build import day_window
from arc_antirug.collect import connect, copy_to, partition_name, signed_url, source_files, source_url

FOLLOW_SECONDS = 48 * config.HOUR


def stamp(path: str) -> str:
    return partition_name(path).split("_")[1][:8]


def main() -> None:
    parser = argparse.ArgumentParser(prog="arc_antirug.followup")
    parser.add_argument("--data", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--first-day", required=True)
    parser.add_argument("--last-day", required=True)
    parser.add_argument("--io-threads", type=int, default=2)
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)
    start, _ = day_window(args.first_day)
    _, end = day_window(args.last_day)
    con = connect(threads=args.io_threads)
    con.execute(f"""
        CREATE TABLE followed AS
        SELECT g.pool, l.mint, g.tg FROM '{args.data}/graduations.parquet' g
        JOIN '{args.data}/launches.parquet' l USING (mint_id)
        WHERE l.sol_quoted AND NOT l.mayhem AND g.tg >= {start} AND g.tg < {end}""")
    low = time.strftime("%Y%m%d", time.gmtime(start))
    high = time.strftime("%Y%m%d", time.gmtime(end + FOLLOW_SECONDS + config.DAY))
    for entry in source_files()["swap"]:
        target = args.out / partition_name(entry["path"])
        if target.exists() or not low <= stamp(entry["path"]) <= high:
            continue
        began = time.time()
        copy_to(con, lambda: f"""
            SELECT f.mint, any_value(f.tg) AS tg, epoch(s.block_time)::BIGINT // 600 * 600 AS tick,
                   sum(CASE WHEN s.direction THEN s.input_amount ELSE s.output_amount END) / 1e9 AS sol,
                   sum(CASE WHEN s.direction THEN s.output_amount ELSE s.input_amount END) / 1e6 AS tok
            FROM read_parquet('{signed_url(source_url(entry["path"]))}') s JOIN followed f ON s.pool = f.pool
            WHERE s.dex = 'pumpswap' AND epoch(s.block_time) <= f.tg + {FOLLOW_SECONDS}
              AND CASE WHEN s.direction THEN s.input_amount ELSE s.output_amount END >= 10000000
            GROUP BY f.mint, tick""", target)
        print(f"{target.name} {time.time() - began:.0f}s", flush=True)


if __name__ == "__main__":
    main()
