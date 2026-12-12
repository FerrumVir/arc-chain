import argparse
import shutil
from pathlib import Path

from arc_antirug import config
from arc_antirug.collect import HUB, collect_coverage, connect, copy_to, fetch_json, signed_url

BASE_FEE_LAMPORTS = 5_000


def external_sources(revision: str, folder: str) -> str:
    entries = fetch_json(f"{HUB}/api/datasets/{config.EXTERNAL_REPO}/tree/{revision}/{folder}")
    urls = [signed_url(f"{HUB}/datasets/{config.EXTERNAL_REPO}/resolve/{revision}/{entry['path']}")
            for entry in entries if entry["path"].endswith(".parquet")]
    return "[" + ",".join(f"'{url}'" for url in urls) + "]"


def collect_external(out: Path, revision: str, threads: int) -> None:
    con = connect(threads=threads)
    for folder in ("trade", "swap", "txmeta", "reserves", "swap_bars_24h"):
        (out / folder).mkdir(parents=True, exist_ok=True)
    rows = out / "rows.parquet"
    if not rows.exists():
        copy_to(con, lambda: f"""
            SELECT hash(d.mint)::UBIGINT AS mint_id, hash(d.wallet)::UBIGINT AS wallet, d.slot, d.idx AS tx_index,
                   d.seq, d.ts::INTEGER AS ts, d.venue, d.side = 'buy' AS is_buy, d.mayhem, d.token_2022,
                   d.sol_lamports AS sol, d.token_amount AS tok, d.r1, d.r2, d.r3,
                   d.tip_lamports AS tip, d.fee_lamports AS fee, d.migration_pool
            FROM read_parquet({external_sources(revision, 'data')}) d
            JOIN read_parquet({external_sources(revision, 'launches')}) l USING (mint)
            WHERE NOT d.failed AND l.quote_mint = '{config.WSOL}'
              AND (d.venue = 'curve' OR d.migration_pool)""", rows)
    copy_to(con, lambda: f"""
        WITH flags AS (SELECT mint_id, bool_or(mayhem) AS mayhem, bool_or(token_2022) AS token_2022
                       FROM '{rows}' GROUP BY mint_id)
        SELECT hash(l.mint)::UBIGINT AS mint_id, l.mint, hash(l.creator)::UBIGINT AS creator,
               hash(l.payer)::UBIGINT AS signer, l.ts AS t0, l.slot AS slot0, l.idx AS tx0, l.name, l.symbol,
               f.token_2022, f.mayhem, l.quote_mint = '{config.WSOL}' AS sol_quoted
        FROM read_parquet({external_sources(revision, 'launches')}) l JOIN flags f ON f.mint_id = hash(l.mint)
        ORDER BY slot0, tx0""", out / "launches.parquet")
    copy_to(con, lambda: f"""
        SELECT hash(a)::UBIGINT AS mint_id, b AS pool, ts AS tg, slot AS slot_g, d::DOUBLE / 1e9 AS pool_sol,
               c::DOUBLE / 1e6 AS pool_tokens
        FROM read_parquet({external_sources(revision, 'events')}) WHERE kind = 'migrate' ORDER BY slot_g""",
            out / "graduations.parquet")
    copy_to(con, lambda: f"""
        SELECT mint_id, wallet, slot, tx_index, ts, is_buy, sol, tok, r1::BIGINT AS vsol, r2::BIGINT AS vtok,
               (r1 - r3)::BIGINT AS virtual_offset
        FROM '{rows}' WHERE venue = 'curve'""", out / "trade" / "external.parquet")
    copy_to(con, lambda: f"""
        SELECT mint_id, wallet, slot, tx_index, ts, is_buy, sol, tok FROM '{rows}' WHERE venue = 'pumpswap'""",
            out / "swap" / "external.parquet")
    copy_to(con, lambda: """
        SELECT NULL::UBIGINT AS mint_id, NULL::INTEGER AS minute, NULL::DOUBLE AS low, NULL::DOUBLE AS high,
               NULL::DOUBLE AS close, NULL::DOUBLE AS low_reserve_sol, NULL::DOUBLE AS reserve_sol,
               NULL::INTEGER AS sells WHERE false""", out / "swap_bars_24h" / "external.parquet")
    copy_to(con, lambda: f"""
        SELECT slot, tx_index, max(tip) AS tip, max(greatest(fee - {BASE_FEE_LAMPORTS}, 0)) AS priority_fee,
               1 AS num_signers
        FROM '{rows}' GROUP BY slot, tx_index""", out / "txmeta" / "external.parquet")
    copy_to(con, lambda: f"""
        SELECT mint_id, ts, slot, tx_index, seq, is_buy, sol, tok, r1 AS token_reserve, r2 AS sol_reserve,
               r3 AS virtual_quote
        FROM '{rows}' WHERE venue = 'pumpswap'""", out / "reserves" / "external.parquet")
    collect_coverage(con, out)


def main() -> None:
    parser = argparse.ArgumentParser(prog="arc_antirug.external")
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--sol-price", type=Path, required=True)
    parser.add_argument("--io-threads", type=int, default=2)
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(args.sol_price, args.out / "sol_price.parquet")
    collect_external(args.out, config.EXTERNAL_REVISION, args.io_threads)


if __name__ == "__main__":
    main()
