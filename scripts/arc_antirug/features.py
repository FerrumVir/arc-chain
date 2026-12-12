import duckdb

from arc_antirug import config

EARLY_SECONDS = config.PRE_SNAPSHOTS[0].offset
EARLY_WALLET_LIMIT = 50
SNIPE_SLOTS = 3
DUST_SUPPLY_RATIO = 1e-5
SLIPPAGE_USD = 1_000.0
INITIAL_PRICE = 30.0 / 1_073_000_000.0


def load_snapshot_events(con: duckdb.DuckDBPyConnection) -> None:
    con.execute("""
        CREATE OR REPLACE TABLE seen AS
        SELECT s.mint_id, s.snapshot, s.cut, s.t0, s.sol_usd, k.creator, e.seq, e.ts, e.slot - k.slot0 AS slot_delta,
               e.slot, e.tx, e.wallet, e.is_buy, e.sol, e.tok, e.price, e.pool_sol, e.real_sol
        FROM snapshot s JOIN token k USING (mint_id)
        JOIN event e ON e.mint_id = s.mint_id AND e.ts < s.cut""")


def load_holder_features(con: duckdb.DuckDBPyConnection) -> None:
    con.execute("""
        CREATE OR REPLACE TABLE position AS
        SELECT mint_id, snapshot, wallet, any_value(wallet = creator) AS is_creator,
               greatest(sum(CASE WHEN is_buy THEN tok ELSE -tok END), 0) AS held,
               coalesce(sum(tok) FILTER (is_buy), 0) AS bought,
               coalesce(sum(tok) FILTER (is_buy AND slot_delta <= 3), 0) AS bundle_bought,
               count(*) FILTER (is_buy) AS buys, count(*) FILTER (NOT is_buy) AS sells
        FROM seen GROUP BY mint_id, snapshot, wallet""")
    con.execute(f"""
        CREATE OR REPLACE TABLE holder_feature AS
        WITH ranked AS (
            SELECT *, row_number() OVER (PARTITION BY mint_id, snapshot ORDER BY held DESC, wallet) AS place,
                   count(*) FILTER (held > 0) OVER (PARTITION BY mint_id, snapshot) AS holders,
                   sum(held) OVER (PARTITION BY mint_id, snapshot) AS circulating
            FROM position
        )
        SELECT mint_id, snapshot, any_value(holders) AS holder_count,
               max(held) / nullif(any_value(circulating), 0) AS top1_share,
               sum(held) FILTER (place <= 5) / nullif(any_value(circulating), 0) AS top5_share,
               sum(held) FILTER (place <= 10) / nullif(any_value(circulating), 0) AS top10_share,
               1 + 1.0 / nullif(any_value(holders), 0)
                 - 2 * sum(place * held) FILTER (held > 0)
                   / nullif(any_value(holders) * any_value(circulating), 0) AS holder_gini,
               sum(held * held) / nullif(any_value(circulating) * any_value(circulating), 0) AS holder_hhi,
               count(*) FILTER (held > 0 AND held < {DUST_SUPPLY_RATIO * config.SUPPLY_TOKENS})
                 / nullif(any_value(holders), 0)::DOUBLE AS dust_wallet_ratio,
               coalesce(sum(held) FILTER (is_creator), 0) / nullif(any_value(circulating), 0) AS creator_share,
               1 - sum(held) FILTER (is_creator) / nullif(sum(bought) FILTER (is_creator), 0) AS creator_sold_ratio,
               any_value(circulating) / {config.SUPPLY_TOKENS} AS circulating_ratio,
               any_value(holders) / nullif(count(*) FILTER (buys > 0), 0)::DOUBLE AS retained_buyer_ratio,
               count(*) FILTER (buys > 0 AND sells > 0) / count(*)::DOUBLE AS two_sided_wallet_ratio,
               count(*) FILTER (bundle_bought > 0 AND NOT is_creator) AS bundle_wallets,
               sum(least(held, bundle_bought)) / nullif(sum(bundle_bought), 0) AS bundle_held_ratio
        FROM ranked GROUP BY mint_id, snapshot""")


