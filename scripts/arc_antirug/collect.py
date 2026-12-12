import argparse
import hashlib
import json
import time
import urllib.error
import urllib.request
from pathlib import Path
from typing import Any, Callable, Dict, Iterable, List, Optional, Tuple

import duckdb

from arc_antirug import config

HUB = "https://huggingface.co"
COINBASE = "https://api.exchange.coinbase.com/products/SOL-USD/candles"
KINDS = ("create", "graduate", "trade", "txmeta", "swap")
ATTEMPTS = 6
FOLLOW_STAGE = "swap_bars_24h"


def connect(memory: str = "12GB", threads: int = 2) -> duckdb.DuckDBPyConnection:
    con = duckdb.connect()
    con.execute("INSTALL httpfs")
    con.execute("LOAD httpfs")
    con.execute("SET timezone='UTC'")
    con.execute("SET enable_http_metadata_cache=true")
    con.execute("SET allow_asterisks_in_http_paths=true")
    con.execute(f"SET memory_limit='{memory}'")
    con.execute(f"SET threads={threads}")
    return con


def fetch_json(url: str) -> Any:
    request = urllib.request.Request(url, headers={"User-Agent": "arc-antirug-collector"})
    for attempt in range(ATTEMPTS):
        try:
            with urllib.request.urlopen(request, timeout=60) as response:
                return json.load(response)
        except OSError:
            if attempt == ATTEMPTS - 1:
                raise
            time.sleep(2 ** attempt)
    raise RuntimeError("unreachable")


def classify(paths: Iterable[Dict[str, Any]]) -> Dict[str, List[Dict[str, Any]]]:
    grouped: Dict[str, List[Dict[str, Any]]] = {kind: [] for kind in KINDS}
    for entry in paths:
        parts = entry["path"].split("/")
        if entry["type"] == "file" and len(parts) > 1 and parts[-2] in grouped:
            grouped[parts[-2]].append({"path": entry["path"], "size": entry["size"]})
    return {kind: sorted(files, key=lambda f: f["path"].rsplit("/", 1)[-1]) for kind, files in grouped.items()}


def source_files() -> Dict[str, List[Dict[str, Any]]]:
    url = (f"{HUB}/api/datasets/{config.SOURCE_REPO}/tree/{config.SOURCE_REVISION}"
           "?recursive=true&limit=1000")
    entries = fetch_json(url)
    if len(entries) >= 1000:
        raise RuntimeError("source listing is paginated; raise the page limit")
    return classify(entries)


def source_url(path: str) -> str:
    return f"{HUB}/datasets/{config.SOURCE_REPO}/resolve/{config.SOURCE_REVISION}/{path}"


class KeepRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req: Any, fp: Any, code: int, msg: str, headers: Any, newurl: str) -> None:
        return None


def retry_delay(headers: Any, attempt: int) -> float:
    stated: Optional[str] = headers.get("Retry-After") if headers is not None else None
    return float(stated) + 2 if stated and stated.isdigit() else float(5 * 2 ** attempt)


def signed_url(url: str) -> str:
    opener = urllib.request.build_opener(KeepRedirect)
    request = urllib.request.Request(url, method="HEAD", headers={"User-Agent": "arc-antirug-collector"})
    for attempt in range(ATTEMPTS):
        try:
            with opener.open(request, timeout=60):
                return url
        except urllib.error.HTTPError as error:
            if error.code in (301, 302, 303, 307, 308):
                location = str(error.headers["Location"])
                return location if location.startswith("http") else HUB + location
            if error.code != 429 and error.code < 500:
                raise
            time.sleep(retry_delay(error.headers, attempt))
        except urllib.error.URLError:
            time.sleep(retry_delay(None, attempt))
    raise RuntimeError(f"could not resolve {url}")


def run_with_retry(con: duckdb.DuckDBPyConnection, sql: Callable[[], str]) -> None:
    for attempt in range(ATTEMPTS):
        try:
            con.execute(sql())
            return
        except (duckdb.HTTPException, duckdb.IOException, duckdb.SerializationException) as error:
            if attempt == ATTEMPTS - 1:
                raise
            print(f"retry {attempt + 1}: {str(error)[:160]}", flush=True)
            time.sleep(15 * 2 ** attempt)


