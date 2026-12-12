from pathlib import Path
from typing import Any, Dict

import duckdb

from arc_antirug import config


def verify_reserves(data: Path) -> Dict[str, Any]:
    con = duckdb.connect()
    con.execute("SET threads=2")
    con.execute(f"""
        CREATE TABLE paired AS
        SELECT r.mint_id, r.ts - g.tg AS age, r.slot, r.tx_index, r.seq, p.sol_usd, r.sol_reserve / 1e9 AS exact_sol,
               greatest(sqrt(g.pool_sol * g.pool_tokens * (r.sol / 1e9) / (r.tok / 1e6)) - {config.POOL_VIRTUAL_SOL}, 0)
                 AS rebuilt_sol
        FROM '{data}/reserves/*.parquet' r JOIN '{data}/graduations.parquet' g USING (mint_id)
        ASOF JOIN '{data}/sol_price.parquet' p ON r.ts >= p.known_at
        WHERE g.pool_sol >= {config.POOL_STANDARD_MIGRATION_SOL} AND r.tok > 0 AND r.ts - g.tg <= {config.HORIZON}
          AND r.sol >= {config.MIN_PRICED_SOL * config.LAMPORTS}""")
    ratio = con.execute("""
        SELECT count(*), count(DISTINCT mint_id), quantile_cont(rebuilt_sol / exact_sol, [0.05, 0.5, 0.95])
        FROM paired WHERE exact_sol > 0""").fetchone()
    floor = config.LABELS.liquidity_floor_usd
    agreement = con.execute(f"""
        WITH final AS (
            SELECT mint_id, 2 * arg_max(exact_sol * sol_usd, (slot, tx_index, seq)) AS exact_usd,
                   2 * arg_max(rebuilt_sol * sol_usd, (slot, tx_index, seq)) AS rebuilt_usd
            FROM paired GROUP BY mint_id)
        SELECT avg(((exact_usd < {floor}) = (rebuilt_usd < {floor}))::INTEGER) FROM final""").fetchone()
    con.close()
    if ratio is None or agreement is None:
        raise RuntimeError("the external day holds no exact reserves")
    return {"swaps": ratio[0], "pools": ratio[1], "ratio_p05_p50_p95": ratio[2], "floor_agreement": agreement[0]}
