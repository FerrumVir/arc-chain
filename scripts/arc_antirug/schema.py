from dataclasses import dataclass
from typing import Dict, List, Optional, Tuple

FEATURE_GROUPS: Dict[str, Tuple[str, ...]] = {
    "contract": (
        "token_2022", "is_mayhem_mode", "creator_is_signer", "name_length", "symbol_length",
        "grad_same_second", "symbol_reuse_6h",
    ),
    "holders": (
        "holder_count", "top1_share", "top5_share", "top10_share", "holder_gini", "holder_hhi",
        "dust_wallet_ratio", "creator_share", "creator_sold_ratio", "circulating_ratio",
        "retained_buyer_ratio",
    ),
    "microstructure": (
        "snapshot_age_seconds", "price_multiple", "mcap_usd", "liquidity_usd", "liq_to_mcap",
        "sell_slippage_1k", "volume_usd", "vol_1h_to_liq", "trade_count", "buy_count_ratio",
        "buy_sol_ratio", "distinct_buyers", "trades_per_wallet", "two_sided_wallet_ratio",
        "drawdown_from_peak", "return_last_minute", "trades_last_30s", "seconds_since_last_trade",
        "largest_buy_share",
    ),
    "bundle": (
        "slot0_buyers", "slot0_sol", "slot0_token_share", "snipe_buyers", "snipe_token_share",
        "bundle_held_ratio", "bundle_size_dispersion", "tipped_trade_ratio", "tip_sol",
        "priority_fee_median", "creator_initial_buy_sol",
    ),
    "wallet_graph": (
        "creator_prior_launches", "creator_prior_rug_rate", "creator_prior_graduations",
        "creator_seconds_since_last", "creator_pagerank", "early_pagerank_max",
        "early_pagerank_mean", "early_wallet_rug_rate", "early_wallet_fresh_ratio",
        "early_wallet_prior_tokens", "creator_linked_buyer_ratio",
    ),
    "regime": (
        "sol_usd", "sol_return_24h", "launches_last_hour", "graduations_last_hour",
        "hour_sin", "hour_cos",
    ),
}

FEATURES: List[str] = [name for names in FEATURE_GROUPS.values() for name in names]
TARGETS: Tuple[str, ...] = (
    "fail_15m", "fail_1h", "fail_4h", "fail_24h", "y_rug_4h", "mdd_4h", "grad_real_4h",
)


@dataclass(frozen=True)
class Head:
    name: str
    target: str
    alive_at: Optional[str] = None


HAZARDS: Tuple[Head, ...] = (
    Head("h_15m", "fail_15m"),
    Head("h_1h_cond", "fail_1h", "fail_15m"),
    Head("h_4h_cond", "fail_4h", "fail_1h"),
    Head("h_24h_cond", "fail_24h", "fail_4h"),
)
VERDICT_HAZARDS: Tuple[Head, ...] = HAZARDS[:3]
SURVIVAL: Tuple[str, ...] = ("survive_15m", "survive_1h", "survive_4h", "survive_24h")
DRAWDOWN = Head("q_mdd_4h", "mdd_4h")
GRADUATION = Head("y_grad_real_4h", "grad_real_4h")
EVENTS: Dict[str, Tuple[Head, ...]] = {"pregrad": HAZARDS + (GRADUATION,), "postgrad": HAZARDS}
SINGLE = Head("single_4h", "y_rug_4h")
LABEL_PARTS: Tuple[str, ...] = (
    "rug_price_drop", "rug_drawdown", "rug_liquidity_drain", "rug_liquidity_floor", "rug_sell_lock",
)

if len(FEATURES) != 65 or len(set(FEATURES)) != 65:
    raise RuntimeError("the feature contract must hold exactly 65 unique names")
