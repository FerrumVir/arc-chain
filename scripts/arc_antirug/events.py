from pathlib import Path
from typing import Tuple

import duckdb

from arc_antirug import config


def local_connection(threads: int = 2, memory: str = "14GB") -> duckdb.DuckDBPyConnection:
    con = duckdb.connect()
    con.execute("SET timezone='UTC'")
    con.execute(f"SET threads={threads}")
    con.execute(f"SET memory_limit='{memory}'")
    con.execute("SET preserve_insertion_order=false")
    return con


def load_tokens(con: duckdb.DuckDBPyConnection, data: Path, window: Tuple[int, int]) -> None:
    start, end = window
    con.execute(f"""
        CREATE OR REPLACE TABLE token AS
        SELECT l.*, CASE WHEN g.tg >= l.t0 THEN g.tg END AS tg, g.pool_sol, g.pool_tokens,
               CASE WHEN g.pool_sol >= {config.POOL_STANDARD_MIGRATION_SOL} THEN {config.POOL_VIRTUAL_SOL} ELSE 0 END
                 AS pool_virtual_sol, coalesce(g.pool_sol < {config.POOL_STANDARD_MIGRATION_SOL}, false) AS micro_pool
        FROM '{data}/launches.parquet' l LEFT JOIN '{data}/graduations.parquet' g USING (mint_id)
        WHERE l.sol_quoted AND l.t0 >= {start} AND l.t0 < {end}""")


def load_events(con: duckdb.DuckDBPyConnection, data: Path, window: Tuple[int, int]) -> None:
    start, end = window
    last = end + config.DAY + config.POST_RETENTION
    con.execute(f"""
        CREATE OR REPLACE TABLE event AS
        WITH curve AS (
            SELECT DISTINCT t.mint_id, t.ts, t.slot, coalesce(t.tx_index, 0) AS tx, t.wallet, t.is_buy,
                   t.sol / 1e9 AS sol, t.tok / 1e6 AS tok, t.vsol / 1e9 AS pool_sol, t.vtok / 1e6 AS pool_tok,
                   greatest(t.vsol - t.virtual_offset, 0) / 1e9 AS real_sol
            FROM '{data}/trade/*.parquet' t
            WHERE t.ts >= {start} AND t.ts < {last} AND t.mint_id IN (SELECT mint_id FROM token)
        ), amm AS (
            SELECT DISTINCT s.mint_id, s.ts, s.slot, coalesce(s.tx_index, 0) AS tx, s.wallet, s.is_buy,
                   s.sol / 1e9 AS sol, s.tok / 1e6 AS tok
            FROM '{data}/swap/*.parquet' s
            WHERE s.ts >= {start} AND s.ts < {last} AND s.mint_id IN (SELECT mint_id FROM token)
        ), quoted AS (
            SELECT a.*, k.pool_virtual_sol,
                   CASE WHEN a.sol >= {config.MIN_PRICED_SOL} AND a.tok > 0 THEN a.sol / a.tok END AS price,
                   sqrt(k.pool_sol * k.pool_tokens * a.sol / nullif(a.tok, 0)) AS pool_sol
            FROM amm a JOIN token k USING (mint_id)
        ), merged AS (
            SELECT mint_id, ts, slot, tx, wallet, is_buy, sol, tok, false AS amm,
                   pool_sol / nullif(pool_tok, 0) AS price, pool_sol, real_sol,
                   CASE WHEN is_buy THEN -pool_tok ELSE pool_tok END AS tie
            FROM curve
            UNION ALL
            SELECT mint_id, ts, slot, tx, wallet, is_buy, sol, tok, true, price, pool_sol,
                   CASE WHEN price IS NOT NULL THEN greatest(pool_sol - pool_virtual_sol, 0) END AS real_sol, 0 AS tie
            FROM quoted
        )
        SELECT *, row_number() OVER (PARTITION BY mint_id ORDER BY slot, amm, tx, tie) AS seq FROM merged""")


def load_bars(con: duckdb.DuckDBPyConnection, data: Path) -> None:
    con.execute(f"""
        CREATE OR REPLACE TABLE bar AS
        SELECT e.mint_id, (e.ts // {config.BAR_SECONDS}) * {config.BAR_SECONDS} AS tick, e.amm,
               CASE WHEN e.amm THEN sum(e.sol) FILTER (e.price IS NOT NULL) / sum(e.tok) FILTER (e.price IS NOT NULL)
                    ELSE arg_max(e.price, e.seq) END AS close,
               arg_max(e.real_sol, e.seq) FILTER (e.price IS NOT NULL) AS real_sol,
               sum(e.sol) AS volume_sol, count(*) FILTER (NOT e.is_buy) AS sells
        FROM event e GROUP BY e.mint_id, (e.ts // {config.BAR_SECONDS}) * {config.BAR_SECONDS}, e.amm""")
    con.execute("""
        CREATE OR REPLACE TABLE priced_bar AS
        SELECT b.mint_id, b.tick, b.amm, b.close AS price, b.volume_sol, b.sells,
               2 * CASE WHEN b.close IS NULL THEN NULL
                        WHEN b.amm THEN greatest(sqrt(k.pool_sol * k.pool_tokens * b.close) - k.pool_virtual_sol, 0)
                        ELSE b.real_sol END AS liquidity_sol
        FROM bar b JOIN token k USING (mint_id)""")
    con.execute(f"""
        CREATE OR REPLACE TABLE path_bar AS
        SELECT mint_id, tick, price AS low, price AS high, price AS close, liquidity_sol AS low_liquidity,
               liquidity_sol, sells
        FROM priced_bar
        UNION ALL
        SELECT f.mint_id, f.minute, f.low, f.high, f.close, 2 * f.low_reserve_sol, 2 * f.reserve_sol, f.sells
        FROM '{data}/swap_bars_24h/*.parquet' f JOIN token k USING (mint_id)
        WHERE f.minute >= k.tg + {config.POST_RETENTION}""")


def load_gaps(con: duckdb.DuckDBPyConnection, data: Path) -> None:
    for kind in ("trade", "swap"):
        con.execute(f"""
            CREATE OR REPLACE TABLE gap_{kind} AS
            WITH ticks AS (SELECT tick, lead(tick) OVER (ORDER BY tick) AS following
                           FROM '{data}/coverage_{kind}.parquet')
            SELECT tick + 10 AS gap_start, following AS gap_end FROM ticks
            WHERE following - tick > {config.MAX_STREAM_GAP}
            UNION ALL SELECT 0, min(tick) FROM ticks
            UNION ALL SELECT max(tick) + 10, 9999999999 FROM ticks""")


def load_price_feed(con: duckdb.DuckDBPyConnection, data: Path) -> None:
    con.execute(f"""
        CREATE OR REPLACE TABLE sol_feed AS
        SELECT s.known_at, s.sol_usd, s.sol_usd / p.sol_usd - 1 AS sol_return_24h
        FROM '{data}/sol_price.parquet' s
        ASOF LEFT JOIN '{data}/sol_price.parquet' p ON s.known_at - {config.DAY} >= p.known_at""")
