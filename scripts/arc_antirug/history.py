import argparse
import time
from pathlib import Path
from typing import List, Sequence

import duckdb
import pandas as pd

from arc_antirug import config
from arc_antirug.build import day_name, day_window
from arc_antirug.events import local_connection
from arc_antirug.graph import wallet_risk
from arc_antirug.schema import FEATURES, LABEL_PARTS, TARGETS

HISTORY_SECONDS = 7 * config.DAY
BUNDLE_SLOTS = 3
CREATOR_WEIGHT = 3.0
REUSE_WINDOW = 6 * config.HOUR
RUG_PRIOR_WEIGHT = 5.0

META = ("mint", "snapshot", "cut", "t0", "return_4h", "worst_return_4h", "liquidity_usd_4h",
        "volume_usd_4h", "y_dump_4h") + LABEL_PARTS + TARGETS


def file_list(roots: Sequence[Path], part: str) -> str:
    paths = [str(p) for root in roots for p in sorted((root / part).glob("*.parquet"))]
    return "[" + ",".join(f"'{p}'" for p in paths) + "]"


def load_history(con: duckdb.DuckDBPyConnection, roots: Sequence[Path], data_roots: Sequence[Path], lag: int) -> None:
    con.execute(f"CREATE TABLE outcome AS SELECT * FROM read_parquet({file_list(roots, 'outcome')})")
    con.execute(f"CREATE TABLE early AS SELECT * FROM read_parquet({file_list(roots, 'early')})")
    launches = "[" + ",".join(f"'{root}/launches.parquet'" for root in data_roots) + "]"
    graduations = "[" + ",".join(f"'{root}/graduations.parquet'" for root in data_roots) + "]"
    con.execute(f"""
        CREATE TABLE launch AS
        SELECT mint_id, creator, t0, slot0, tx0, lower(trim(symbol)) AS symbol
        FROM read_parquet({launches}, union_by_name=true)""")
    con.execute(f"CREATE TABLE graduation AS SELECT mint_id, tg FROM read_parquet({graduations}) ORDER BY tg")
    con.execute(f"""
        CREATE TABLE creator_order AS
        SELECT mint_id, creator, t0,
               count(*) OVER (PARTITION BY creator ORDER BY t0
                              RANGE BETWEEN {HISTORY_SECONDS + lag} PRECEDING AND 1 PRECEDING) AS creator_prior_launches,
               t0 - max(t0) OVER (PARTITION BY creator ORDER BY t0
                                  RANGE BETWEEN {HISTORY_SECONDS + lag} PRECEDING AND 1 PRECEDING)
                 AS creator_seconds_since_last
        FROM launch""")


def load_day_state(con: duckdb.DuckDBPyConnection, start: int, lag: int) -> None:
    con.execute(f"""
        CREATE OR REPLACE TABLE known AS SELECT * FROM outcome
        WHERE known_at < {start} AND t0 >= {start - HISTORY_SECONDS - lag}""")
    con.execute("""
        CREATE OR REPLACE TABLE wallet_record AS
        SELECT e.wallet, count(*) AS tokens, sum(k.hard_rug::INTEGER) AS rugs
        FROM early e JOIN known k USING (mint_id) GROUP BY e.wallet""")
    edges = con.execute(f"""
        WITH edge AS (
            SELECT mint_id, creator AS wallet, {CREATOR_WEIGHT} AS weight FROM known
            UNION ALL SELECT mint_id, signer, 1.0 FROM known WHERE signer <> creator
            UNION ALL SELECT e.mint_id, e.wallet, 1.0 FROM early e JOIN known k USING (mint_id)
            WHERE e.slot_delta <= {BUNDLE_SLOTS}
        ) SELECT mint_id, wallet, sum(weight) AS weight FROM edge GROUP BY ALL""").fetchnumpy()
    seeds = con.execute("SELECT mint_id FROM known WHERE hard_rug").fetchnumpy()
    risk = wallet_risk(edges["mint_id"], edges["wallet"], edges["weight"].astype("float64"), seeds["mint_id"])
    frame = pd.DataFrame({"wallet": risk.wallet, "risk": risk.risk}) if risk else pd.DataFrame(
        {"wallet": pd.Series(dtype="uint64"), "risk": pd.Series(dtype="float64")})
    con.register("risk_frame", frame)
    con.execute("CREATE OR REPLACE TABLE wallet_risk AS SELECT * FROM risk_frame")
    con.unregister("risk_frame")