def copy_to(con: duckdb.DuckDBPyConnection, query: Callable[[], str], target: Path) -> None:
    partial = target.with_suffix(".partial")
    run_with_retry(con, lambda: f"COPY ({query()}) TO '{partial}' (FORMAT parquet, COMPRESSION zstd)")
    partial.rename(target)


def url_list(files: List[Dict[str, Any]]) -> str:
    return "[" + ",".join(f"'{signed_url(source_url(f['path']))}'" for f in files) + "]"


def collect_launches(con: duckdb.DuckDBPyConnection, files: List[Dict[str, Any]], out: Path) -> None:
    copy_to(con, lambda: f"""
        SELECT hash(mint)::UBIGINT AS mint_id, mint, hash(creator)::UBIGINT AS creator,
               hash(tx_signer)::UBIGINT AS signer, epoch(block_time)::BIGINT AS t0, slot AS slot0,
               tx_index AS tx0, token_name AS name, symbol, uri,
               token_program = '{config.TOKEN_2022}' AS token_2022, is_mayhem_mode AS mayhem,
               virtual_sol_reserves = {config.CURVE_VIRTUAL_LAMPORTS} AS sol_quoted
        FROM read_parquet({url_list(files)}, union_by_name=true)
        QUALIFY row_number() OVER (PARTITION BY mint ORDER BY slot, tx_index) = 1
        ORDER BY slot0, tx0""", out / "launches.parquet")


def collect_graduations(con: duckdb.DuckDBPyConnection, files: List[Dict[str, Any]], out: Path) -> None:
    copy_to(con, lambda: f"""
        SELECT hash(mint)::UBIGINT AS mint_id, pool, epoch(block_time)::BIGINT AS tg, slot AS slot_g,
               sol_amount / 1e9 AS pool_sol, mint_amount / 1e6 AS pool_tokens
        FROM read_parquet({url_list(files)}, union_by_name=true)
        QUALIFY row_number() OVER (PARTITION BY mint ORDER BY slot, tx_index) = 1
        ORDER BY slot_g""", out / "graduations.parquet")


def trade_query(source: str) -> str:
    return f"""
        SELECT l.mint_id, hash(t.trade_user)::UBIGINT AS wallet, t.slot, t.tx_index,
               epoch(t.block_time)::INTEGER AS ts, coalesce(t.is_buy, false) AS is_buy,
               t.sol_amount AS sol, t.token_amount AS tok, t.virtual_sol_reserves AS vsol,
               t.virtual_token_reserves AS vtok,
               t.virtual_sol_reserves - t.real_sol_reserves AS virtual_offset
        FROM read_parquet('{source}') t JOIN wanted l ON t.mint = l.mint
        WHERE epoch(t.block_time) <= l.keep_until"""


def prepare_wanted(con: duckdb.DuckDBPyConnection, out: Path) -> None:
    con.execute(f"""
        CREATE OR REPLACE TABLE wanted AS
        SELECT l.mint, l.mint_id, greatest(l.t0 + {config.PRE_RETENTION}, coalesce(g.tg + 5, 0)) AS keep_until
        FROM '{out}/launches.parquet' l LEFT JOIN '{out}/graduations.parquet' g USING (mint_id)
        WHERE l.sol_quoted""")


def prepare_pools(con: duckdb.DuckDBPyConnection, out: Path) -> None:
    con.execute(f"""
        CREATE OR REPLACE TABLE pools AS
        SELECT g.pool, g.mint_id, g.tg FROM '{out}/graduations.parquet' g
        JOIN '{out}/launches.parquet' l USING (mint_id) WHERE l.sol_quoted""")


def txmeta_query(source: str, trades: Path, launches: Path) -> str:
    return f"""
        WITH early AS (
            SELECT DISTINCT t.slot, t.tx_index FROM '{trades}' t
            JOIN '{launches}' l USING (mint_id) WHERE t.ts - l.t0 <= 60)
        SELECT m.slot, m.tx_index, max(m.tip_amount) AS tip, max(m.priority_fee) AS priority_fee,
               max(m.num_signers)::UTINYINT AS num_signers
        FROM read_parquet('{source}') m JOIN early e ON m.slot = e.slot AND m.tx_index = e.tx_index
        GROUP BY ALL"""