def load_flow_features(con: duckdb.DuckDBPyConnection) -> None:
    con.execute(f"""
        CREATE OR REPLACE TABLE flow_feature AS
        WITH flow AS (
            SELECT mint_id, snapshot, any_value(cut) AS cut, any_value(t0) AS t0, any_value(sol_usd) AS usd,
                   arg_max(price, seq) AS price, max(price) AS peak,
                   arg_max(pool_sol, seq) FILTER (price IS NOT NULL) AS pool_sol,
                   arg_max(real_sol, seq) FILTER (price IS NOT NULL) AS real_sol,
                   arg_max(price, seq) FILTER (ts < cut - 60) AS price_minute_ago,
                   sum(sol) AS volume, coalesce(sum(sol) FILTER (ts >= cut - {config.HOUR}), 0) AS volume_hour,
                   coalesce(sum(sol) FILTER (is_buy), 0) AS buy_volume,
                   max(sol) FILTER (is_buy) AS largest_buy, count(*) AS trades,
                   count(*) FILTER (is_buy) AS buys, count(*) FILTER (ts >= cut - 30) AS recent,
                   count(DISTINCT wallet) AS wallets, count(DISTINCT wallet) FILTER (is_buy) AS buyers,
                   max(ts) AS last_ts
            FROM seen GROUP BY mint_id, snapshot
        )
        SELECT mint_id, snapshot, cut - t0 AS snapshot_age_seconds, price / {INITIAL_PRICE} AS price_multiple,
               price * {config.SUPPLY_TOKENS} * usd AS mcap_usd, 2 * real_sol * usd AS liquidity_usd,
               2 * real_sol / nullif(price * {config.SUPPLY_TOKENS}, 0) AS liq_to_mcap,
               greatest({SLIPPAGE_USD} / usd / ({SLIPPAGE_USD} / usd + pool_sol),
                        1 - real_sol * usd / {SLIPPAGE_USD}) AS sell_slippage_1k,
               volume * usd AS volume_usd, volume_hour / (2 * greatest(real_sol, 0.01)) AS vol_1h_to_liq,
               trades AS trade_count, buys / trades::DOUBLE AS buy_count_ratio,
               buy_volume / nullif(volume, 0) AS buy_sol_ratio, buyers AS distinct_buyers,
               trades / wallets::DOUBLE AS trades_per_wallet, 1 - price / nullif(peak, 0) AS drawdown_from_peak,
               price / nullif(price_minute_ago, 0) - 1 AS return_last_minute, recent AS trades_last_30s,
               cut - last_ts AS seconds_since_last_trade, largest_buy / nullif(buy_volume, 0) AS largest_buy_share
        FROM flow""")


