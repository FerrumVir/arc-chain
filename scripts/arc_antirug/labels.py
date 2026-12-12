from typing import Iterable

import duckdb

from arc_antirug import config
from arc_antirug.config import LABELS, Snapshot
from arc_antirug.schema import LABEL_PARTS


def snapshot_rows(snapshots: Iterable[Snapshot]) -> str:
    return ", ".join(f"('{s.name}', '{s.anchor}', {s.offset})" for s in snapshots)


def load_unrecorded_graduations(con: duckdb.DuckDBPyConnection) -> None:
    con.execute(f"""
        CREATE OR REPLACE TABLE unrecorded AS
        SELECT DISTINCT e.mint_id FROM event e JOIN token k USING (mint_id)
        WHERE k.tg IS NULL AND NOT e.amm AND abs(e.tie) <= {config.CURVE_COMPLETE_TOKENS}""")


def load_snapshots(con: duckdb.DuckDBPyConnection) -> None:
    load_unrecorded_graduations(con)
    rows = snapshot_rows(config.PRE_SNAPSHOTS + config.POST_SNAPSHOTS)
    con.execute(f"""
        CREATE OR REPLACE TABLE snapshot AS
        WITH candidate AS (
            SELECT k.mint_id, v.name AS snapshot, v.anchor, k.t0, k.tg, k.micro_pool,
                   CASE WHEN v.anchor = 'launch' THEN k.t0 ELSE k.tg END + v.seconds AS cut
            FROM token k CROSS JOIN (VALUES {rows}) v(name, anchor, seconds)
            WHERE v.anchor = 'launch' OR (k.tg IS NOT NULL AND k.tg - k.t0 <= {config.DAY})
        ), phase AS (
            SELECT * FROM candidate WHERE anchor = 'graduation' OR tg IS NULL OR tg >= cut
        )
        SELECT p.*, f.sol_usd, f.sol_return_24h,
               p.tg IS NOT NULL AND p.tg <= p.cut + {config.HORIZON} AND NOT p.micro_pool AS real_pool_4h,
               NOT EXISTS (SELECT 1 FROM gap_swap g WHERE g.gap_start < p.cut + {config.DAY}
                                                      AND g.gap_end > p.cut + {config.HORIZON}) AS covered_24h
        FROM phase p ASOF JOIN sol_feed f ON p.cut >= f.known_at
        WHERE p.mint_id NOT IN (SELECT mint_id FROM unrecorded)
          AND NOT EXISTS (SELECT 1 FROM gap_trade g
                          WHERE g.gap_start < coalesce(least(p.tg, p.cut + {config.HORIZON}), p.cut + {config.HORIZON})
                            AND g.gap_end > p.t0)
          AND NOT (p.tg IS NOT NULL AND EXISTS (
                SELECT 1 FROM gap_swap g WHERE g.gap_start < p.cut + {config.HORIZON} AND g.gap_end > p.tg))""")


def load_horizon_outcomes(con: duckdb.DuckDBPyConnection) -> None:
    horizons = ", ".join(f"('{name}', {seconds})" for name, seconds in config.HORIZONS)
    con.execute("""
        CREATE OR REPLACE TABLE entry AS
        SELECT s.mint_id, s.snapshot, arg_max(e.price, e.seq) AS price,
               2 * arg_max(e.real_sol, e.seq) FILTER (e.price IS NOT NULL) AS liquidity_sol
        FROM snapshot s JOIN event e ON e.mint_id = s.mint_id AND e.ts < s.cut AND e.price IS NOT NULL
        GROUP BY ALL""")
    con.execute(f"""
        CREATE OR REPLACE TABLE horizon_outcome AS
        WITH target AS (
            SELECT s.*, h.name AS horizon, h.seconds FROM snapshot s CROSS JOIN (VALUES {horizons}) h(name, seconds)
        ), path AS (
            SELECT s.mint_id, s.snapshot, s.horizon, s.seconds, any_value(s.anchor) AS anchor,
                   any_value(s.sol_usd) AS sol_usd, min(b.low) AS low, max(b.high) AS high,
                   arg_max(b.close, b.tick) AS last_price, min(b.low_liquidity) AS low_liquidity,
                   max(b.liquidity_sol) AS high_liquidity, arg_max(b.liquidity_sol, b.tick) AS last_liquidity,
                   coalesce(sum(b.sells), 0) AS sells
            FROM target s LEFT JOIN path_bar b
              ON b.mint_id = s.mint_id AND b.tick >= s.cut AND b.tick <= s.cut + s.seconds
            GROUP BY s.mint_id, s.snapshot, s.horizon, s.seconds
        ), buyers AS (
            SELECT s.mint_id, s.snapshot, s.horizon, count(DISTINCT e.wallet) AS buyers
            FROM target s JOIN event e
              ON e.mint_id = s.mint_id AND e.ts >= s.cut AND e.ts <= s.cut + least(s.seconds, {config.HORIZON}) AND e.is_buy
            GROUP BY ALL
        ), outcome AS (
            SELECT p.mint_id, p.snapshot, p.horizon, p.seconds, p.anchor, p.sells, coalesce(b.buyers, 0) AS buyers,
                   e.price AS entry_price, least(coalesce(p.low, e.price), e.price) AS low,
                   greatest(coalesce(p.high, e.price), e.price) AS high, coalesce(p.last_price, e.price) AS last_price,
                   e.liquidity_sol AS entry_liquidity,
                   least(coalesce(p.low_liquidity, e.liquidity_sol), e.liquidity_sol) AS low_liquidity,
                   greatest(coalesce(p.high_liquidity, e.liquidity_sol), e.liquidity_sol) * p.sol_usd AS best_liquidity_usd,
                   coalesce(p.last_liquidity, e.liquidity_sol) * p.sol_usd AS last_liquidity_usd
            FROM path p JOIN entry e USING (mint_id, snapshot) LEFT JOIN buyers b USING (mint_id, snapshot, horizon)
        )
        SELECT mint_id, snapshot, horizon, seconds, last_liquidity_usd,
               low <= {1 - LABELS.price_drop} * entry_price AS rug_price_drop,
               last_price <= {1 - LABELS.unrecovered_drawdown} * high AS rug_drawdown,
               low_liquidity <= {1 - LABELS.liquidity_drain} * entry_liquidity AS rug_liquidity_drain,
               last_liquidity_usd < {LABELS.liquidity_floor_usd}
                 AND (anchor = 'graduation' OR seconds >= {config.HORIZON}
                      OR best_liquidity_usd >= {LABELS.liquidity_floor_usd}) AS rug_liquidity_floor,
               buyers >= {LABELS.sell_lock_min_buyers} AND sells = 0 AS rug_sell_lock
        FROM outcome""")