def load_token_history(con: duckdb.DuckDBPyConnection, local: Path, lag: int) -> None:
    con.execute(f"CREATE OR REPLACE TABLE local AS SELECT * FROM '{local}'")
    con.execute("""
        CREATE OR REPLACE TABLE today AS
        SELECT DISTINCT l.mint_id, o.creator, o.t0, o.creator_prior_launches, o.creator_seconds_since_last
        FROM local l JOIN creator_order o USING (mint_id)""")
    con.execute(f"""
        CREATE OR REPLACE TABLE creator_history AS
        SELECT t.mint_id, any_value(t.creator_prior_launches) AS creator_prior_launches,
               any_value(t.creator_seconds_since_last) AS creator_seconds_since_last,
               count(o.mint_id) AS known, coalesce(sum(o.hard_rug::INTEGER), 0) AS rugs,
               coalesce(sum(o.graduated::INTEGER), 0) AS creator_prior_graduations
        FROM today t LEFT JOIN outcome o
          ON o.creator = t.creator AND o.known_at < t.t0 AND o.t0 >= t.t0 - {HISTORY_SECONDS + lag}
        GROUP BY t.mint_id""")
    con.execute("""
        CREATE OR REPLACE TABLE prior AS
        SELECT coalesce(avg(hard_rug::INTEGER), 0) AS rate FROM known""")
    con.execute("""
        CREATE OR REPLACE TABLE linked AS
        SELECT DISTINCT t.creator, e.wallet FROM (SELECT DISTINCT creator FROM today) t
        JOIN known k ON k.creator = t.creator JOIN early e ON e.mint_id = k.mint_id""")
    con.execute(f"""
        CREATE OR REPLACE TABLE early_history AS
        SELECT t.mint_id, max(g.risk) AS early_pagerank_max, avg(g.risk) AS early_pagerank_mean,
               avg((coalesce(w.rugs, 0) + {RUG_PRIOR_WEIGHT} * p.rate) / (coalesce(w.tokens, 0) + {RUG_PRIOR_WEIGHT}))
                 AS early_wallet_rug_rate,
               avg((w.wallet IS NULL)::INTEGER) AS early_wallet_fresh_ratio,
               median(coalesce(w.tokens, 0)) AS early_wallet_prior_tokens,
               avg((l.wallet IS NOT NULL)::INTEGER) AS creator_linked_buyer_ratio
        FROM today t JOIN early e USING (mint_id) CROSS JOIN prior p
        LEFT JOIN wallet_record w ON w.wallet = e.wallet
        LEFT JOIN wallet_risk g ON g.wallet = e.wallet
        LEFT JOIN linked l ON l.creator = t.creator AND l.wallet = e.wallet
        GROUP BY t.mint_id""")
    con.execute(f"""
        CREATE OR REPLACE TABLE reuse AS
        SELECT a.mint_id, count(b.mint_id) AS symbol_reuse_6h
        FROM launch a JOIN launch b
          ON a.symbol = b.symbol AND b.t0 < a.t0 AND b.t0 >= a.t0 - {REUSE_WINDOW}
        WHERE a.mint_id IN (SELECT mint_id FROM today) GROUP BY a.mint_id""")


