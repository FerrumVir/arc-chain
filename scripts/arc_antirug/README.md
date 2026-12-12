# Anti-rug model v2 for pump.fun tokens

Two LightGBM models exported to ONNX, with the code that collects the data,
builds the features, trains, evaluates and runs them from Node.js.

- `pregrad` scores a token 30 seconds, 1, 5 and 15 minutes after launch.
- `postgrad` scores a token 1 and 10 minutes after it graduates to PumpSwap.

Results are in [REPORT.md](REPORT.md). Nothing here is wired into a live
service, and no ARC node runs it.

## Outputs

| Output | Meaning |
|---|---|
| `h_15m` | Chance of a rug in the first 15 minutes |
| `h_1h_cond` | Chance of a rug from 15m to 1h, if alive at 15m |
| `h_4h_cond` | Chance of a rug from 1h to 4h, if alive at 1h |
| `h_24h_cond` | Chance of failing from 4h to 24h, if alive at 4h |
| `survive_15m` to `survive_24h` | Product of the steps so far, so it can never rise with time |
| `q_mdd_4h` | Drawdown over 4h that should be exceeded only 20% of the time |
| `y_grad_real_4h` | `pregrad` only: chance of reaching a real pool (80 SOL or more) within 4h |

There is no price target and no buy signal.

## What the numbers mean

**This model rejects bad tokens. It cannot tell anyone that a token is safe.**
The scorer returns `reject`, `insider_controlled` or `not_rejected`. Never show
`not_rejected` as "safe".

1. **Precision alone says little here.** 99.9% of launches and about 91% of
   graduated tokens are rugs by 4h. Rejecting everything already scores 99.9%
   on launches. Judge the model on how many good tokens it wrongly rejects and
   how far it lifts the good-token rate among the rest.
2. **Most tokens the postgrad model lets through still rug.** About 28 to 34%
   of them pass the 4h rule, up from 9%.
3. **Passing 4h is not safety.** More than half of the graduated tokens alive
   at 4h fail by 24h, with or without insider control.
4. **`h_24h_cond` is weak.** After graduation its ROC-AUC is about 0.65. Before
   graduation it is only a base rate: 368 training rows were too few to learn
   from, and it ranks nothing.
5. **`q_mdd_4h` says little after graduation.** The median graduated token
   falls about 98%, so the bound is almost always near 99%.

## Labels

Measured from the snapshot at 15m, 1h, 4h and 24h (`labels.py`, `config.py`). A
token fails when its price is down 70% or more, or a drawdown of 50% or more has
not recovered, or liquidity is down more than 60%, or liquidity is under $5,000,
or sells are locked. A token that fails at one horizon stays failed at all later
ones.

- **Launches and the $5,000 rule.** Every launch starts below $5,000. At 15m and
  1h that counts as a failure only if the token had reached $5,000 first. From
  4h on it always counts.
- **The 24h outcome** is known only for tokens on a real pool by 4h. Tokens that
  passed 4h still on the bonding curve are left out of `h_24h_cond`.
- **Insider-controlled** means the top 10 wallets hold at least 95% and at least
  90% of SOL flow is buying, both measured before the snapshot.
- **Micro-pool graduations** (under 80 SOL, all of them Mayhem coins) are kept
  out of `postgrad` training and reported on their own.

## Keeping the future out

- A snapshot uses only events strictly before its time.
- Creator and wallet history uses only tokens whose 4h outcome was already
  known, over the trailing 7 days.
- Splits are by date, with no random folds and a full empty day between them, so
  no 24h label reaches into the next split.
- Thresholds were frozen on the calibration split, before the test was scored.
- Model settings were chosen on training-period data only. An earlier 4h-only
  version had already been scored on the test days and the independent day, so
  neither is fully fresh.

`tests/test_pipeline.py` changes the future of a synthetic token and checks that
its features do not move.

## Known limits