def swap_query(source: str) -> str:
    return f"""
        SELECT p.mint_id, hash(s.trader)::UBIGINT AS wallet, s.slot, s.tx_index,
               epoch(s.block_time)::INTEGER AS ts, coalesce(s.direction, false) AS is_buy,
               CASE WHEN coalesce(s.direction, false) THEN s.input_amount ELSE s.output_amount END AS sol,
               CASE WHEN coalesce(s.direction, false) THEN s.output_amount ELSE s.input_amount END AS tok
        FROM read_parquet('{source}') s JOIN pools p ON s.pool = p.pool
        WHERE s.dex = 'pumpswap' AND epoch(s.block_time) <= p.tg + {config.POST_RETENTION}"""


def prepare_followed_pools(con: duckdb.DuckDBPyConnection, out: Path) -> None:
    con.execute(f"""
        CREATE OR REPLACE TABLE pools AS
        SELECT g.pool, g.mint_id, g.tg, sqrt(g.pool_sol * g.pool_tokens) AS root_k
        FROM '{out}/graduations.parquet' g JOIN '{out}/launches.parquet' l USING (mint_id)
        WHERE l.sol_quoted AND g.tg >= l.t0 AND g.pool_sol >= {config.POOL_STANDARD_MIGRATION_SOL}""")


def follow_bar_query(source: str) -> str:
    return f"""
        WITH swap AS (
            SELECT p.mint_id, p.root_k, epoch(s.block_time)::BIGINT AS ts, coalesce(s.direction, false) AS is_buy,
                   (CASE WHEN coalesce(s.direction, false) THEN s.input_amount ELSE s.output_amount END) / 1e9 AS sol,
                   (CASE WHEN coalesce(s.direction, false) THEN s.output_amount ELSE s.input_amount END) / 1e6 AS tok
            FROM read_parquet('{source}') s JOIN pools p ON s.pool = p.pool
            WHERE s.dex = 'pumpswap' AND epoch(s.block_time) > p.tg + {config.HORIZON}
              AND epoch(s.block_time) <= p.tg + {config.FOLLOW_RETENTION}
        ), fine AS (
            SELECT mint_id, root_k, ts // {config.BAR_SECONDS} * {config.BAR_SECONDS} AS tick,
                   sum(sol) FILTER (sol >= {config.MIN_PRICED_SOL} AND tok > 0)
                     / sum(tok) FILTER (sol >= {config.MIN_PRICED_SOL} AND tok > 0) AS price,
                   sum(sol) AS volume_sol, count(*) FILTER (is_buy) AS buys, count(*) FILTER (NOT is_buy) AS sells
            FROM swap GROUP BY ALL
        )
        SELECT mint_id, (tick // 60 * 60)::INTEGER AS minute, arg_min(price, tick) AS open, max(price) AS high,
               min(price) AS low, arg_max(price, tick) AS close, sum(volume_sol) AS volume_sol,
               sum(buys)::INTEGER AS buys, sum(sells)::INTEGER AS sells,
               CASE WHEN min(price) IS NOT NULL THEN
                 greatest(any_value(root_k) * sqrt(arg_max(price, tick)) - {config.POOL_VIRTUAL_SOL}, 0) END AS reserve_sol,
               CASE WHEN min(price) IS NOT NULL THEN
                 greatest(any_value(root_k) * sqrt(min(price)) - {config.POOL_VIRTUAL_SOL}, 0) END AS low_reserve_sol
        FROM fine GROUP BY mint_id, tick // 60 ORDER BY mint_id, minute"""


def partition_name(path: str) -> str:
    return path.rsplit("/", 1)[-1]


def partition_query(kind: str, source: str, name: str, out: Path) -> str:
    if kind == "trade":
        return trade_query(source)
    if kind == "swap":
        return swap_query(source)
    if kind == FOLLOW_STAGE:
        return follow_bar_query(source)
    return txmeta_query(source, out / "trade" / name.replace("txmeta", "trade"), out / "launches.parquet")


