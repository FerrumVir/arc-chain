from typing import Iterable

import duckdb

from arc_antirug import config
from arc_antirug.config import LABELS, Snapshot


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
            SELECT k.mint_id, v.name AS snapshot, v.anchor, k.t0, k.tg,
                   CASE WHEN v.anchor = 'launch' THEN k.t0 ELSE k.tg END + v.seconds AS cut
            FROM token k CROSS JOIN (VALUES {rows}) v(name, anchor, seconds)
            WHERE v.anchor = 'launch' OR (k.tg IS NOT NULL AND k.tg - k.t0 <= {config.DAY} AND NOT k.mayhem)
        ), phase AS (
            SELECT * FROM candidate WHERE anchor = 'graduation' OR tg IS NULL OR tg >= cut
        )
        SELECT p.*, f.sol_usd, f.sol_return_24h
        FROM phase p ASOF JOIN sol_feed f ON p.cut >= f.known_at
        WHERE p.mint_id NOT IN (SELECT mint_id FROM unrecorded)
          AND NOT EXISTS (SELECT 1 FROM gap_trade g
                          WHERE g.gap_start < coalesce(least(p.tg, p.cut + {config.HORIZON}), p.cut + {config.HORIZON})
                            AND g.gap_end > p.t0)
          AND NOT (p.tg IS NOT NULL AND EXISTS (
                SELECT 1 FROM gap_swap g WHERE g.gap_start < p.cut + {config.HORIZON} AND g.gap_end > p.tg))""")


def load_labels(con: duckdb.DuckDBPyConnection) -> None:
    con.execute("""
        CREATE OR REPLACE TABLE entry AS
        SELECT s.mint_id, s.snapshot, arg_max(e.price, e.seq) AS price,
               2 * arg_max(e.real_sol, e.seq) FILTER (e.price IS NOT NULL) AS liquidity_sol
        FROM snapshot s JOIN event e ON e.mint_id = s.mint_id AND e.ts < s.cut AND e.price IS NOT NULL
        GROUP BY ALL""")
    con.execute(f"""
        CREATE OR REPLACE TABLE label AS
        WITH path AS (
            SELECT s.mint_id, s.snapshot, any_value(s.sol_usd) AS sol_usd,
                   min(b.price) AS low, max(b.price) AS high, arg_max(b.price, b.tick) AS last_price,
                   min(b.liquidity_sol) AS low_liquidity, arg_max(b.liquidity_sol, b.tick) AS last_liquidity,
                   coalesce(sum(b.volume_sol), 0) AS volume_sol, coalesce(sum(b.sells), 0) AS sells
            FROM snapshot s LEFT JOIN priced_bar b
              ON b.mint_id = s.mint_id AND b.tick >= s.cut AND b.tick <= s.cut + {config.HORIZON}
            GROUP BY ALL
        ), buyers AS (
            SELECT s.mint_id, s.snapshot, count(DISTINCT e.wallet) AS buyers
            FROM snapshot s JOIN event e
              ON e.mint_id = s.mint_id AND e.ts >= s.cut AND e.ts <= s.cut + {config.HORIZON} AND e.is_buy
            GROUP BY ALL
        ), outcome AS (
            SELECT p.mint_id, p.snapshot, e.price AS entry_price, p.sol_usd, p.sells,
                   coalesce(b.buyers, 0) AS buyers, p.volume_sol * p.sol_usd AS volume_usd,
                   least(coalesce(p.low, e.price), e.price) AS low,
                   greatest(coalesce(p.high, e.price), e.price) AS high,
                   coalesce(p.last_price, e.price) AS last_price, e.liquidity_sol AS entry_liquidity,
                   least(coalesce(p.low_liquidity, e.liquidity_sol), e.liquidity_sol) AS low_liquidity,
                   coalesce(p.last_liquidity, e.liquidity_sol) AS last_liquidity
            FROM path p JOIN entry e USING (mint_id, snapshot) LEFT JOIN buyers b USING (mint_id, snapshot)
        ), parts AS (
            SELECT *, low <= {1 - LABELS.price_drop} * entry_price AS rug_price_drop,
                   last_price <= {1 - LABELS.unrecovered_drawdown} * high AS rug_drawdown,
                   low_liquidity <= {1 - LABELS.liquidity_drain} * entry_liquidity AS rug_liquidity_drain,
                   last_liquidity * sol_usd < {LABELS.liquidity_floor_usd} AS rug_liquidity_floor,
                   buyers >= {LABELS.sell_lock_min_buyers} AND sells = 0 AS rug_sell_lock
            FROM outcome
        )
        SELECT mint_id, snapshot, entry_price, last_price / entry_price - 1 AS return_4h,
               low / entry_price - 1 AS worst_return_4h, last_liquidity * sol_usd AS liquidity_usd_4h,
               volume_usd AS volume_usd_4h, rug_price_drop, rug_drawdown, rug_liquidity_drain,
               rug_liquidity_floor, rug_sell_lock,
               rug_price_drop OR rug_drawdown OR rug_liquidity_drain OR rug_sell_lock AS y_dump_4h,
               rug_price_drop OR rug_drawdown OR rug_liquidity_drain OR rug_liquidity_floor
                   OR rug_sell_lock AS y_rug_4h,
               NOT (rug_price_drop OR rug_drawdown OR rug_liquidity_drain OR rug_liquidity_floor OR rug_sell_lock)
                   AND low > {1 - LABELS.survive_drawdown} * entry_price
                   AND last_liquidity * sol_usd >= {LABELS.survive_liquidity_usd}
                   AND volume_usd >= {LABELS.survive_volume_usd} AS y_survive_4h
        FROM parts""")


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
