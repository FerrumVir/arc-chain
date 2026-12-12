from dataclasses import dataclass, field
from pathlib import Path
from typing import List, Tuple

import duckdb

from arc_antirug import config
from arc_antirug.build import day_window

DAY = "2026-09-10"
START = day_window(DAY)[0]
SOL_USD = 100.0

Launch = Tuple[str, str, str, int, int, str, str, bool]
Trade = Tuple[str, str, int, int, int, bool, float, float, float, float]
Swap = Tuple[str, str, int, int, int, bool, float, float]


@dataclass
class World:
    launches: List[Launch] = field(default_factory=list)
    graduations: List[Tuple[str, int, int]] = field(default_factory=list)
    trades: List[Trade] = field(default_factory=list)
    swaps: List[Swap] = field(default_factory=list)
    follow_bars: List[Tuple[str, int, float]] = field(default_factory=list)
    trade_gaps: List[Tuple[int, int]] = field(default_factory=list)
    pool_sol: float = 84.990359

    def launch(self, mint: str, creator: str, t0: int, symbol: str = "ARC") -> None:
        self.launches.append((mint, creator, creator, t0, self.slot(t0), f"{mint} coin", symbol, False))

    @staticmethod
    def slot(ts: int) -> int:
        return (ts - START + config.DAY * 30) * 2

    def curve(self, mint: str, wallet: str, ts: int, is_buy: bool, real_sol: float, traded: float) -> None:
        virtual = 30.0 + real_sol
        tokens = 30.0 * 1_073_000_000.0 / virtual
        self.trades.append((mint, wallet, self.slot(ts), len(self.trades) + 1, ts, is_buy, traded,
                            traded * tokens / virtual, virtual, tokens))

    def swap(self, mint: str, wallet: str, ts: int, is_buy: bool, sol: float, price: float) -> None:
        self.swaps.append((mint, wallet, self.slot(ts), len(self.swaps) + 1, ts, is_buy, sol, sol / price))

    def write(self, folder: Path) -> Path:
        for part in ("trade", "swap", "txmeta", "swap_bars_24h"):
            (folder / part).mkdir(parents=True, exist_ok=True)
        con = duckdb.connect()
        con.execute("CREATE TABLE l (mint VARCHAR, creator VARCHAR, signer VARCHAR, t0 BIGINT, slot0 BIGINT, "
                    "name VARCHAR, symbol VARCHAR, mayhem BOOLEAN)")
        con.execute("CREATE TABLE g (mint VARCHAR, tg BIGINT, slot_g BIGINT)")
        con.execute("CREATE TABLE t (mint VARCHAR, wallet VARCHAR, slot BIGINT, tx_index INTEGER, ts INTEGER, "
                    "is_buy BOOLEAN, sol DOUBLE, tok DOUBLE, vsol DOUBLE, vtok DOUBLE)")
        con.execute("CREATE TABLE s (mint VARCHAR, wallet VARCHAR, slot BIGINT, tx_index INTEGER, ts INTEGER, "
                    "is_buy BOOLEAN, sol DOUBLE, tok DOUBLE)")
        con.execute("CREATE TABLE f (mint VARCHAR, minute INTEGER, price DOUBLE)")
        for table, rows in (("l", self.launches), ("g", self.graduations), ("t", self.trades), ("s", self.swaps),
                            ("f", self.follow_bars)):
            if rows:
                con.executemany(f"INSERT INTO {table} VALUES ({', '.join('?' * len(rows[0]))})", rows)
        con.execute(f"""COPY (SELECT hash(mint)::UBIGINT mint_id, mint, hash(creator)::UBIGINT creator,
            hash(signer)::UBIGINT signer, t0, slot0, 0 AS tx0, name, symbol, '' AS uri, true AS token_2022, mayhem,
            true AS sol_quoted FROM l) TO '{folder}/launches.parquet'""")
        con.execute(f"""COPY (SELECT hash(mint)::UBIGINT mint_id, mint AS pool, tg, slot_g, {self.pool_sol} AS pool_sol,
            206900000.0 AS pool_tokens FROM g) TO '{folder}/graduations.parquet'""")
        con.execute(f"""COPY (SELECT hash(mint)::UBIGINT mint_id, hash(wallet)::UBIGINT wallet, slot, tx_index, ts,
            is_buy, (sol * 1e9)::BIGINT sol, (tok * 1e6)::BIGINT tok, (vsol * 1e9)::BIGINT vsol,
            (vtok * 1e6)::BIGINT vtok, 30000000000 AS virtual_offset FROM t) TO '{folder}/trade/a.parquet'""")
        con.execute(f"""COPY (SELECT hash(mint)::UBIGINT mint_id, hash(wallet)::UBIGINT wallet, slot, tx_index, ts,
            is_buy, (sol * 1e9)::BIGINT sol, (tok * 1e6)::BIGINT tok FROM s) TO '{folder}/swap/a.parquet'""")
        reserve = f"greatest(sqrt({self.pool_sol} * 206900000.0 * price) - {config.POOL_VIRTUAL_SOL}, 0)"
        con.execute(f"""COPY (SELECT hash(mint)::UBIGINT mint_id, minute, price AS low, price AS high, price AS close,
            {reserve} AS low_reserve_sol, {reserve} AS reserve_sol, 1 AS sells FROM f)
            TO '{folder}/swap_bars_24h/a.parquet'""")
        con.execute(f"""COPY (SELECT slot, tx_index, 1000000 AS tip, 5000 AS priority_fee, 1 AS num_signers FROM t)
            TO '{folder}/txmeta/a.parquet'""")
        con.execute(f"""COPY (SELECT unnest(range({START - 3 * config.DAY}, {START + 3 * config.DAY}, 3600)) AS known_at,
            {SOL_USD} AS sol_usd) TO '{folder}/sol_price.parquet'""")
        blocked = " OR ".join(f"(tick >= {a} AND tick < {b})" for a, b in self.trade_gaps) or "false"
        ticks = f"SELECT unnest(range({START - 2 * config.DAY}, {START + 3 * config.DAY}, 10)) AS tick"
        con.execute(f"COPY (SELECT * FROM ({ticks}) WHERE NOT ({blocked})) TO '{folder}/coverage_trade.parquet'")
        con.execute(f"COPY ({ticks}) TO '{folder}/coverage_swap.parquet'")
        con.close()
        return folder