def load_drawdown(con: duckdb.DuckDBPyConnection) -> None:
    con.execute(f"""
        CREATE OR REPLACE TABLE drawdown AS
        WITH walk AS (
            SELECT s.mint_id, s.snapshot, b.low, e.price AS entry_price,
                   max(b.high) OVER (PARTITION BY s.mint_id, s.snapshot ORDER BY b.tick
                                     ROWS UNBOUNDED PRECEDING) AS peak
            FROM snapshot s JOIN entry e USING (mint_id, snapshot)
            JOIN path_bar b ON b.mint_id = s.mint_id AND b.tick >= s.cut AND b.tick <= s.cut + {config.HORIZON}
            WHERE b.low IS NOT NULL
        )
        SELECT mint_id, snapshot, max(1 - low / greatest(peak, entry_price)) AS mdd_4h FROM walk GROUP BY ALL""")


def load_labels(con: duckdb.DuckDBPyConnection) -> None:
    load_horizon_outcomes(con)
    load_drawdown(con)
    parts = " OR ".join(LABEL_PARTS)
    failures = ", ".join(f"bool_or({parts}) FILTER (seconds <= {seconds}) AS fail_{name}"
                         for name, seconds in config.HORIZONS)
    reasons = ", ".join(f"bool_or({part}) FILTER (seconds = {config.HORIZON}) AS {part}" for part in LABEL_PARTS)
    con.execute(f"""
        CREATE OR REPLACE TABLE label AS
        WITH wide AS (
            SELECT mint_id, snapshot, {failures}, {reasons},
                   bool_or({parts}) FILTER (seconds = {config.HORIZON}) AS y_rug_4h,
                   max(last_liquidity_usd) FILTER (seconds = {config.HORIZON}) AS liquidity_usd_4h
            FROM horizon_outcome GROUP BY mint_id, snapshot
        )
        SELECT w.* EXCLUDE (fail_24h),
               CASE WHEN w.fail_4h THEN true WHEN s.real_pool_4h AND s.covered_24h THEN w.fail_24h END AS fail_24h,
               coalesce(least(greatest(d.mdd_4h, 0), 1), 0) AS mdd_4h, s.real_pool_4h AS grad_real_4h
        FROM wide w JOIN snapshot s USING (mint_id, snapshot) LEFT JOIN drawdown d USING (mint_id, snapshot)""")


def load_outcomes(con: duckdb.DuckDBPyConnection, min_peak_sol: float = 10.0) -> None:
    con.execute(f"""
        CREATE OR REPLACE TABLE outcome AS
        SELECT k.mint_id, k.creator, k.signer, k.t0, k.slot0, k.t0 + {config.HORIZON + config.LABEL_SLACK} AS known_at,
               coalesce(k.tg <= k.t0 + {config.HORIZON}, k.mint_id IN (SELECT mint_id FROM unrecorded)) AS graduated,
               coalesce(max(b.liquidity_sol) >= {2 * min_peak_sol}
                        AND arg_max(b.price, b.tick) <= {1 - LABELS.price_drop} * max(b.price), false) AS hard_rug
        FROM token k LEFT JOIN priced_bar b
          ON b.mint_id = k.mint_id AND b.tick <= k.t0 + {config.HORIZON}
        GROUP BY k.mint_id, k.creator, k.signer, k.t0, k.slot0, k.tg""")