- **Wallet graph.** The spec asks for SOL funding links. The source has no SOL
  transfers, so the graph links creators, signers and first-slots buyers
  through shared tokens. It runs PageRank from wallets tied to confirmed rugs.
- **Not visible in the source:** liquidity withdrawals and plain token
  transfers. Pool liquidity is rebuilt from swaps; the report checks it against
  exact reserves.
- **Mint and freeze authority** are fixed by pump.fun, so they are not features.
- **Idle launches** are sampled 1 in 10 for training and weighted back up.
- **Age.** Training data ends on 2026-09-26. Retrain on current data and run in
  shadow before relying on it.
- **No live feature builder.** A caller must compute the 65 features exactly as
  `features.py` and `history.py` do.

## Reproduce

Python 3.12 and about 15 GB of free disk. Run from
`scripts/`, with `WORK` set to a folder outside the repository:

```sh
python3.12 -m venv "$WORK/.venv" && . "$WORK/.venv/bin/activate"
pip install -r arc_antirug/requirements.txt

for stage in base trade txmeta swap swap_bars_24h coverage manifest; do
  python -m arc_antirug.collect --out "$WORK/data" --stage "$stage"
done
python -m arc_antirug.build --data "$WORK/data" --out "$WORK/built" \
  --first-day 2026-08-09 --last-day 2026-10-07
python -m arc_antirug.history --data "$WORK/data" --built "$WORK/built" \
  --out "$WORK/set" --first-day 2026-08-17 --last-day 2026-10-07
python -m arc_antirug.train --dataset "$WORK/set" --out "$WORK/models"
```

The same dataset gives byte-identical ONNX files on the same machine and
package versions. LightGBM needs `libomp`; on macOS, install it or point
`DYLD_LIBRARY_PATH` at the copy inside scikit-learn (`sklearn/.dylibs`).

Evaluation also needs the independent day, which carries exact pool reserves:

```sh
python -m arc_antirug.external --out "$WORK/external/data" \
  --sol-price "$WORK/data/sol_price.parquet"
python -m arc_antirug.build --data "$WORK/external/data" \
  --out "$WORK/external/built" --first-day 2026-10-15 --last-day 2026-10-15
python -m arc_antirug.history --data "$WORK/data" "$WORK/external/data" \
  --built "$WORK/built" "$WORK/external/built" --out "$WORK/external/set" \
  --first-day 2026-10-15 --last-day 2026-10-15 --history-lag-days 7
python -m arc_antirug.evaluate --dataset "$WORK/set" \
  --external "$WORK/external/set" --external-data "$WORK/external/data" \
  --models "$WORK/models" --out "$WORK/report"
python -m arc_antirug.report --evaluation "$WORK/report/evaluation.json" \
  --models "$WORK/models" --out arc_antirug/REPORT.md
```

## Test

```sh
python -m unittest discover -s arc_antirug/tests -t .
cd arc_antirug/node && npm install && npm test && npm run smoke
```

`npm run smoke` makes 5,000 calls over 120 real test-period rows. It fails on any
mismatch with the Python reference, on any drift between runs, or if the 99th
percentile reaches 50 ms.

## Use from Node.js

`AntiRugScorer.load(folder)` checks the SHA-256 of every artifact against
`artifacts/manifest.json` before loading. `score` takes the snapshot name and
the 65 named features, with `null` for a missing value. It returns the verdict,
every output above, and the five features that moved the riskiest of the first
three steps the most (exact TreeSHAP).

## Data credits

- [Slinky21/Pumpfun_v2_dataset](https://huggingface.co/datasets/Slinky21/Pumpfun_v2_dataset),
  CC-BY-4.0. Data provided by [Slink21]. Pumpfun Solana Dataset (2026).
- [pumpdatafun/pump-fun-trades-sample](https://huggingface.co/datasets/pumpdatafun/pump-fun-trades-sample),
  CC-BY-4.0, used only for the independent day.
- SOL price: Coinbase Exchange hourly candles.

Both datasets are pinned to exact revisions in `config.py`.