def load_regime(con: duckdb.DuckDBPyConnection) -> None:
    for name, table, column in (("launches", "launch", "t0"), ("graduations", "graduation", "tg")):
        con.execute(f"""
            CREATE TABLE IF NOT EXISTS count_{name} AS
            SELECT {column} AS moment, max(position) AS total FROM (
                SELECT {column}, row_number() OVER (ORDER BY {column}) AS position FROM {table})
            GROUP BY {column} ORDER BY moment""")


def assemble_query() -> str:
    cyclic = "2 * pi() * ((l.cut % 86400) / 86400.0)"
    derived = {
        "symbol_reuse_6h": "coalesce(u.symbol_reuse_6h, 0)",
        "creator_prior_launches": "h.creator_prior_launches",
        "creator_seconds_since_last": "h.creator_seconds_since_last",
        "creator_prior_graduations": "h.creator_prior_graduations",
        "creator_prior_rug_rate": f"(h.rugs + {RUG_PRIOR_WEIGHT} * p.rate)"
                                  f" / (h.known + {RUG_PRIOR_WEIGHT})",
        "creator_pagerank": "g.risk",
        "launches_last_hour": "coalesce(ln.total, 0) - coalesce(lp.total, 0)",
        "graduations_last_hour": "coalesce(gn.total, 0) - coalesce(gp.total, 0)",
        "hour_sin": f"sin({cyclic})",
        "hour_cos": f"cos({cyclic})",
    }
    early = {"early_pagerank_max", "early_pagerank_mean", "early_wallet_rug_rate", "early_wallet_fresh_ratio",
             "early_wallet_prior_tokens", "creator_linked_buyer_ratio"}
    columns: List[str] = []
    for name in FEATURES:
        source = derived.get(name) or (f"e.{name}" if name in early else f"l.{name}")
        columns.append(f"({source})::FLOAT AS {name}")
    meta = ", ".join(f"l.{name}" for name in META)
    return f"""
        SELECT {meta}, {", ".join(columns)}
        FROM local l CROSS JOIN prior p
        LEFT JOIN creator_history h USING (mint_id)
        LEFT JOIN early_history e USING (mint_id)
        LEFT JOIN reuse u USING (mint_id)
        LEFT JOIN wallet_risk g ON g.wallet = l.creator
        ASOF LEFT JOIN count_launches ln ON l.cut > ln.moment
        ASOF LEFT JOIN count_launches lp ON l.cut - {config.HOUR} > lp.moment
        ASOF LEFT JOIN count_graduations gn ON l.cut > gn.moment
        ASOF LEFT JOIN count_graduations gp ON l.cut - {config.HOUR} > gp.moment"""


def main() -> None:
    parser = argparse.ArgumentParser(prog="arc_antirug.history")
    parser.add_argument("--data", type=Path, nargs="+", required=True)
    parser.add_argument("--built", type=Path, nargs="+", required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--first-day", required=True)
    parser.add_argument("--last-day", required=True)
    parser.add_argument("--history-lag-days", type=int, default=0)
    parser.add_argument("--threads", type=int, default=2)
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)
    con = local_connection(args.threads)
    lag = args.history_lag_days * config.DAY
    load_history(con, args.built, args.data, lag)
    load_regime(con)
    for start in range(day_window(args.first_day)[0], day_window(args.last_day)[0] + 1, config.DAY):
        day = day_name(start)
        target = args.out / f"{day}.parquet"
        source = next((root / "local" / f"{day}.parquet" for root in args.built
                       if (root / "local" / f"{day}.parquet").exists()), None)
        if target.exists() or source is None:
            continue
        began = time.time()
        load_day_state(con, start, lag)
        load_token_history(con, source, lag)
        partial = target.with_suffix(".partial")
        con.execute(f"COPY ({assemble_query()}) TO '{partial}' (FORMAT parquet, COMPRESSION zstd)")
        partial.rename(target)
        print(f"{day} {time.time() - began:.0f}s", flush=True)


if __name__ == "__main__":
    main()
