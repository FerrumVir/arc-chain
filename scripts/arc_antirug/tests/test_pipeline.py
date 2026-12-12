import os
import sys
import tempfile
import unittest
from pathlib import Path
from typing import Any, Dict

import duckdb
import numpy as np

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(os.path.dirname(HERE)))

from arc_antirug import config, history  # noqa: E402
from arc_antirug.build import build_day  # noqa: E402
from arc_antirug.schema import FEATURES  # noqa: E402
from arc_antirug.tests.world import DAY, START, World  # noqa: E402

T0 = START + 12 * config.HOUR
POOL_PRICE = 84.990359 / 206_900_000.0


def add_curve_token(world: World, mint: str, creator: str, t0: int, final_real_sol: float) -> None:
    world.launch(mint, creator, t0)
    world.curve(mint, creator, t0, True, 2.0, 2.0)
    for index in range(12):
        world.curve(mint, f"{mint}-buyer-{index}", t0 + 2 + index * 4, True, 4.0 + 2 * index, 2.0)
    world.curve(mint, f"{mint}-buyer-0", t0 + 3 * config.HOUR, False, final_real_sol, 1.0)


def add_graduated_token(world: World, mint: str, t0: int, multiple: float) -> None:
    world.launch(mint, f"{mint}-creator", t0, mint)
    world.curve(mint, f"{mint}-whale", t0, True, 85.0, 85.0)
    world.graduations.append((mint, t0, world.slot(t0)))
    for index in range(120):
        ts = t0 + 5 + index * 120
        price = POOL_PRICE * (1 + (multiple - 1) * min(index / 4, 1))
        world.swap(mint, f"{mint}-trader-{index % 30}", ts, index % 3 != 0, 8.0, price)


def run(world: World, folder: Path) -> Dict[str, Dict[str, Any]]:
    data = world.write(folder / "data")
    build_day(data, folder / "built", DAY, 1)
    con = duckdb.connect()
    rows = con.execute(f"SELECT * FROM '{folder}/built/local/{DAY}.parquet'").df()
    con.close()
    return {f"{row['mint']}:{row['snapshot']}": row for row in rows.to_dict("records")}


def assembled(world: World, folder: Path) -> Dict[str, Dict[str, Any]]:
    run(world, folder)
    con = history.local_connection(1)
    history.load_history(con, [folder / "built"], [folder / "data"], 0)
    history.load_regime(con)
    history.load_day_state(con, START, 0)
    history.load_token_history(con, folder / "built" / "local" / f"{DAY}.parquet", 0)
    rows = con.execute(history.assemble_query()).df()
    con.close()
    return {f"{row['mint']}:{row['snapshot']}": row for row in rows.to_dict("records")}


