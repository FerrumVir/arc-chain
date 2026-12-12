from dataclasses import dataclass
from typing import Optional

import numpy as np
import numpy.typing as npt
from scipy import sparse

FloatArray = npt.NDArray[np.float64]
IdArray = npt.NDArray[np.uint64]

DAMPING = 0.85
ITERATIONS = 25
TOLERANCE = 1e-7


@dataclass(frozen=True)
class WalletRisk:
    wallet: IdArray
    risk: FloatArray


def personalized_pagerank(transition: sparse.csr_matrix, restart: FloatArray) -> FloatArray:
    rank = restart.copy()
    for _ in range(ITERATIONS):
        spread = transition @ rank
        updated = DAMPING * spread + (1.0 - DAMPING * float(spread.sum())) * restart
        shift = float(np.abs(updated - rank).sum())
        rank = updated
        if shift < TOLERANCE:
            break
    return rank


def wallet_risk(mints: IdArray, wallets: IdArray, weights: FloatArray,
                rug_mints: IdArray) -> Optional[WalletRisk]:
    if len(mints) == 0:
        return None
    mint_ids, mint_index = np.unique(mints, return_inverse=True)
    wallet_ids, wallet_index = np.unique(wallets, return_inverse=True)
    seeds = np.isin(mint_ids, rug_mints)
    if not seeds.any():
        return None
    offset = len(mint_ids)
    size = offset + len(wallet_ids)
    rows = np.concatenate([mint_index, wallet_index + offset])
    cols = np.concatenate([wallet_index + offset, mint_index])
    adjacency = sparse.csr_matrix((np.concatenate([weights, weights]), (rows, cols)), shape=(size, size))
    degree = np.asarray(adjacency.sum(axis=0)).ravel()
    transition = (adjacency @ sparse.diags(1.0 / degree)).tocsr()
    rug_restart = np.zeros(size)
    rug_restart[:offset][seeds] = 1.0 / seeds.sum()
    all_restart = np.zeros(size)
    all_restart[:offset] = 1.0 / offset
    rug_rank = personalized_pagerank(transition, rug_restart)[offset:]
    all_rank = personalized_pagerank(transition, all_restart)[offset:]
    risk = np.log(np.maximum(rug_rank, 1e-18) / np.maximum(all_rank, 1e-18))
    return WalletRisk(wallet=wallet_ids, risk=risk)
