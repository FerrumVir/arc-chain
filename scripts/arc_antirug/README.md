# Anti-rug model v2 for pump.fun tokens

Two LightGBM models exported to ONNX, with the code that collects the data,
builds the features, trains, evaluates and runs them from Node.js.

- `pregrad` scores a token 1, 5 and 15 minutes after launch.
- `postgrad` scores a token 1 and 10 minutes after it graduates to PumpSwap.

Results are in [REPORT.md](REPORT.md). Nothing here is wired into a live
service, and no ARC node runs it.

## What the numbers mean

**This model rejects bad tokens. It cannot tell anyone that a token is safe.**
The scorer returns `reject`, `insider_controlled` or `not_rejected`. Never show
`not_rejected` as "safe".

1. **Precision alone says little here.** Under the label rules, 99.9% of
   launches and about 91% of graduated tokens are rugs. Rejecting everything
   already scores 99.9% on launches. Judge the model on how many good tokens it
   wrongly rejects and how far it lifts the good-token rate among the rest.
2. **On launches, a plain liquidity cutoff ranks about as well** over all
   tokens. The model earns its place on tokens that still have buyers and
   liquidity, and after graduation.
3. **Most tokens the postgrad model lets through still rug.** After the
   rejection and the insider gate, about 13% are neither rugs nor
   insider-controlled, up from 2 to 3%.
4. **Most "4h survivors" are traps.** Every top pick of the `survive` head in
   the test had holders and buying under insider control, and about three in
   four lost a further 70% or more by 48h. Use the `organic` head, which leaves
   those tokens out. Its hit rate is far lower, and it found none on the
   independent day, which had only 2 to 3 such tokens per snapshot.

## Labels

Measured over the 4 hours after the snapshot (`labels.py`, `config.py`):

- `y_rug_4h`: price down 70% or more, or a drawdown of 50% or more that has not
  recovered, or liquidity down more than 60%, or liquidity under $5,000, or
  sells locked.
- `y_survive_4h`: drawdown under 50%, at least $30,000 of liquidity and at
  least $50,000 of volume.
- `y_organic_4h`: `y_survive_4h` and not insider-controlled. Insider-controlled
  means the top 10 wallets hold at least 95% and at least 90% of SOL flow is
  buying, both measured before the snapshot.

## Keeping the future out

- A snapshot uses only events strictly before its time.
- Creator and wallet history uses only tokens whose 4h outcome was already
  known, over the trailing 7 days.
- Splits are by date, with no random folds. Tokens whose 4h window crosses a
  split end are dropped.
- Thresholds were frozen on the calibration split, before the test was scored.

`tests/test_pipeline.py` changes the future of a synthetic token and checks that
its features do not move.

## Known limits

- **Wallet graph.** The spec asks for SOL funding links. The source has no SOL
  transfers, so the graph links creators, signers and first-slots buyers
  through shared tokens. It runs PageRank from wallets tied to confirmed rugs.
- **Not visible in the source:** liquidity withdrawals and plain token
  transfers. Pool liquidity is rebuilt from swaps. Against exact reserves on
  the independent day, the median ratio was 0.986 in the first 10 minutes, and
  the $5,000 label threshold agreed 98.5% of the time.
- **Mint and freeze authority** are fixed by pump.fun, so they are not features.
- **No `survive` head before graduation.** About 1 launch in 10,000 survives,
  too few to train on.
- **Age.** Training data ends on 2026-09-27. Retrain on current data and run in
  shadow before relying on it.
- **No live feature builder.** A caller must compute the 65 features exactly as
  `features.py` and `history.py` do.

## Reproduce

Python 3.12 and about 15 GB of free disk. Run from
`scripts/`, with `WORK` set to a folder outside the repository:

```sh
python3.12 -m venv "$WORK/.venv" && . "$WORK/.venv/bin/activate"
pip install -r arc_antirug/requirements.txt

for stage in base trade txmeta swap coverage manifest; do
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

Evaluation also needs the independent day and 48h follow-up prices:

```sh
python -m arc_antirug.external --out "$WORK/external/data" \
  --sol-price "$WORK/data/sol_price.parquet"
python -m arc_antirug.build --data "$WORK/external/data" \
  --out "$WORK/external/built" --first-day 2026-10-15 --last-day 2026-10-15
python -m arc_antirug.history --data "$WORK/data" "$WORK/external/data" \
  --built "$WORK/built" "$WORK/external/built" --out "$WORK/external/set" \
  --first-day 2026-10-15 --last-day 2026-10-15 --history-lag-days 7
python -m arc_antirug.followup --data "$WORK/data" --out "$WORK/follow" \
  --first-day 2026-09-28 --last-day 2026-10-04
python -m arc_antirug.evaluate --dataset "$WORK/set" \
  --external "$WORK/external/set" --models "$WORK/models" \
  --followup "$WORK/follow" --out "$WORK/report"
python -m arc_antirug.report --evaluation "$WORK/report/evaluation.json" \
  --models "$WORK/models" --out arc_antirug/REPORT.md
```

## Test

```sh
python -m unittest discover -s arc_antirug/tests -t .
cd arc_antirug/node && npm install && npm test && npm run smoke
```

`npm run smoke` scores 100 real test-period rows 5,000 times. It fails on any
mismatch with the Python reference, on any drift between runs, or if the 99th
percentile reaches 50 ms.

## Use from Node.js

`AntiRugScorer.load(folder)` checks the SHA-256 of every artifact against
`artifacts/manifest.json` before loading. `score` takes the snapshot name and
the 65 named features, with `null` for a missing value. It returns the verdict,
the calibrated probabilities and the five features that moved the score most
(exact TreeSHAP).

## Data credits

- [Slinky21/Pumpfun_v2_dataset](https://huggingface.co/datasets/Slinky21/Pumpfun_v2_dataset),
  CC-BY-4.0. Data provided by [Slink21]. Pumpfun Solana Dataset (2026).
- [pumpdatafun/pump-fun-trades-sample](https://huggingface.co/datasets/pumpdatafun/pump-fun-trades-sample),
  CC-BY-4.0, used only for the independent day.
- SOL price: Coinbase Exchange hourly candles.

Both datasets are pinned to exact revisions in `config.py`.