class PipelineTest(unittest.TestCase):
    def setUp(self) -> None:
        self.holder = tempfile.TemporaryDirectory()
        self.folder = Path(self.holder.name)

    def tearDown(self) -> None:
        self.holder.cleanup()

    def test_a_collapsed_curve_is_a_rug_for_the_stated_reasons(self) -> None:
        world = World()
        add_curve_token(world, "fall", "dev", T0, 0.5)
        row = run(world, self.folder)["fall:launch_1m"]
        self.assertTrue(row["rug_drawdown"] and row["rug_liquidity_drain"] and row["rug_liquidity_floor"])
        self.assertTrue(row["y_rug_4h"])

    def test_a_deep_liquid_pool_survives(self) -> None:
        world = World()
        add_graduated_token(world, "rise", T0, 8.0)
        row = run(world, self.folder)["rise:grad_10m"]
        self.assertFalse(row["y_rug_4h"], row)
        self.assertAlmostEqual(row["mdd_4h"], 0.0, places=6)

    def test_dust_only_bars_do_not_read_as_drained_liquidity(self) -> None:
        world = World()
        add_graduated_token(world, "rise", T0, 8.0)
        for index in range(20):
            world.swap("rise", "dust", T0 + 1265 + index * 120, False, 0.001, POOL_PRICE * 8)
        row = run(world, self.folder)["rise:grad_10m"]
        self.assertFalse(row["rug_liquidity_drain"])
        self.assertFalse(row["y_rug_4h"])

    def test_pool_liquidity_excludes_the_virtual_reserve(self) -> None:
        world = World()
        add_graduated_token(world, "flat", T0, 1.0)
        row = run(world, self.folder)["flat:grad_1m"]
        self.assertAlmostEqual(row["liquidity_usd"], 2 * (84.990359 - config.POOL_VIRTUAL_SOL) * 100, delta=1.0)

    def test_a_capture_gap_removes_the_token(self) -> None:
        world = World()
        add_curve_token(world, "seen", "dev", T0, 0.5)
        add_curve_token(world, "blind", "dev2", T0 + 6 * config.HOUR, 0.5)
        world.trade_gaps.append((T0 + 7 * config.HOUR, T0 + 8 * config.HOUR))
        rows = run(world, self.folder)
        self.assertIn("seen:launch_1m", rows)
        self.assertNotIn("blind:launch_1m", rows)

    def test_a_completed_curve_without_a_graduation_record_is_dropped(self) -> None:
        world = World()
        add_curve_token(world, "lost", "dev", T0, 0.5)
        world.curve("lost", "whale", T0 + config.HOUR, True, 85.005359057, 60.0)
        self.assertEqual(run(world, self.folder), {})

    def test_a_collapse_fails_only_from_its_own_horizon_on(self) -> None:
        world = World()
        add_graduated_token(world, "late", T0, 8.0)
        for minute in range(20):
            world.follow_bars.append(("late", T0 + 10 * config.HOUR + 60 * minute, POOL_PRICE * 0.2))
        row = run(world, self.folder)["late:grad_10m"]
        self.assertEqual([bool(row[f"fail_{name}"]) for name, _ in config.HORIZONS], [False, False, False, True])

    def test_a_steady_pool_outlives_every_horizon(self) -> None:
        world = World()
        add_graduated_token(world, "steady", T0, 8.0)
        world.follow_bars.append(("steady", T0 + 20 * config.HOUR, POOL_PRICE * 8))
        row = run(world, self.folder)["steady:grad_10m"]
        self.assertEqual([bool(row[f"fail_{name}"]) for name, _ in config.HORIZONS], [False] * 4)

    def test_an_early_collapse_stays_failed_after_a_recovery(self) -> None:
        world = World()
        add_graduated_token(world, "bounce", T0, 8.0)
        for step in range(30):
            world.swap("bounce", "whale", T0 + 1460 + step, False, 900.0, POOL_PRICE * 3.2)
        row = run(world, self.folder)["bounce:grad_10m"]
        self.assertTrue(row["fail_15m"] and row["fail_1h"] and row["fail_4h"] and row["fail_24h"])
        self.assertFalse(row["y_rug_4h"])
        self.assertAlmostEqual(row["mdd_4h"], 0.6, places=3)

    def test_the_24h_outcome_is_unknown_for_tokens_still_on_the_curve(self) -> None:
        world = World()
        add_curve_token(world, "curve", "dev", T0, 60.0)
        row = run(world, self.folder)["curve:launch_1m"]
        self.assertFalse(row["fail_4h"], row)
        self.assertTrue(row["fail_24h"] is None or row["fail_24h"] != row["fail_24h"])
        self.assertFalse(row["grad_real_4h"])

    def test_micro_pools_are_marked_for_quarantine(self) -> None:
        world = World(pool_sol=0.095)
        add_graduated_token(world, "micro", T0, 1.0)
        row = run(world, self.folder)["micro:grad_10m"]
        self.assertTrue(row["micro_pool"] and row["y_rug_4h"])
        self.assertEqual(row["grad_same_second"], 1)
        self.assertFalse(row["grad_real_4h"])

    def test_features_never_see_the_future(self) -> None:
        calm, violent = World(), World()
        for world in (calm, violent):
            add_curve_token(world, "token", "dev", T0, 20.0)
            add_curve_token(world, "other", "dev", T0 - 2 * config.HOUR, 0.1)
        for world, cut in ((calm, 60), (violent, 30)):
            world.curve("token", "boundary", T0 + cut, True, 40.0, 5.0)
        for index in range(40):
            violent.curve("token", f"late-{index}", T0 + 60 + index, index % 2 == 0, 50.0 - index, 9.0)
        violent.launch("after", "dev", T0 + 60)
        violent.graduations.append(("token", T0 + 901, violent.slot(T0 + 901)))
        first = assembled(calm, self.folder / "calm")
        second = assembled(violent, self.folder / "violent")
        con = duckdb.connect()
        early = [con.execute(f"SELECT wallet FROM '{self.folder}/{name}/built/early/{DAY}.parquet' ORDER BY ALL").fetchall()
                 for name in ("calm", "violent")]
        self.assertEqual(*early)
        for name in FEATURES:
            np.testing.assert_equal(first["token:launch_30s"][name], second["token:launch_30s"][name], err_msg=name)

    def test_creator_history_counts_only_matured_outcomes(self) -> None:
        world = World()
        add_curve_token(world, "old", "dev", T0 - 5 * config.HOUR, 0.1)
        add_curve_token(world, "recent", "dev", T0 - config.HOUR, 0.1)
        add_curve_token(world, "now", "dev", T0, 0.1)
        rows = assembled(world, self.folder)
        self.assertEqual(rows["now:launch_1m"]["creator_prior_launches"], 2)
        self.assertEqual(rows["now:launch_1m"]["creator_seconds_since_last"], config.HOUR)
        matured = rows["now:launch_1m"]["creator_prior_rug_rate"]
        self.assertAlmostEqual(matured, 1 / (1 + history.RUG_PRIOR_WEIGHT), places=6)
        self.assertEqual(rows["recent:launch_1m"]["creator_prior_rug_rate"], 0)

    def test_holder_concentration(self) -> None:
        world = World()
        world.launch("solo", "dev", T0)
        world.curve("solo", "dev", T0, True, 10.0, 10.0)
        row = run(world, self.folder)["solo:launch_1m"]
        self.assertEqual((row["holder_count"], row["top1_share"], row["holder_hhi"]), (1, 1.0, 1.0))
        self.assertAlmostEqual(row["holder_gini"], 0.0)
        self.assertEqual(row["creator_share"], 1.0)


if __name__ == "__main__":
    unittest.main()
