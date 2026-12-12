from dataclasses import dataclass
from typing import Tuple

SOURCE_REPO = "Slinky21/Pumpfun_v2_dataset"
SOURCE_REVISION = "5e7101aa39db6d16b6f05335d1ec9e0be8d03bc4"
EXTERNAL_REPO = "pumpdatafun/pump-fun-trades-sample"
EXTERNAL_REVISION = "979139ed1d5b827ea0c137e979d522481b97dbe8"
EXTERNAL_DAY = "2026-10-15"

WSOL = "So11111111111111111111111111111111111111112"
TOKEN_2022 = "TokenzQdBNbLqP5VEhdkAS6EPFLC1PHnBqCXEpPxuEb"

LAMPORTS = 1_000_000_000
SUPPLY_TOKENS = 1_000_000_000.0
CURVE_VIRTUAL_LAMPORTS = 30 * LAMPORTS
CURVE_COMPLETE_TOKENS = 279_900_001.0
POOL_VIRTUAL_SOL = 17.584503
POOL_STANDARD_MIGRATION_SOL = 80.0

HOUR = 3600
DAY = 24 * HOUR
HORIZON = 4 * HOUR
HORIZONS: Tuple[Tuple[str, int], ...] = (("15m", 900), ("1h", HOUR), ("4h", HORIZON), ("24h", DAY))
LABEL_SLACK = 60
MAX_STREAM_GAP = 120
BAR_SECONDS = 10
MIN_PRICED_SOL = 0.01


@dataclass(frozen=True)
class Snapshot:
    name: str
    anchor: str
    offset: int


PRE_SNAPSHOTS: Tuple[Snapshot, ...] = (
    Snapshot("launch_30s", "launch", 30),
    Snapshot("launch_1m", "launch", 60),
    Snapshot("launch_5m", "launch", 300),
    Snapshot("launch_15m", "launch", 900),
)
POST_SNAPSHOTS: Tuple[Snapshot, ...] = (
    Snapshot("grad_1m", "graduation", 60),
    Snapshot("grad_10m", "graduation", 600),
)

PRE_RETENTION = 900 + HORIZON + LABEL_SLACK
POST_RETENTION = 600 + HORIZON + LABEL_SLACK
FOLLOW_RETENTION = 600 + DAY + LABEL_SLACK


@dataclass(frozen=True)
class LabelRules:
    price_drop: float = 0.70
    unrecovered_drawdown: float = 0.50
    liquidity_drain: float = 0.60
    liquidity_floor_usd: float = 5_000.0
    sell_lock_min_buyers: int = 10


LABELS = LabelRules()


@dataclass(frozen=True)
class InsiderGate:
    top10_share: float = 0.95
    buy_sol_ratio: float = 0.90


INSIDER_GATE = InsiderGate()
IDLE_SAMPLE_STEP = 10
ACTIVE_MIN_BUYERS = 5
ACTIVE_MIN_LIQUIDITY_USD = 300.0
LIVE_MIN_BUYERS = 10
LIVE_MIN_LIQUIDITY_USD = 1_000.0