def collect_partitions(con: duckdb.DuckDBPyConnection, kind: str, files: List[Dict[str, Any]], out: Path) -> None:
    folder = out / kind
    folder.mkdir(parents=True, exist_ok=True)
    if kind == "trade":
        prepare_wanted(con, out)
    if kind == "swap":
        prepare_pools(con, out)
    if kind == FOLLOW_STAGE:
        prepare_followed_pools(con, out)
    for index, entry in enumerate(files):
        target = folder / partition_name(entry["path"])
        if target.exists():
            continue
        started = time.time()
        copy_to(con, lambda: partition_query(kind, signed_url(source_url(entry["path"])), target.name, out), target)
        print(f"{kind} {index + 1}/{len(files)} {target.name} {target.stat().st_size / 1e6:.1f}MB "
              f"{time.time() - started:.0f}s", flush=True)


def collect_coverage(con: duckdb.DuckDBPyConnection, out: Path) -> None:
    for kind in ("trade", "swap"):
        copy_to(con, lambda: f"""
            SELECT DISTINCT (ts // 10) * 10 AS tick FROM '{out}/{kind}/*.parquet' ORDER BY tick""",
                out / f"coverage_{kind}.parquet")


def collect_sol_price(con: duckdb.DuckDBPyConnection, out: Path, start: int, end: int) -> None:
    rows: Dict[int, float] = {}
    step = 250 * config.HOUR
    for begin in range(start, end, step):
        stop = min(begin + step, end)
        for candle in fetch_json(f"{COINBASE}?granularity=3600&start={begin}&end={stop}"):
            rows[int(candle[0]) + config.HOUR] = float(candle[4])
        time.sleep(0.4)
    con.execute("CREATE OR REPLACE TABLE sol_price (known_at BIGINT, sol_usd DOUBLE)")
    con.executemany("INSERT INTO sol_price VALUES (?, ?)", sorted(rows.items()))
    copy_to(con, lambda: "SELECT * FROM sol_price ORDER BY known_at", out / "sol_price.parquet")


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for block in iter(lambda: handle.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def write_manifest(con: duckdb.DuckDBPyConnection, files: Dict[str, List[Dict[str, Any]]], out: Path) -> None:
    artifacts: List[Tuple[str, int, int, str]] = []
    for path in sorted(out.rglob("*.parquet")):
        count = con.execute(f"SELECT count(*) FROM '{path}'").fetchone()
        artifacts.append((str(path.relative_to(out)), int(count[0]) if count else 0, path.stat().st_size, sha256(path)))
    manifest = {
        "source": {"repo": config.SOURCE_REPO, "revision": config.SOURCE_REVISION, "license": "CC-BY-4.0",
                   "files": files},
        "artifacts": [dict(zip(("path", "rows", "bytes", "sha256"), row)) for row in artifacts],
    }
    (out / "manifest.json").write_text(json.dumps(manifest, indent=1))


def main() -> None:
    parser = argparse.ArgumentParser(prog="arc_antirug.collect")
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--stage", required=True,
                        choices=("base", "trade", "txmeta", "swap", FOLLOW_STAGE, "coverage", "manifest"))
    parser.add_argument("--io-threads", type=int, default=2)
    args = parser.parse_args()
    out: Path = args.out
    out.mkdir(parents=True, exist_ok=True)
    con = connect(threads=args.io_threads)
    files = source_files()
    if args.stage == "base":
        collect_launches(con, files["create"], out)
        collect_graduations(con, files["graduate"], out)
        bounds = con.execute(f"SELECT min(t0), max(t0) FROM '{out}/launches.parquet'").fetchone()
        if bounds is None:
            raise RuntimeError("no launches collected")
        collect_sol_price(con, out, int(bounds[0]) - 2 * config.DAY, int(bounds[1]) + 10 * config.DAY)
    elif args.stage == "coverage":
        collect_coverage(con, out)
    elif args.stage == "manifest":
        write_manifest(con, files, out)
    else:
        collect_partitions(con, args.stage, files["swap" if args.stage == FOLLOW_STAGE else args.stage], out)


if __name__ == "__main__":
    main()