def load_bundle_features(con: duckdb.DuckDBPyConnection, data: str) -> None:
    con.execute(f"""
        CREATE OR REPLACE TABLE bundle_feature AS
        WITH opening AS (
            SELECT e.mint_id, e.slot, e.tx, e.slot - k.slot0 AS slot_delta, e.wallet, e.sol, e.tok,
                   e.wallet = k.creator AS is_creator, k.t0
            FROM event e JOIN token k USING (mint_id)
            WHERE e.is_buy AND NOT e.amm AND e.ts - k.t0 < {EARLY_SECONDS}
        ), bounds AS (SELECT min(slot) AS low, max(slot) AS high FROM opening
        ), meta AS (
            SELECT m.slot, coalesce(m.tx_index, 0) AS tx, max(m.tip) / 1e9 AS tip, max(m.priority_fee) / 1e9 AS fee
            FROM '{data}/txmeta/*.parquet' m, bounds
            WHERE m.slot BETWEEN bounds.low AND bounds.high GROUP BY ALL
        ), per_tx AS (
            SELECT DISTINCT o.mint_id, o.slot, o.tx, o.slot_delta, m.tip, m.fee
            FROM opening o JOIN meta m ON o.slot = m.slot AND o.tx = m.tx
        ), fees AS (
            SELECT mint_id, median(fee) AS priority_fee_median,
                   avg((tip > 0)::INTEGER) FILTER (slot_delta <= {SNIPE_SLOTS}) AS tipped_trade_ratio,
                   coalesce(sum(tip) FILTER (slot_delta <= {SNIPE_SLOTS}), 0) AS tip_sol
            FROM per_tx GROUP BY mint_id
        ), sizes AS (
            SELECT mint_id,
                   count(DISTINCT wallet) FILTER (slot_delta = 0 AND NOT is_creator) AS slot0_buyers,
                   coalesce(sum(sol) FILTER (slot_delta = 0), 0) AS slot0_sol,
                   coalesce(sum(tok) FILTER (slot_delta = 0), 0) / {config.SUPPLY_TOKENS} AS slot0_token_share,
                   count(DISTINCT wallet) FILTER (slot_delta BETWEEN 1 AND {SNIPE_SLOTS}) AS snipe_buyers,
                   coalesce(sum(tok) FILTER (slot_delta BETWEEN 1 AND {SNIPE_SLOTS}), 0)
                     / {config.SUPPLY_TOKENS} AS snipe_token_share,
                   stddev_samp(sol) FILTER (slot_delta <= {SNIPE_SLOTS})
                     / nullif(avg(sol) FILTER (slot_delta <= {SNIPE_SLOTS}), 0) AS bundle_size_dispersion,
                   coalesce(sum(sol) FILTER (is_creator AND slot_delta = 0), 0) AS creator_initial_buy_sol
            FROM opening GROUP BY mint_id
        )
        SELECT s.*, f.priority_fee_median, f.tipped_trade_ratio, f.tip_sol
        FROM sizes s LEFT JOIN fees f USING (mint_id)""")


def load_early_wallets(con: duckdb.DuckDBPyConnection) -> None:
    con.execute(f"""
        CREATE OR REPLACE TABLE early AS
        SELECT e.mint_id, e.wallet, min(e.seq) AS first_seq, min(e.slot - k.slot0) AS slot_delta, any_value(k.t0) AS t0
        FROM event e JOIN token k USING (mint_id)
        WHERE e.is_buy AND NOT e.amm AND e.ts - k.t0 < {EARLY_SECONDS} AND e.wallet <> k.creator
        GROUP BY e.mint_id, e.wallet
        QUALIFY row_number() OVER (PARTITION BY e.mint_id ORDER BY first_seq) <= {EARLY_WALLET_LIMIT}""")


def local_feature_query() -> str:
    return """
        SELECT s.mint_id, k.mint, s.snapshot, s.cut, s.t0, s.sol_usd, s.sol_return_24h, k.creator,
               k.token_2022::INTEGER AS token_2022, k.mayhem::INTEGER AS is_mayhem_mode,
               (k.creator = k.signer)::INTEGER AS creator_is_signer,
               length(coalesce(k.name, '')) AS name_length, length(coalesce(k.symbol, '')) AS symbol_length,
               (s.anchor = 'graduation' AND k.tg = k.t0)::INTEGER AS grad_same_second, s.micro_pool,
               h.* EXCLUDE (mint_id, snapshot, bundle_wallets), f.* EXCLUDE (mint_id, snapshot),
               b.* EXCLUDE (mint_id), l.* EXCLUDE (mint_id, snapshot)
        FROM snapshot s JOIN token k USING (mint_id)
        JOIN label l USING (mint_id, snapshot)
        JOIN holder_feature h USING (mint_id, snapshot)
        JOIN flow_feature f USING (mint_id, snapshot)
        LEFT JOIN bundle_feature b USING (mint_id)"""
