# Working in arc-chain

Checked against 8949910b (v0.8.20) on 17 Nov 2026

This is the guide for anyone who changes this repository, person or coding
agent. Line numbers are at commit 8949910b. They move with every change, so
search for the symbol and re-check the line before you quote it.

## Read this first

1. **Read the code, not the prose docs.** Most prose docs describe older
   versions. [Docs status](#docs-status) lists the ones that are current.
2. **Cite `path:line` at a named tag or commit** for every claim about
   behaviour, and re-check the line at that ref before you quote it.
3. **Keep the [invariants](#invariants-you-must-not-break).** A change that can
   alter one output bit, hash, signature or quorum is a protocol change, not a
   refactor.
4. **Run the checks that cover your change** before you open a PR.
   [Build, test and lint](#build-test-and-lint) marks the heavy ones.
5. **Never commit secrets:** keys, tokens, wallet phrases or `.env` files. CI's
   secret scan fails on any it finds (`.github/workflows/ci.yml:88-97`). Run
   it with `--worktree` before you commit; by default it scans only `HEAD`.
6. **Update this file in the same PR** when you change behaviour it describes.
7. **Write no code comments.** Make the code say it with a name, a type or a
   smaller function. Put the reason for a change in the commit message or PR.
   `python3 scripts/ci/no_comments.py` fails CI on any comment. It allows only
   tool directives, license lines, clap `///` help text, PowerShell
   comment-based help at the top of a script, and a Python module docstring
   that the module reads through `__doc__`. It skips `vendor/`, `docs/`,
   `papers/`, data such as genesis, seed and non-code fixture files, six
   SHA-256-pinned files, and minified or source-map output.
8. **Turn corrections into checks.** When a review finds a mistake that can
   happen again, add a test, lint rule or script that fails on it. A sentence
   in this file is the last resort, not the fix.

## What ARC is

ARC is a chain whose staked validators order transactions with a
Mysticeti-inspired DAG consensus (`crates/arc-consensus/src/lib.rs:1-14`) and
run AI inference on an integer-only engine that gives bit-identical output on
every platform (`crates/arc-inference/src/integer_engine.rs:1-8`). Validators
hold model layer ranges and check results, while stake-0 community workers,
including the desktop app, run whole inference jobs
(`crates/arc-node/src/main.rs:435-446`).

## Repo map

The Rust workspace has 20 members (`Cargo.toml:4-24`). `desktop/src-tauri` and
`vendor/stwo` are excluded (`Cargo.toml:3`); the desktop builds from its own
manifest.

| Path | Contents |
|---|---|
| `crates/arc-node` | The node binary: CLI and startup (`src/main.rs`), HTTP RPC (`src/rpc.rs`, `src/rpc/`), consensus driver (`src/consensus.rs`), twin execution rules (`src/twin.rs`) |
| `crates/arc-consensus` | DAG consensus engine, validator sets and quorum (`src/lib.rs`), checkpoints (`src/security.rs`) |
| `crates/arc-state` | Accounts, WAL, snapshots, light client, recovery |
| `crates/arc-types` | Transactions, blocks and shared protocol constants |
| `crates/arc-inference` | Integer inference engine, canonical kernels, golden vectors, model loading |
| `crates/arc-crypto` | Signatures, hashing, VRF, threshold crypto, STARK proofs (Stwo only with the `stwo-prover` feature) |
| `crates/arc-bincode` | The bincode-v1 wire-format facade that hashes and signatures depend on |
| `crates/arc-net`, `crates/arc-mempool` | QUIC transport and peer protocol; the transaction pool |
| `crates/arc-vm` | WASM and EVM execution, precompiles |
| `crates/arc-gpu` | GPU and SIMD kernels (WGSL, Metal, CUDA) |
| `crates/arc-assign` | Work assignment: leases, placement, assignment certificates |
| `crates/arc-channel`, `crates/arc-cli` | Off-chain payment channels; the command-line client |
| `crates/arc-bench` | Benchmarks; some binaries need `--features benchmark-tools` |
| `crates/arc-legacy-bridge` | One-time launcher that moves a v0.7 install onto a pinned v0.8 stake-0 node |
| `crates/arc-olm` | Deterministic reasoning by typed DAG search |
| `agents/`, `relayer/` | Example agents; the Ethereum bridge relayer |
| `vendor/` | Vendored and patched dependencies (`stwo`, `wasmer-compiler`, `wasmer-derive`, `shared-buffer`, `third_party/glib-0.18.5`, `third_party/curve25519-dalek-4.1.3`) |
| `desktop/` | Tauri desktop app (TypeScript UI; Rust side in `desktop/src-tauri`) |
| `shared/` | Code both node and desktop use (`keep_awake.rs`) and front-end network config |
| `dashboard/`, `explorer/`, `wallet/` | Static web front ends |
| `sdk/`, `sdks/` | TypeScript and Python client SDKs |
| `contracts/`, `test/` | Solidity contracts and their Foundry tests (`foundry.toml`) |
| `scripts/` | Release, recovery, CI and helper scripts; `scripts/ci/` holds what CI calls |
| `tests/` | `release/` contract tests, `integration/`, `legacy-bridge/` |
| `deploy/` | systemd unit, cloud-init, nginx config and setup scripts |
| `docs/` | Prose docs, mostly historical; see [Docs status](#docs-status) |
| `papers/`, `faucet/`, `release/` | Whitepaper sources; the faucet service; the release signer allow-list |
| `genesis.toml`, `config.toml`, `testnet/` | Genesis, a sample node config (read only with `--config`), seed lists |

## Finding your way in the big files

Do not read these files whole. Search them, then read the whole function you
need and its callers: `git grep -n -e 'fn name' 8949910b -- path`.

| File | Lines | `mod tests` at |
|---|---|---|
| `crates/arc-node/src/rpc.rs` | 34,312 | 20321 (and 34044) |
| `scripts/recovery/archive-node.sh` | 22,367 | |
| `crates/arc-state/src/lib.rs` | 17,423 | 11187 |
| `scripts/recovery/recovery_rollout.py` | 15,494 | in `scripts/recovery/test_recovery_rollout.py` |
| `crates/arc-node/src/main.rs` | 13,976 | 10349 |
| `crates/arc-inference/src/cached_integer_model.rs` | 10,137 | 7077 |
| `desktop/src-tauri/src/node_manager.rs` | 8,833 | 5457 |
| `crates/arc-node/src/consensus.rs` | 8,172 | 5437 |
| `desktop/src-tauri/src/commands.rs` | 8,022 | several, the first at 76 |
| `crates/arc-state/src/recovery.rs` | 7,139 | 3970 |
| `crates/arc-consensus/src/lib.rs` | 6,831 | 4043 |
| `crates/arc-node/src/native_inference.rs` | 6,503 | 3540 |

- **`rpc.rs`.** Routes are registered in `serve` (`rpc.rs:2367`), lines
  2683-2916. `NodeState` is at 431 and is built by `build_node_state` (1869).
  List the later sections with
  `git grep -n -e '^// ─── ' 8949910b -- crates/arc-node/src/rpc.rs`. Health,
  chain, block, transaction, validator, faucet, state-sync and ETH JSON-RPC
  handlers sit between 3109 and 6785 under `// ----` banners. Inference starts
  at 6847, the validator pipeline at 9845 and 11019, the community registry and
  dispatch at 13962 and 14563, shard join at 19301. The ETH JSON-RPC port has
  its own router in `serve_eth` (`rpc.rs:3052`).
- **`rpc/` submodules** (`rpc.rs:25-28`): `community_routing.rs` picks the
  worker for a single job, `teacher_forced.rs` is the fast verification path,
  `twin_dispatch.rs` runs twin execution and the demand pump. Tests for the
  first two are in `community_routing_tests.rs` and `teacher_forced_tests.rs`,
  included into `rpc.rs`'s `mod tests` (`rpc.rs:20322-20323`);
  `twin_dispatch.rs` keeps its tests inline (`twin_dispatch.rs:2160`).
- **`main.rs`.** `struct Cli` (`main.rs:57`) holds every flag with its doc
  comment. `run_arc_node` (6942) is the startup path. Offline operator
  subcommands are in `OperatorCommand` (633), run by `run_operator_command`
  (4691).

## Build, test and lint

The workspace uses nightly-2026-03-16 (`rust-toolchain.toml:12-14`). The
desktop uses stable (`desktop/src-tauri/rust-toolchain.toml:2`), but only when
run from `desktop/src-tauri` or with `RUSTUP_TOOLCHAIN=stable`, as CI sets
(`.github/workflows/ci.yml:483-486`). Pass `--locked`, as CI does. Format with
`scripts/rustfmt-workspace.sh`, not `cargo fmt --all`, which would rewrite
vendored code (`scripts/rustfmt-workspace.sh:4-8`).

**Start light.** Run the tests of the crate you changed, one command at a
time: `cargo test -p <crate> --lib --locked`. Kernels or the engine: add
`cargo test -p arc-inference --lib --locked golden`. Wire types:
`cargo test -p arc-types -p arc-bincode --lib --locked`. Consensus:
`cargo test -p arc-consensus --lib --locked`. Docs only:
`bash tests/release/documentation_contract_test.sh`. Run the workspace rows
below only when CI needs them, and `./scripts/ci_check.sh --quick` before
`make ci`.

Line numbers in this table are in `.github/workflows/ci.yml` unless another
file is named. **Heavy** means a whole-workspace build or a long suite: run one
at a time, and only the ones your change needs.

| Check | Command | Line | Heavy |
|---|---|---|---|
| Format | `./scripts/rustfmt-workspace.sh --check` | 184 | |
| Lint | `cargo clippy --workspace --all-targets --locked -- -D warnings` | 202 | yes |
| Compile | `cargo check --workspace --all-targets --locked` | 380 | yes |
| Unit tests | `cargo test --workspace --lib --locked` | 383 | yes |
| Node binary tests | `cargo test -p arc-node --bin arc-node --locked -- --test-threads=1` | 402 | yes |
| `candle` feature | `cargo test -p arc-inference -p arc-node --lib --features candle --locked` (clippy at 223) | 225 | yes |
| `benchmark-tools` feature | clippy, check and test with `--features benchmark-tools` | 246-250 | yes |
| Integration and doc tests | `cargo test --workspace --test '*' --locked -- --test-threads=1`, then `cargo test --workspace --doc --locked` | 440-442 | yes |
| Golden vectors | `ARC_GOLDEN_REQUIRE_VECTORISED=1 cargo test -p arc-inference --lib --locked golden -- --nocapture` | `golden-vectors.yml:50`, `122` | yes |
| Release contracts | `bash tests/release/run.sh` | 64 | |
| Doc contracts | `bash tests/release/documentation_contract_test.sh` (CI runs it from `desktop/`) | 468 | |
| No code comments | `python3 scripts/ci/no_comments.py`; its tests are in `scripts/ci/test_no_comments.py` | `no-comments` job | |
| Secret scan | `bash tests/release/current_tree_secret_scan.sh --worktree` before you commit. CI runs it bare, which scans `HEAD` only. It downloads a pinned Gitleaks (`tests/release/current_tree_secret_scan.sh:17-24`, `58-74`) | 97 | |
| Shell | `bash -n` on every `*.sh` under `scripts`, `deploy`, `tests/release`, `tests/integration`; `shellcheck -S warning` on those plus `install.sh` | 749-792 | |
| Supply chain | `bash scripts/ci/run-cargo-deny.sh <manifest>` for each manifest listed | 733-736 | |
| Solidity | `forge fmt --check`, `forge test`, `forge build --sizes` | 813-823 | |
| Desktop | in `desktop/`: `npm ci`, `npx tsc --noEmit`, `npx playwright test --config playwright.gate.config.ts` | 466-469, 710 | yes |
| Desktop Rust | `RUSTUP_TOOLCHAIN=stable cargo test --manifest-path desktop/src-tauri/Cargo.toml --all-targets --locked` (or `cargo +stable ...`, `Makefile:82`) | 486, 671 | yes |
| Script suites | `python3 -m pip install "blake3>=1.0" "numpy>=1.26"`, `bash scripts/ci/run-script-suites.sh`, `node explorer/test-localdev-native.mjs`, then in `desktop/`: `npm ci && npm run test:unit` (`make test-scripts`, `Makefile:90-94`) | 963-972 | |
| Front ends and SDKs | `npm test` in `dashboard/`, `node explorer/test-contract.mjs`, SDK jobs | 151-165, 833-930 | |

`make ci` runs `./scripts/ci_check.sh --full` (`Makefile:97-98`), the local
gate for most Linux CI jobs. It does not run the Solidity (`forge`),
cargo-deny or script-suite jobs (`scripts/ci_check.sh:219-255`); run those
rows above when your change touches them. It is the heaviest command here.
`--quick` drops the secret scan and the integration, doc, desktop and SDK
checks, but still runs the workspace compile check, three clippy passes and
the unit tests (`scripts/ci_check.sh:219-242`), so it is heavy too.
`make test` also runs the `candle` unit tests
(`Makefile:58-60`). `make bench` fails as written, because its binary needs
`--features benchmark-tools` (`Makefile:133-134`;
`crates/arc-bench/Cargo.toml:40-43`).

### Running things safely

- A node started without `--peers`, `--seeds-file`, `--config`,
  `--shard-hosts` or a community RPC URL has no peers and nothing to register
  with (`crates/arc-node/src/config.rs:322-331`, `512-519`;
  `crates/arc-node/src/main.rs:7101-7107`, `7309-7321`). A stake-0 node is in
  community mode and registers with every configured community RPC URL
  (`main.rs:9139-9140`), including any in `ARC_COMMUNITY_RPC_URLS`
  (`main.rs:128-139`). Pass `--no-community` to be sure (`main.rs:568-580`).
- Any stake-0 node started without `--model` (stake 0 is the default) looks
  for the pinned model, about 4 GB, in a few standard paths and loads it if
  found (`main.rs:4807-4818`, `7058-7059`), unless `--no-model-autodiscovery`
  is passed. Pass `--no-model-autodiscovery` for explicit model-free observer
  runs, pass an explicit small test model, or run where none exists.
- `--community` also downloads that model when none is on disk
  (`main.rs:7063-7065`).
- Do not run `make join`, `make inference`, `make inference-node`,
  `make stats` or `make health`. They join or query a public network
  (`Makefile:109-120`, `137-142`).
- POST endpoints do real work. `/faucet/claim` submits a transfer to the
  mempool (`rpc.rs:4332`, `4535`). `/inference/run_sharded` runs the validator
  pipeline and signs an attestation with the node's validator key
  (`rpc.rs:12771`, `13064`, `12464-12466`). Even `GET /community/list` writes:
  it deletes expired registry entries (`rpc.rs:14536-14538`).

## Invariants you must not break

- **Integer-only inference.** The consensus inference path uses i64
  fixed-point arithmetic and no floats
  (`crates/arc-inference/src/integer_engine.rs:1-8`). Clippy warns on float
  equality for this reason (`Cargo.toml:176`).
- **Fast paths compute the same value.** The SIMD kernel returns the scalar
  kernel's exact value or refuses the input
  (`crates/arc-inference/src/canonical_simd.rs:1-8`). Batched prefill cannot
  change a value (`crates/arc-inference/src/canonical_prefill.rs:9-22`).
- **Golden vectors are fixed answers.** Expected tokens and BLAKE3 digests are
  committed in `crates/arc-inference/tests/fixtures/integer_inference_kat.json`
  and never recomputed from a second run
  (`crates/arc-inference/src/golden_vectors.rs:1-7`). CI checks them on five
  runner types (`.github/workflows/golden-vectors.yml:41-45`).
- **Wire format.** Hashes, signatures, WAL records, snapshots and peer messages
  commit to bincode-v1 bytes (`crates/arc-bincode/src/lib.rs:1-8`). The
  `bincode` dependency key points at that facade (`Cargo.toml:64-67`).
  Wire-compatibility tests pin byte layouts, for example
  `inference_attestation_body_wire_compat_v072`
  (`crates/arc-types/src/transaction.rs:2814`).
- **Quorum.** Quorum is the strict supermajority
  `total - (total - 1) / 3` (`crates/arc-types/src/lib.rs:26-38`), used by
  validator sets (`crates/arc-consensus/src/lib.rs:273`, `322-325`) and
  light-client finality (`crates/arc-state/src/light_client.rs:70-80`).
- **Membership.** Voting membership and power come only from the approved
  genesis or checkpoint. A peer's advertised stake never changes them
  (`crates/arc-node/src/consensus.rs:2486-2489`; `main.rs:75-84`).
  Checkpoints verify only against an externally trusted validator set
  (`crates/arc-consensus/src/security.rs:247-311`).
- **Commit rule.** A block commits under the two-round rule
  (`crates/arc-consensus/src/lib.rs:8-14`, `2144`). Only the round leader's
  block becomes canonical (`crates/arc-node/src/consensus.rs:1046-1048`).
- **Community results.** A result is accepted only when 2 distinct validator
  signatures agree on every layer range (`rpc.rs:6870-6876`, `15302-15336`).
  A reward needs 5 approvals from a fixed 6-validator committee, and issuance
  fails closed for any other set size
  (`crates/arc-types/src/transaction.rs:887-891`). Twin execution changes no
  consensus rule (`crates/arc-node/src/rpc/twin_dispatch.rs:5-8`).
- **Crypto code.** Do not rewrite crypto hot paths to satisfy style lints; a
  one-bit difference would split consensus
  (`crates/arc-crypto/src/lib.rs:1-4`). The allowed-lints list is deliberate
  (`Cargo.toml:182-205`).
  Both workspace lockfiles resolve Curve25519 4.1.3 through the vendored upstream
  RUSTSEC-2026-0620 backport. Its IFMA negation uses the upstream 32p bias;
  APIs, wire formats and backend selection remain unchanged. The source contract
  reconstructs the original archive's file tree and pins the two changed files. Registry-shadow
  auditing retains the advisory and rejects source drift, suppression and new
  findings. The public arithmetic regression pins the upstream answer across
  platforms; the remote IFMA qualification also requires the vulnerable original
  to fail and the original serial backend to pass. Earlier native qualification
  does not qualify a binary built with changed cryptographic source.
- **Test-only features.** `benchmark-tools` exposes predictable signing keys
  and must never reach a default or release build
  (`crates/arc-crypto/Cargo.toml:10-12`; `crates/arc-node/Cargo.toml:20`).
  Default feature sets are empty (`crates/arc-node/Cargo.toml:15`).
- **Fail closed.** `POST /inference/onchain/submit` always returns 503 until
  authorization is bound end to end (`rpc.rs:2794-2798`, `7844-7855`).

## How work and sharding flow

The native AgentRegistry family (`0x29`) uses ML-DSA-65 signer key hashes,
BLAKE3 manifest and memory commitments, fuel balances and irreversible
manifest-owner renunciation. Its separate caller/worker-signed metering
references committed `0x25` job markers without changing legacy rewards.
Registry metadata is account-root committed and transitions use one WAL
record. Read-only `/agent/registry` and `/agent/{slug_or_id}` routes expose it.
See `docs/agent-registry.md` for consensus constants, rounding, checkpoint
authorization, wire compatibility and renunciation semantics. This protocol
addition is not a deployment or evidence of live network activation.

The full account is [docs/HOW-SHARDING-WORKS.md](docs/HOW-SHARDING-WORKS.md).

`crates/arc-node/src/community_sharding.rs` supplies a bounded community
layer-pipeline coordinator with expiring leases, fixed partial-layer tiles,
session ownership, and idle-worker reassignment. Ready transitions rebalance
idle workers toward uncovered or underrepresented tiles without reducing the
current complete-pipeline floor; rejoining identities enter the current fairness
sequence. Bounded capacity-aware reassignment can first move an idle replacement
to free a stronger worker for a missing range. An exhaustive small-state check
compares convergence with feasible pipeline capacity and protects busy workers,
ready capacity, and lease acknowledgement fences. Its outputs require independent
verification and cannot authorize rewards. Its integer-model tests exercise
different partial models, including a 100-identity fairness simulation. This
simulation is not evidence of 100 connected operators. The module alone does not connect desktop workers
or replace the existing whole-job runtime described below.

`--community-shard-coordinator` enables signed lease, heartbeat, claim, submit,
and release routes under `/community/shards/`. Workers must register the
`shard-inference-v1` capability, an exact model commitment, and the canonical
execution profile. Whole-model and shard capabilities cannot be combined.
Requests bind the worker identity, coordinator, network domain, timestamp, and
nonce. Shard mutations use a separate bounded replay cache with a 30-second
clock window; ordinary-worker and validator authentication keep their existing
limits. Expiry uses a queue and per-identity counts. The coordinator requires a
loaded canonical model; it is off by default.
The status route reports verified dispatch available only with the enabled
coordinator, canonical model, and an independent validator verification plan.
`POST /inference/run_community_sharded` owns and cancels its shard session, checks
its exact result digest, coverage, token limits and EOS, then uses the existing
validator quorum verification before returning output. Public shard admission requires
an idle complete pipeline. Requests may overlap two additional verification slots,
while the configured overall cap remains 24 by default and at most 64.
Independent verification alone holds the shared public compute permits; queued
verification and shutdown stay bounded. Rewards
remain disabled for these multi-worker results.
Structured phase timing records shard execution, verification permit wait, and
quorum verification under the public coordinator boot nonce and session sequence.
The events contain no prompt, output, tokens, or keys. They record returned awaits;
an interrupted future can leave an incomplete trace, which must not be counted as
zero-duration work or a successful request.
Coordinator abort events include the same HTTP status returned to the caller. A
captured-event regression fixes the allowed field set and rejects private failure
details or model data in timing records.
This transport alone does not activate desktop nodes.
`--community-shard-worker` integrates the pinned partial worker into a managed
stake-zero node while preserving local RPC and the shutdown durability barrier.
It excludes whole-model and validator roles, requires explicit model and network
pins and a memory budget, and defaults to one compute thread. Existing local
recovery domains must match the supplied pin. Stop closes worker admission before
the lifecycle waits for drained tasks and acknowledges the WAL receipt.
Integrated workers retry exhausted transient connection, lease-reacquisition
and registration-recovery budgets with bounded, cancellable backoff while
retaining lease fences. After a lost release, an exact remembered prior
assignment is released again rather than rebound or accepted as new work.
Regressed assignments and fenced coordinator boots remain invalid. Integrated
partial workers acquire the shared update-drain permit before claiming work
and hold it through execution and submission retries. A closed gate suppresses
new claims while heartbeats and cancellation continue. Authentication, model and
protocol errors still stop the worker; the local RPC remaining up is not proof
that the worker is serving.
Stake-zero TCP `--full-integer-worker` and `--community-shard-worker` launches
with an explicit canonical GGUF model (excluding validators, chain
participation, shard holders, coordinators, native inference runtime,
`--tokenizer-only`, `--enable-i16`, `.arc-int8`, and `--rpc-unix`) bind their
loading RPC listener after the pre-bind barriers (signals, CLI/role checks,
data-dir lock, desktop shutdown watchers, identity, fast model file and
bounded GGUF header checks (including unverified header-only
`CanonicalShardMetadata::from_path` geometry and admission validation for
partial workers before binding, with mandatory full-file BLAKE3 verification
retained afterward), and `StateDB`/WAL replay, `--enable-community-rewards-v1` activation-height
pre-validation, and recovery-domain verification) and before blocking canonical
GGUF hashing and INT8 weight preparation (`crates/arc-node/src/worker_startup.rs`).
While model preparation runs, `GET /health` returns HTTP `200` with
`status: "loading"`, `startup_phase: "loading_model"`, a non-ready
`degraded_reason`, and `Connection: close`, while `/inference/readiness`,
`/community/worker/status`, non-`GET` methods on those routes, and all other
routes fail closed with HTTP `503`, `Retry-After: 5`, and `Connection: close`.
Preparation honors shutdown cancellation at chunk, header, tensor and layer
boundaries (`from_path_cancellable`, `verify_unchanged_cancellable`,
`CanonicalShardMetadata::from_committed_artifact_cancellable`,
`load_cached_model_canonical_i8_cancellable`), revalidates regular model paths
before full-worker open, and always joins the blocking task before bounded
supervised listener stop, watcher join, WAL sync, receipt acknowledgement, and
data-dir lock release; only cancellation with `shutdown_requested == true` and
a cleanly drained listener (no remaining live connections/handlers or stop
errors) exits cleanly and acknowledges a desktop shutdown receipt, while fatal
early-startup aborts retain the original error with cleanup context. On fatal
post-bind RPC errors without a clean shutdown request (including pre-handoff
`handoff_router` errors and unexpected server task returns or panics), the RPC
server signals its owned lifecycle shutdown sender to drain all RPC-owned
runtime tasks and waits for the inference compute barrier without aborting
active compute (while all fallible RPC state validations and settlement replay
run before spawning tasks), and the node then broadcasts shutdown, drains any
ETH RPC task, owned watcher/worker tasks, and consensus writers first, and runs
the final WAL durability sync while preserving the fatal error and never
acknowledging a clean desktop shutdown receipt. On success, the full RPC router replaces the loading router atomically on the same
bound TCP listener without a close/rebind gap, and outbound worker registration
or job claims begin only after preparation completes. Validators, non-eligible
roles, and `--rpc-unix` listeners keep the existing post-initialization
`rpc::serve` bind order unchanged.
Early, ordinary, and ETH TCP RPC listeners share a platform-aware binding helper:
Unix permits reuse after closing a socket; Windows never enables address reuse
that would allow a second process to bind an occupied port.
The offline `community-shard-worker --check-header-only` command returns bounded
header geometry and memory admission with `artifact_verified: false` and the
expected model pin. It neither hashes the complete artifact nor loads keys,
weights, or network state. It cannot authorize inference; the launched worker
still verifies the complete artifact before registration or execution. The
existing `--check-only` command retains full artifact verification. Both check
modes omit the worker key requirement and are mutually exclusive.
An ordinary cleanly stopped desktop node can prepare an unattended update with
launch-on-start disabled or a positively identified active startup retry. The
idle path takes a lifecycle fence, rechecks the data lock and never signals
detached or legacy nodes. Contention remains retryable; pending recovery and
manual-stop intent are preserved. Preparation suspends the current startup
retry; a safe abort restores only that still-valid intent, and a committed
update handoff cancels it. Manual lifecycle and settings actions invalidate
stale retry generations. The existing fenced durability-repair path retains
its separate recovery behavior. Managed crash recovery retries proven-clean
pre-spawn port and transient process-creation failures under the existing bounded
backoff, preserving its launch plan and lifecycle lease. Pending shutdown
receipts still require authenticated observer recovery; ownership, identity,
durability and cleanup failures remain fail-closed.
Worker quiescence response reads treat a valid reply for another process,
receipt nonce, or request as pending. Only an exact identity match can return a
reply; private-file validation, schema and size checks still fail closed before
identity matching. Existing quiesce and resume deadlines remain bounded, and
the reader never deletes a response or changes a shutdown receipt.
All desktop update schedules use the `UpdateDeadline` wrapper for wall-clock
deadlines and callback identity. Native ticks recover suspended startup,
periodic, failed-check, install and shutdown-reconciliation waits exactly once.
A manual reconciliation wait still recovers with automatic checks disabled.
Disabling, disposing or replacing a schedule invalidates its queued callbacks.
Focused regressions and a reference-model check exercise stale delivery,
same-clock replacement and callbacks scheduling successors without a browser
or node. A source check prevents controller timers bypassing the wrapper.
The desktop derives partial-worker mode from saved compute settings and typed
release pins, preserving managed identity and update rollback. Eligible existing
installations without a saved choice default to enabled; the obsolete legacy
upgrade question no longer gates activation. Explicit opt-outs remain off.
Startup queues saved worker models for owned asynchronous verification on every
launch. Saving enrollment does not mark a model verified; an interrupted first
preparation is requeued after restart. A valid legacy model candidate remains
on disk until the selected model path is durably saved, so cancellation does
not lose the candidate. Failed activation persistence keeps worker launch and
promotion blocked while bounded reconciliation retries the settings save.
Model preparation owns the entire async operation, including cancellable lock
acquisition, HTTP streaming, partial-file flush, verification and publication.
Dropping a caller signals cancellation while lifecycle drain still waits for
the operation to release its files and locks. Updater entrypoints synchronize a
per-node admission gate before draining; a fresh subscriber cannot bypass an
update fence merely because the node mutex is busy. Busy preparations preserve
ongoing work, and only actual fence release reopens preparation admission.
Shutdown and manual stop drain without requiring owned model operations to
acquire the node, settings or data-directory mutex. Native regressions hold
those mutexes while proving drain completion and resumable partial preservation.
Background model probes carry the original preparation flight's cancellation
receivers through every await. Persistent activation changes check live shutdown,
cancellation and update fencing after acquiring both settings and data-directory
locks. The coordinator owns admitted synchronous commits until their writes and
lock releases finish, so cancellation drain cannot return ahead of a settings
write. Recovery retries apply keep-awake changes while holding the settings lock,
so a later explicit preference save wins. Every supervised shutdown result
disables sharing keep-awake, including a stop error or task panic. A cancelled
background flight returns to monitoring without starting a fresh verification
or persisting a stale model selection.
The release pins
Singapore's verified coordinator identity, recovered domain and canonical model.
Eligible desktop workers use partial shards; explicit compute opt-outs and
unresolved shutdown recovery retain observer mode. An absent pin preserves the
whole-worker path for rollback tests.
Settings reads preserve saved compute choices and model selection. Memory limits
apply to the launch configuration without inventing a saved compute opt-out.
Below-memory-floor onboarding waits for hardware recommendations before
enabling observer skip or continue, disables the compute controls with observer
copy, avoids model downloads, and saves unresolved `computeConsent: null`
(preserving any existing explicit opt-out) so a later upgrade to eligible memory
can activate compute.
Desktop lifecycle and private-directory namespace ownership explicitly unlock
when released, so an inherited duplicate descriptor cannot retain an aborted
update's ownership. A duplicate closing later cannot release the next owner's
independently acquired lock.
Launches serialize the node guard before reading current saved settings, and a
newer lifecycle action cancels a pending launch. Settings writers release the
store guard before waiting for the node. Interrupted shutdown retains the child,
shutdown control and lifecycle ownership until a later stop completes. A ready,
consenting installation remains on the bounded reconciliation schedule so a
running observer can resume compute after recovery or model restoration.
Inactive installations also retain bounded monitoring without downloading or
starting compute; a later enrollment or resource change can resume preparation.
Home-relative legacy model paths expand only in the launch configuration and
preflight, preserving saved model selections. These
checks preserve a manually stopped node and use an already verified cached model
without requiring download conditions. Manual start and restart wake the
existing background reconciliation loop through a coordinator-owned
launch-reconcile watch when matching pending model verification remains armed,
handing off cleanly across a dying preparation flight while letting manual stop,
update fencing, shutdown, or superseded launches suppress promotion without
recording `ModelDownloadWait::Failed`. Invalid
saved-model verification falls back to observer mode without overwriting
`compute_default_notice_pending`, preserving explicit-consent repair gating and
background-default notice provenance.
Native ExitRequested, tray Quit and window close without a tray use the per-app
shutdown boundary. Repeated requests share one drain; stop failures retain the
owned child and recovery fences for retry. An idle unproven receipt remains
armed when the app exits and is never reported as a clean acknowledgement.
The updater remains responsible for draining before its Tauri restart request.
The rollout manifest's optional `gateway.community_sharding` boolean adds the
exact shard routes and coordinator flag only when enabled. Disabled rendering
preserves the sealed gateway bytes. Metadata and public requests are capped at
16 KiB, step submissions at 2 MiB, with a separate worker rate limit. The
validator IP restrictions and interlock remain required for every upstream.

`community_shard_executor.rs` executes only the assigned canonical partial
model with per-session KV limits, exact-retry caching, cancellation retention,
and lease/boot fences. It rejects full-model residency and non-owned weights.
Hidden activations are limited to ±2^30 in Q16 at coordinator and executor
boundaries; values outside that envelope are refused before arithmetic. The
coordinator follows the canonical legacy generation sequence, including BOS,
prompt prefill, repeating the final prompt token for first decode, and retaining
the EOS output token. The outbound `community_shard_worker` runtime registers a
signed shard identity, maintains leases during blocking model loads and execution,
and retries identical submissions using fresh request nonces. Shutdown drains
blocking work before release; reassignment drops the previous partial model before
loading the next. TLS coordinator identity and transaction domain are pinned by
the caller. `arc-node community-shard-worker` runs without chain state or inbound
listeners. It requires coordinator, recovered-domain and full-artifact identity
pins, a private worker key, and an explicit RAM budget. `--check-only` inspects
admission without keys, network registration or tensor loading. Run mode uses one
compute thread by default and drains work on shutdown. Its conservative admission
requires capacity for all shard roles because role-aware placement is not yet
implemented. The integrated desktop path described above selects this runtime for eligible
workers. Network tests use small canonical fixtures; they do not establish
deployed capacity or operator availability.

`load_cached_model_shard_canonical_i8` reads only its assigned layer weights
from a GGUF, without preparing optional quantizations. It validates a strict
partial range before reading tensor weights. Its GGUF tests execute two partial
models across prefill and decoding and compare tokens and logits hashes with
the full canonical engine. It does not define downloadable partial artifacts.
Validator range loading uses the same canonical-only preparation without transient
optional quantizations. Clamped terminal ranges retain their output head; golden
checks cover full, split and disjoint ranges against the canonical engine.

`canonical_shard_admission` inspects one bounded, captured GGUF header before
canonical config allocation. It checks geometry and estimates partial-model
residency, first-shard embeddings, last-shard output weights, temporary loading
buffers, metadata heap storage, and reserved KV bytes. Admission rejects a range
that exceeds the caller's explicit RAM budget. This estimate is conservative
payload accounting, not a guarantee of process RSS; artifact identity still
requires the full-file commitment. Worker timing and reconnect limits are bounded,
and active heartbeats run even under a continuous stream of work. A network test
exercises 100 signed worker identities using tiny canonical models; it does not
prove 100 independent live operators or production-model speed.

`arc-node recovery qualify-peer-state` opens an already copied,
disposable `peer-recovery-candidate-*` directory. Its hash-pinned manifest binds
the target signing record, genesis, state WAL, recovery domain, and raw finality
certificate. It replays persistent state and signed DAG records without opening
listeners, loading models, signing, or activating a validator. The command may
write inside the disposable candidate; it does not establish capture atomicity
or completeness of the operator's supplied prior signing high-water marks.
`recovery inspect-peer-capture` inspects a disposable copied DAG generation and
preserved target signing record to locate candidate certificate heights before
full WAL replay. It does not verify the state WAL, DAG signatures, finality, or
complete prior signing history; `qualify-peer-state` remains required.
Qualification requires both restored proposal and commit cursors above the
target's supplied prior signing bound, preventing resumed skip voting on old
rounds even when the proposal cursor is newer.
`scripts/recovery/wal_precopy.py` streams a bounded append-only WAL prefix into
a create-only candidate. Its receipt is explicitly unqualified: capture of the
remaining state, signed finality checks and full peer qualification are still
required. It neither stops a service nor replaces any live state.

`scripts/recovery/peer_capture.py` captures a bounded WAL tail and recovery files
under a short cgroup-v2 freeze with an independent parent-death thaw watchdog.
Its target publisher rejects stale destinations, verifies the whole pre-copy
before and after appending, and retains the advisory lock through durable
publication. Capture and publication receipts remain unqualified; finality and
both signing-cursor bounds must pass the offline qualifier before activation.
Recovery startup retains its verified replayed state and binds the WAL writer
to the exact opened file bytes and accepted sequence before returning it. It
rejects missing or changed WALs and preserves tail quarantine and native-context
restoration; it does not bypass replay, checkpoint roots, or signed DAG checks.

Normal `POST /inference/run` prefers an eligible complete community partial
pipeline before whole-worker dispatch. It preserves forced-local, public-demo,
and recovery-probe paths and forwards a selected partial pipeline's error
without a second dispatch. Readiness includes this capacity through the existing
v1 sharded flag, preserving its nine wire fields. Partial results retain their
verification and participant evidence without inventing rewards or settlement.
Desktop direct inference first checks the compiled partial coordinator through a
bounded, read-only, uncached readiness endpoint that binds coordinator, domain,
model and prompt capabilities. Its dedicated compute-only POST cannot change
wallet or receipt origins; explicit custom origins retain their existing path.
Sharding-enabled gateway generation admits this exact GET route with the same
interlock, method and resource bounds as shard status. Preflight failures may continue the existing route selection. Once a POST is
attempted, errors are terminal and cannot trigger another inference dispatch.

The optional `partial_shard` worker status reports loading, lease expiry,
reconnects, and partial steps separately from whole jobs. Expired ready or
computing leases clear their displayed range; partial steps do not count as
whole answers or rewards. Legacy whole-worker payloads omit these fields.
The desktop rejects unknown or contradictory worker payloads, displays partial
steps separately, and clears expired assignments. The Linux candidate workflow's
`desktop-ui` mode builds the frontend, checks state transitions, captures the
partial-worker ready, computing, failed and stopped views alongside
`below-memory-floor-compute.png` in a single browser worker, and verifies all
five required PNG files and the HTML report are non-empty before artifact
upload.

`scripts/qualification/run-recovery-peer-tests.py` runs the exact mandatory
recovery and sharding tests on a single build worker and rejects missing cases
or ignored tests. Use the `recovery-peer` mode of the Linux candidate workflow
when local resource limits prohibit compilation.

### Whole-model compatibility path

- Whole-model community workers reserve a durable certificate nonce before
  signing through `worker_attestation_nonce.rs`. A private, exclusively locked
  per-identity record under `community-worker/` survives ordinary restarts;
  each reservation persists the next counter before producing a signature.
  New records begin at `2^63`, separating them from the ordinary legacy
  low-counter sequence. This does not protect against restored older records,
  deleted worker data, cloned identities, or arbitrary historic high nonces;
  the unchanged chain certificate-replay guard remains authoritative.
  Invalid records and reservation failures stop worker registration and claims.
  Compute-only nodes drain before returning a fatal error, and a worker failure
  discovered during clean shutdown withholds the desktop shutdown receipt after
  the WAL barrier. Chain participants stop this worker path without stopping
  consensus. Partial workers do not use these whole-job certificates.
- Verified community reward settlement in `crates/arc-node/src/rpc.rs`
  reconciles against local committed `StateDB` state before journaling,
  retrying, releasing early answers, reporting live-mempool pending status,
  or counting unpaid capacity. Indexed same-job `0x25` receipts remain
  authoritative (ahead of live mempool entries, without emitting conflict
  warnings on normal mining); when no same-job receipt is indexed,
  authoritative same-domain committed v3 or shape-validated legacy job,
  worker-certificate, and recovery-probe markers (`balance == 0`,
  `staked_balance == 0`, `nonce == 1`, non-zero `code_hash`) classify as
  terminal unsubmitted conflicts (`reward_certificate_already_paid`,
  `reward_recovery_probe_already_paid`, or
  `reward_job_already_paid_receipt_unavailable` with `submitted: false`,
  `confirmed: false`, `retry_running: false`, and `prior_job_id` when
  present) without claiming the current job was newly rewarded. Terminally
  conflicted entries are pruned from memory and the durable settlement
  journal (including on restart replay and post-schedule submit
  reconciliation), excluded from unpaid budget and high-water capacity, and
  never respawn retries from status or idempotent replay paths (with
  `recovery_probe_status_response` remaining lock-free); ordinary dust
  accounts at legacy marker addresses cannot forge payment, non-v3 occupied
  legacy marker addresses remain refused without claiming payment, and
  transient approval, network, or index/journal corruption checks preserve
  existing retry and fail-closed behavior.
- Whole-model public jobs retain the two-permit compute limit described at
  `8949910b` (`rpc.rs:179`). The partial pipeline above has separate admission.
- A whole-model worker job is not split. One stake-0 worker runs every layer
  (`main.rs:435-446`, `8461-8467`, `9189-9206`); the job carries no layer
  range (`rpc.rs:14626-14664`).
- Twin execution, off by default, runs the same job on two workers and
  compares them (`main.rs:524-529`; `crates/arc-node/src/twin.rs:520-544`).
  It duplicates work; it does not divide it.
- Since v0.8.19 a single job is held for up to 1.5 seconds for the fastest
  measured worker among those waiting on that coordinator; after that any
  eligible waiting worker may take it. Every 4th decision tries an untried
  worker, if one is waiting
  (`crates/arc-node/src/rpc/community_routing.rs:186-205`, `239`, `280`).
  Public-request and public-demo twin legs use this same speed preference,
  among workers accepted by the independent-worker and diversity checks.
  A held leg reselects if its chosen worker becomes a sibling or stops waiting.
  Verified twin legs teach the router using coordinator-observed elapsed time
  per model position; unverified output and worker-reported timing do not.
  Caller twins dispatch immediately when no eligible waiter has a measured speed.
  An ineligible caller leaves held twin work available to other workers, and a
  declined twin clears its old availability claim until the next claim request.
  Background twin jobs retain their existing fairness and reserve rules.
- Validators hold layer ranges and verify results; each range needs 2
  agreeing signatures (`rpc.rs:6870-6876`). Prefill overlaps across hops,
  while decode passes every hop once per token (`rpc.rs:11989-11998`).
- `--auto-shard-join` is off by default and only plans. At v0.8.20 the
  planner first fills the largest uncovered gap, which need not be on the
  six-range grid (with no holders it is the whole model). When every layer is
  covered, it replicates an on-grid range or returns 409 (`main.rs:591-602`;
  `rpc.rs:19342-19355`, `19360-19374`, `19417-19423`).
  Join-plan coverage uses interval boundaries from the same fresh registry
  snapshot as placement; a caller's layer count never sizes a coverage bitmap.
- v0.8.20 desktops share by default on eligible machines. A new sharer gets a
  core cap of a quarter of the logical cores (at least one) unless a count is
  stored; an install already sharing keeps its cores
  (`desktop/src-tauri/src/commands.rs:981-1028`). They take whole jobs.
- More workers add capacity only up to each coordinator's limit. One job gets
  faster only when routing finds a faster worker.
- `/shards/auto_plan` returns a proposed layout without registering it. Its
  node addresses must be authenticated validator identities from signed shard
  announcements; malformed identities fail closed. A model hash is never a
  node address (`crates/arc-node/src/rpc.rs`, `compute_auto_shard_plan`).

The manual community-shard qualification workflows use temporary GitHub-hosted
workers and never count them toward an operator target. Artifact downloads resolve
the GitHub CLI from the caller's PATH before launching that exact executable with
the minimal child environment, so user-local CLI installations work without
inheriting proxy or debug settings. The scaling qualification
selects either the pinned Singapore or Amsterdam coordinator; all worker, transport,
readiness and cleanup checks use that same identity. Both selections require a quiet
coordinator with zero existing partial workers and sessions. Existing Singapore
artifacts retain their original identity and default selection.
The scaling qualification
binds twelve distinct machine boots and measures six sequential requests on six
workers, six requests at concurrency two on twelve workers, then six sequential
requests after the added workers leave. It records client timing, exact participants,
and server-reported verification; it does not prove unbounded scaling or independent
client verification. Phase artifacts bind workflow, attempt and cohort digest.
Cleanup proves each owned worker released its lease and deleted its temporary key.
The controller never retries an inference POST. These workflows require an exact
completed Linux candidate and a quiet coordinator; do not overlap them with a
coordinator restart or count synthetic fixtures as measured performance.
The bounded phase-evidence parser reads the production text formatter inside
journal JSON `MESSAGE` fields and joins only supplied, independently validated
response session keys. It preserves missing and aborted phases, rejects duplicate
events and malformed target records, and does not infer server concurrency or
request success. Its formatter fixtures are synthetic until a deployed capture
has been checked; the parser's regression tests run in the script-suite CI gate.
The optional overlap experiment keeps twelve temporary machines for all three
arms and offers concurrency two, four, then two, with six, twelve, then six
requests. Its cohort, phase, supervisor and summary schemas are distinct from
worker-count scaling. Every machine starts with the cohort and stops on the
verified completion marker. Client HTTP intervals remain separate from server
phase timings; neither proves server admission concurrency. Phase reports first
snapshot and validate the bounded controller files, then correlate supplied
journal records without publishing raw logs or treating them as authenticated
request-success evidence.

## Releases and versions

The separate legacy bridge v0.7.15 was published and promoted to global Latest
on 30 Nov 2026 at merge `0f99b4651cb0a1d02245ee53eb83b59db9afc997` (GitHub
release ID `463811451`, 7 assets, Linux launcher SHA-256
`7e266bae6c9ded964280eaf6424afe64103b2af3d4de7b551c5b1e48bef6c536`). It remains
GitHub's global Latest and still pins the immutable, owner-signed v0.8.29 node
release at `380d83ca34a433da9775ff427afc8311229a21d4`. For v0.7.15,
`pins/active.json` was regenerated from published v0.8.29 with
`pin-release.py --tag v0.8.29 --write`; those authentic published v0.8.29
`SHA256SUMS` and `SHA256SUMS.sig` fixtures remain preserved under
`crates/arc-legacy-bridge/fixtures/v0.8.29/` (`HISTORICAL_V0829_*` tests).
Automatic handoff runs derive
`desktop_tag` from `pins/active.json`, and any explicit `desktop_tag` or
`latest.json` mismatch against `pins/active.json` fails closed before
fetch/build/signature checks and again at handoff assembly. GitHub's published
global Latest remains v0.7.15 after its v0.7.15-specific native acceptance run
`46483144826`, signed handoff run `46483148204`, and non-Latest published-asset
canary `46490743797` passed (those links apply only to published v0.7.15 and do
not qualify candidate v0.7.16). Modern v0.8 releases (including published
v0.8.29 and v0.8.32) must remain non-Latest;
v0.7 desktop Settings checks currently discover v0.8.29 through the published
v0.7.15 bridge's `latest.json` on global Latest. Publication does not establish
installed-node uptake or live shard coverage. The headless acceptance runs both a fresh v0.7
install and an existing immutable v0.7.14 bridge; the latter checks that the
update from v0.8.13 to the pinned v0.8.29 node release preserves the bridge
identity, data directory, WAL prefix, genesis
binding and saved compute opt-out. It also
reopens upgraded data with the previous node, recovers through the real updater,
and qualifies an explicitly opted-in worker against the old 30-second health
deadline on a remote runner with enough memory. Desktop acceptance exercises
the same bridge-to-bridge rollback after its normal child-kill lifecycle on
Linux, Windows and the opt-in macOS leg. These are release qualification gates,
not evidence that operator machines have adopted the bridge. Legacy
headless updaters pull on their existing schedule; v0.7 desktop app updates
still require their local update check. Neither path supplies remote control
or proves a count of active operators. The published v0.7.15 bridge treats absent compute consent as
enrolled and preserves an explicit saved opt-out. Eligible enrolled headless and
desktop installations reuse or download the pinned canonical model while an
observer serves health, then drain that observer before activating compute.
Preparation retains bounded retries, disk and memory admission, exact model
verification, and cancellation; explicit opt-outs prevent preparation.
Transient preparation failures (`EX_TEMPFAIL` and `EX_UNAVAILABLE`) retry in
three-attempt short bursts (5 s, 15 s) separated by a 20-minute cancellable
cooldown while the healthy observer stays running without a restart, rechecking
enrollment and admission at each retry boundary and never overlapping
preparation children. Stop/cancellation, explicit opt-outs, and unsupported
memory suppress further preparation (keeping unsupported-memory hosts in
observer mode with no lowered floor), while terminal configuration, integrity,
protocol, and unknown failures (including fresh digest mismatch, fresh oversize,
or non-transient HTTP 4xx fetch refusals such as fresh HTTP 416 as `EX_CONFIG`)
fail closed without indefinite retries. Resumed or pre-existing partial digest
mismatches discard the partial and remain `EX_UNAVAILABLE`, and narrow transient
post-download verification/rename I/O errors (`Interrupted`, `WouldBlock`, and
Windows sharing/lock violations 32/33) retry while preserving a verified partial
and map exhaustion to `EX_UNAVAILABLE`.
Symlinked model paths are rejected before activation for every role. The bridge
defaults to `auto` worker mode (persisted separately in `compute-worker-mode`
so `BridgeState` keeps its v0.7.14 schema): on Linux, macOS and Windows, when
optional `shard_worker` pins (derived from the tag's `install.sh` by
`pin-release.py`) are present, it checks fresh host memory (16 GB nominal
floor, 6 GiB available, 4 GiB OS reserve, half-visible cap, clamped on Linux
by effective cgroup v1/v2 limits including ancestors and on Windows by
physical, commit, virtual and hard working-set limits only when
`IsProcessInJob` positively reports not in a Job Object; any direct or nested
Windows Job Object membership or failed query fails closed before spawning
preflight because `QueryInformationJobObject(NULL, ...)` only inspects the
immediate job and not ancestor limits or aggregate job headroom), runs a
bounded 10-second unverified header-admission check (`community-shard-worker --check-header-only`, supervised in a Unix
process group or suspended-spawn kill-on-close Windows Job Object, requiring
exact outer fields with `mode="header-admission-only"`, `artifact_verified=false`,
and at least 6 admitted layers), rechecks memory after preflight, and launches
`--community-shard-worker` (rewards disabled) without whole-model flags.
Unresolved child-process, Windows Job Object, or pipe-reader teardown failures
during memory probing or header-admission preflight propagate as typed fatal
cleanup errors and refuse node launch in both `auto` and `shard` modes rather
than falling back, while verified-cleanup timeouts, output-cap overflows, probe
unavailability, and admission failures keep `auto` in observer mode for retry.
Automatic activation never falls back to whole-model compute. The
launched `arc-node` still performs full-file BLAKE3 model verification after
early `/health` bind before registration or weights (`install.sh` retains full
`--check-only`); unsupported platforms fail closed before probing or spawning,
and Windows desktop promotion requires an authenticated clean shutdown receipt.
Windows recovery verifies the exact prior owner-signed cached release before
draining an armed receipt; missing prior verified bytes preserve the recovery
fence. A private lifecycle nonce binds the namespace and spawned node. macOS
desktop helpers use close-on-exec EOF supervision and validate the exact legacy
path to node-directory binding. Unix promotion checks shutdown again after
restoring signal handlers, and exhausted stop grace is not restarted.
Fresh headless acceptance waits for default-enrolled shard promotion and completed
local startup before checking node identity, role, pins and state. Loading health
alone cannot qualify it. Restart and corrupt-cache recovery repeat that readiness
proof; rejected model choices preserve the verified model record, and reinstall
preserves the subsequently saved compute opt-out.
Both `v0.8.29` (pinned by published v0.7.15) and `v0.8.32` (pinned by candidate
v0.7.16) support bounded `--check-header-only` qualification and disable model
autodiscovery on observer launches.
Explicit `full` bypasses preflight, and explicit `shard` fails closed.
The legacy workflow also accepts a published bridge tag and its expected Linux
x86_64 SHA-256 from the qualified handoff. Those separate read-only canaries
check the immutable non-Latest release against the exact checked-out tag,
compiled pins and signed node manifest, then give the downloaded launcher
to the unmodified previous-bridge headless updater acceptance on isolated
Linux runners (`published-canary-linux` from v0.7.14 and
`published-canary-v0715-linux` from v0.7.15). They build no replacement launcher
and record published-asset evidence separately. Promote a bridge candidate to
Latest only after both historical and direct canaries pass; their runners do
not count as independent operators.
Rollback and original-binary preservation classify exact version output and
reject every bridge executable, including an older bridge version. An existing
preserved original is never replaced by a later updater's previous binary.

The next legacy bridge candidate checked in on this branch is v0.7.16
(`crates/arc-legacy-bridge/Cargo.toml` = `0.7.16`,
`crates/arc-legacy-bridge/pins/active.json` pinning published v0.8.32 at
`72d09e128bda379d91c75d6d70980eba13d34bab`, `SHA256SUMS` SHA-256
`86c109d975a96e29ac1e43cc0170eb504618914edd614483474e7fc602449c53`,
`SHA256SUMS.sig` SHA-256
`ecf4b5fd359ca69789e3e216b531ed2132e55be722b80b883016e446fbe824ff`, with
checked-in `crates/arc-legacy-bridge/fixtures/v0.8.32/SHA256SUMS{,.sig}` and
preserved historical `crates/arc-legacy-bridge/fixtures/v0.8.29/SHA256SUMS{,.sig}`
plus `HISTORICAL_V0829_*` unit tests). It adds direct v0.7.15 upgrade
acceptance (`tests/legacy-bridge/previous-release-v0715.json` schema
`arc.legacy-bridge.previous-release.v2`,
`tests/legacy-bridge/headless-v0715-upgrade-scenario.sh`, scenario
`previous-bridge-v0715` in `.github/workflows/legacy-bridge.yml` alongside
`fresh` and historical `previous-bridge`) and the second non-Latest
published-asset canary `published-canary-v0715-linux` alongside
`published-canary-linux`. Candidate v0.7.16 is not yet qualified, published, or
global Latest; both historical (v0.7.14) and direct (v0.7.15) native
qualification, signed handoff (`desktop_tag=v0.8.32`), non-Latest publication,
and both non-Latest published-asset canaries (`published-canary-linux` and
`published-canary-v0715-linux`) are required before promoting v0.7.16 to Latest.

The latest published modern release is v0.8.32 (workspace and desktop manifests
at `0.8.32`; published `2026-12-02T06:02:29Z`, GitHub release ID `465880401`,
author `github-actions[bot]`, 30 immutable non-global `Latest` assets, explicit
release run `46809556914/1` with 27 required jobs succeeded and 1 expected
skipped draft-cleanup job, separate expected fail-closed default tag-push run
`46809525551`, `SHA256SUMS` SHA-256
`86c109d975a96e29ac1e43cc0170eb504618914edd614483474e7fc602449c53`,
`SHA256SUMS.sig` SHA-256
`ecf4b5fd359ca69789e3e216b531ed2132e55be722b80b883016e446fbe824ff`, update
attestation SHA-256
`093daf086cd600ed5afedd909a9c4164980341718256cdd2862be10210e54d0b`, and
unchanged `install.sh` SHA-256
`dad2d2499dc707ee15bb578d6cad7ace68ba3fc9d56fe8ac7ef7a7e09d361e44`). v0.8.32
shipped under `existing-recovered-chain-update-v1` (which refuses legacy v0.7
migration in `install.sh` and does not authorize legacy validator retirement).
As of 2026-12-02, all six live production validators (`ams`, `nyc`, `lax`,
`lhr`, `nrt`, `sgp`) upgraded and independently finalized on exact v0.8.32
(`72d09e128bda379d91c75d6d70980eba13d34bab`, Linux x86_64 binary SHA-256
`0ffef56354abc2dcdb4bfe0dda8c27a95a9d7d6488f8fca78faf603c169340a3`; preflight
run `46758791889/1` passed all 22 jobs and protected handoff run
`46809049738/1` passed with artifact `15570247819` / digest
`sha256:5f767ba0027af1d5ddd845f05ca5b708aa9c276fcbc27901b0da24fd49ec4d34`), so
live validators no longer run v0.8.26, v0.8.30, or v0.8.31. Historical
immutable tags v0.8.30 (`d7752d719dc4c4678ffc6b39f3c46adb23c352be`, explicit
release run `46677060581` failed on `sdks/typescript` devDependency
`cross-spawn` `7.0.6` / `GHSA-ghv9-86vm-4v8m`) and v0.8.31
(`08b2a272e130c4c96ee00332c6e797e74dca21c0`, binary SHA-256
`62cb44b2bf6fb5ec6f35db28995349652616f24482bb0092e57a7f674708d6a9`, explicit
release run `46745638867/1` / `release-quality` job `142994948004` failed on
`sdks/typescript` dev `minimatch` `11.0.1` / `GHSA-cf2h-pxjq-68xw` high and
`GHSA-c859-jr93-m5j4` moderate; separate expected fail-closed default tag-push
run `46745623678`) remain fixed and not published. GitHub's global `Latest`
remains legacy bridge v0.7.15 (release ID `463811451`, 7 assets), which still
pins published v0.8.29 (`380d83ca34a433da9775ff427afc8311229a21d4`, historical
`desktop-update-existing-validators-v1` profile against an attested validator
baseline of v0.8.26 at publication). As observed on 2026-12-02 (05:48–05:49
UTC across all six validator registries), live community inventory is 6
registered worker identities (4 eligible whole workers and 2 ready partial
workers covering `[0,6)` and `[6,12)`, with 4 ranges missing: `[12,17)`,
`[17,22)`, `[22,27)`, `[27,32)`); the independent physical operator count is
unknown—publication does not prove live fleet uptake, not a complete six-range
community pipeline, and not 100 active operators (validators, fixtures,
simulations, CI runners, temporary VMs/downloads, native cohort records, and
historical 12-temporary-worker benchmarks are not operators). The headless installer defaults `--worker-mode`
to `auto`. With a model it qualifies the pinned community partial-shard mode
through the node's offline `community-shard-worker --check-only` command. The
qualification requires the desktop's nominal 16 GB floor, available-memory
headroom, six admitted layers and a bounded working-set budget. Memory credit
comes only from a matching managed worker that the transaction will stop.
Ineligible `auto` hosts fall back to whole-model mode and reassess on later
updates; explicit `full` persists; `shard` refuses failed qualification before
stopping the old service; explicit `--observer-only` remains observer-only. The separate
`worker-policy.conf` records configured and resolved modes, model, policy
revision and the running installer's digest. Same-version `--update-only`
reconciles missing or stale policy and can promote automatic whole-model
fallbacks to `shard`, while unchanged policy is a no-op and downgrades remain
refused. Older scheduled installers replace `arc-installer` with the signed new
installer first and reconcile policy on the next scheduled cycle; `--no-service`
and `--no-auto-update` installs have no `arc-installer` and must rerun a
verified `install.sh` manually. The policy participates in service rollback.
Root-owned staging streams bytes to the target user for user-owned installs,
while that user's transaction snapshots stay in a separate private directory;
the release staging directory remains private to the installer. Signed release
verification, legacy migration fences and data preservation remain required.
Installer regressions run in the remote release-contract gate for this release.
During `--update-only`, captured service state distinguishes an automatic
restart from an intentionally stopped installation. System and user services
retain enablement, recover enabled failed units, and leave inactive units
stopped; disabled failed units remain stopped. Recovering a failed system or
user unit first clears its scoped start-limit state; failure to do so rolls back.
Unloaded or disabled launchd
jobs and stopped or disabled updater schedules retain their prior state.
The unprivileged `system-user` updater waits through bounded automatic-restart
transitions and verifies the replacement process identity without acquiring
additional privileges. A failed root-owned unit requires explicit operator
recovery, and an unprivileged request to disable its updater is refused before
changing files. Rollback unloads newly activated launchd jobs and reports any
service state it cannot restore. Health verification remains mandatory when a service is expected to
run; staging files for a positively identified stopped service is reported as
staged, never as serving inference.

The v0.8.29 installer adds default compute enrollment when no
explicit model is supplied. It verifies a reusable canonical artifact or
prepares the pinned download before the service transaction, then repeats
memory and shard admission checks. Failed automatic admission stays observer
and never selects a full-model fallback. `--observer-only` and
`--enable-compute` persist the compute choice, with strict boolean parsing;
pending model preparation is reconsidered by same-version updater runs.
Managed system caches are inspected and hashed through their install-owner
boundary. Verification distinguishes a genuine mismatch from unavailable
credentials or I/O: transient failures preserve model bytes, provenance and an
existing healthy service for retry. Publication prevalidates the managed marker,
retains resumable partial downloads, and reclaims only proven-owned quarantine.
Release qualification and publication are not live fleet-adoption proof, do not
claim unbounded scaling or 100 active operators, and do not provide a remote
command for offline clients.

Observer model-discovery and inherited-environment isolation (v0.8.29):
`arc-node` exposes `--no-model-autodiscovery` gated
by `should_auto_discover_model` and `validate_model_discovery_policy`, rejecting
conflicting compute, model-loading, shard, tokenizer, and auto-download flags
(`--community`, `--model`, `--full-integer-worker`, `--community-shard-worker`,
`--community-shard-coordinator`, `--tokenizer-only`, `--shard-range`,
`--shard-start`, `--shard-end`, `--auto-shard-join`,
`--native-inference-runtime`, `--native-inference-artifact`) at parse and
validation time while preserving standalone stake-0, `--community`, and
activation-only `--native-inference-activation` defaults;
`resolve_community_networking` keeps `--no-community` disabled even when
`--community-rpc-url` values are present. Managed desktop launches
(`desktop/src-tauri/src/node_manager.rs`) scrub inherited
`ARC_COMMUNITY_RPC_URLS` and `ARC_MODEL_URL`; ordinary observer launches
(explicit observer, opt-out, sub-16 GB RAM, missing/unreadable model) require
and pass both `--no-community` and `--no-model-autodiscovery` and fail closed
when the binary lacks either flag without adding observer probes to worker
modes. Desktop `--help` probing runs off Tokio through bounded process-tree
supervision (`desktop/src-tauri/src/bounded_probe.rs`: null stdin, discarded
stderr, stdout-only 256 KiB / 5 s bounds, Unix dedicated process-group kill
before reaping and Windows suspended startup into a kill-on-close Job Object,
single-threaded `PeekNamedPipe` polling and explicit teardown-failure reporting)
with repeated owned-group termination until pipe closure. On macOS, a group-kill
`EPERM` is accepted only while the leader remains unreaped and a bounded native
process inspection proves every remaining group member is a zombie. Transient
Darwin exit transitions retry within the existing group/pipe cleanup deadline;
a timeout retains the final diagnostic and the unreaped leader keeps process
group ownership through the proof. Live members,
unreadable membership and truncated inspection still fail teardown. Windows
environment and closed-stdout descendant regressions use actual Rust fixture
processes rather than shell redirection assumptions. Windows teardown pins
job-member handles, verifies membership before waiting, and requires both zero
active processes and signaled tracked handles within one cleanup deadline.
The descendant regression pins its handle before releasing the fixture, so
post-exit PID reuse cannot substitute an unrelated process. Private Windows replacement
uses a validated, write-through source handle and `FileRenameInfoEx` POSIX
replacement semantics so existing authenticated response readers retain the old
complete file while new readers open the replacement; unavailable semantics fail
closed. The rename buffer uses checked UTF-16 byte lengths and allocation-base
addressing, and both paths use the same Windows namespace policy. The read handle
keeps the existing writer-exclusion contract. Native regressions retain old readers
across repeated publications and reject invalid paths, DACLs and exclusive targets.
The write-through metadata guarantee is documented by Microsoft for NTFS; ordinary
CI does not constitute a power-loss or cross-filesystem qualification.
The capability probe caches parsed CLI flag
tokens once per exact canonical executable identity only after a clean exit `0`
(transient spawn, non-zero, timeout, overflow, and teardown failures are never
cached). Captured older-binary durability recovery (`recovery_launch`) remains a
separate typed compatibility path that passes whichever isolation flags the
captured executable supports, scrubs those environment variables, and logs a
warning naming any residual legacy limitation until recovery completes and
`arc-node` is updated. The isolated observer model-policy qualification filters
Linux process parent and group identity before reading executable links, avoiding
unrelated privileged processes; an unreadable owned candidate still fails closed
and the pidfd identity checks remain required before signaling.
Its syscall parser accepts both bracketed stderr PID prefixes and the numeric
PID prefixes emitted by `strace -f -o`, retaining strict completeness, exit,
unfinished-call and zero-model-access checks for both formats.
Headless `install.sh` observer installs enforce the
authenticated release version floor
(`OBSERVER_NO_MODEL_AUTODISCOVERY_MIN_VERSION=0.8.29`) before entering the
install transaction without executing an unbounded Bash `--help` probe, render
`--community-mode --no-model-autodiscovery` with the six `--community-rpc-url`
relay origins, scrub `ARC_COMMUNITY_RPC_URLS` and `ARC_MODEL_URL` in
`run-arc-node` for all modes, keep pinned older releases (`< 0.8.29`) working
with `--model`, and reconcile pre-guard observer or pre-scrub `full`/`shard`
runners on same-version `--update-only`.

The macOS bundle sealer reads the release version from the repository Tauri
configuration and rejects mismatched app identity or version before modifying
packages. Archive and DMG verification use the same captured version. Its
subprocess helper wraps non-zero exits and timeouts in compatible subclasses
(`CommandFailedError`, `CommandTimedOutError`) that preserve the original cause
and append bounded decoded `stdout` and `stderr` diagnostics without exposing
environment variables, and mounted DMG and temporary-directory cleanup preserve
the original operation error while surfacing cleanup failures if `hdiutil detach`
or directory removal also fails. Read-only DMG verification retries only the
exact native image-recognition `EAGAIN` failure, with at most three production
attempts within one 180-second deadline. It rechecks the same nonempty regular
image before retries, retains prior diagnostics, and still requires mounted
bundle signature and executable-hash verification before replacing packages.
Other packaging commands remain single-attempt.

- The version is in `Cargo.toml:28`, `desktop/package.json:4`,
  `desktop/src-tauri/tauri.conf.json:4` and `desktop/src-tauri/Cargo.toml:3`
  (0.8.20 at 8949910b).
- List tags by date with `git for-each-ref --sort=-creatordate refs/tags`. An
  older pre-release tag sorts above v0.8.x under version sort.
- `CHANGELOG.md` is newest first. Its top 2026-12-02 entry records the
  published modern v0.8.32 release (live on all six production validators under
  `existing-recovered-chain-update-v1`), unchanged global `Latest` legacy
  bridge v0.7.15 (still pinning v0.8.29), and next unpublished legacy bridge
  candidate v0.7.16 (pinning published v0.8.32 with direct v0.7.15 upgrade
  acceptance and dual published canaries), while preserving the historical
  2026-12-01 v0.8.32, 2026-12-01 v0.8.31, 2026-11-30 v0.8.30, and 2026-08-31
  v0.8.0 release-preparation snapshots unchanged below it.
- `.github/workflows/release.yml` runs on a `v*.*.*` tag push or a manual
  dispatch (lines 8-12). The current procedures are
  `scripts/release/EXISTING-CHAIN-UPDATE.md` and `scripts/recovery/README.md`.
- The doc contract test pins the published modern release at 0.8.32 (published
  `2026-12-02T06:02:29Z`, release ID `465880401`, 30 non-`Latest` assets under
  `existing-recovered-chain-update-v1`, live on all six validators, matching
  workspace and desktop manifests and the exact published installer digest),
  the unchanged global `Latest` legacy bridge at 0.7.15 (release ID
  `463811451`, still pinning v0.8.29), the next unpublished legacy bridge
  candidate at 0.7.16 (matching `crates/arc-legacy-bridge/Cargo.toml` and
  `crates/arc-legacy-bridge/pins/active.json` pinning v0.8.32, plus direct
  v0.7.15 upgrade fixture/scenario and second published canary in
  `.github/workflows/legacy-bridge.yml`), and the historical fixed-unpublished
  tags v0.8.30 and v0.8.31. It fails if active docs or the current top
  changelog entry describe v0.8.26, v0.8.29, v0.8.30, or v0.8.31 as the live
  validator fleet, describe v0.8.29 as the newest published modern release or
  v0.8.32 as unpublished/undeployed, retain stale 2026-12-01 or earlier
  live-capacity counts, conflate v0.8.30 or v0.8.31 with a published release,
  attribute the v0.8.32 pin to published v0.7.15, conflate candidate v0.7.16
  with a qualified, published, or global `Latest` bridge, or treat publication
  as proof of live fleet adoption, complete six-range community coverage, or
  100 active operators; historical dated snapshots (including the 2026-12-01
  v0.8.32
  release-preparation entry, 2026-11-02 v0.8.16, and 2026-08-31 v0.8.0) remain
  preserved. The contract checks the current-status
  heading link, enforces headless `--worker-mode` (`auto`, `full`, `shard`),
  same-version `worker-policy.conf` reconciliation, and explicit
  `--worker-mode full` in the whole-job reward walkthrough, fails if current
  docs claim `--model` is always whole-model, and keeps hardware, pipeline,
  operator-count, and partial-shard reward boundaries intact. Each active
  install guide must state that this update profile refuses legacy v0.7
  migration; a separately qualified cutover release with authentic cutover and
  retirement evidence is required.
- JavaScript audit gates use `scripts/release/npm-audit-gate.py` and the
  dated `npm-audit-exceptions.json` policy; see the dependency audit policy in
  `scripts/release/EXISTING-CHAIN-UPDATE.md`. Every root advisory must match
  an unexpired exception or block at the caller's existing severity threshold.
  `scripts/release/audit-npm-lockfiles.sh` shares the identical five-lockfile
  release audit policy (`--level low --lock-only` for `dashboard`, `desktop`,
  `sdk`, and `sdk/typescript`; `--level low --omit-dev --lock-only` plus
  `--level high --lock-only` for `sdks/typescript`, with unchanged thresholds)
  across publication (`.github/workflows/release.yml` `release-quality`) and
  both early (`validate`) and final (`seal`) stages of
  `.github/workflows/release-signing-preflight.yml`.
- A PR can stay open after its change ships through an integration commit.
  Check the code at the tag, not the PR state.
- What changed since a tag: `git log --oneline v0.8.20..origin/main` and
  `git diff --stat v0.8.19 v0.8.20 -- <path>`.
- When a doc last changed: `git log -1 --format=%cs <ref> -- <doc>`.

## Docs status

| Status | Docs (last changed) |
|---|---|
| Current, checked against v0.8.20 | `AGENTS.md`, `CLAUDE.md`, `docs/HOW-SHARDING-WORKS.md` |
| Recent (Oct-Nov 2026), not re-checked line by line against v0.8.20 | `docs/LEGACY-BRIDGE.md` (2026-11-04), `docs/determinism-proof.md` (2026-11-02, a dated measurement record), `docs/self-hosted-runner.md` (2026-10-06), `scripts/release/EXISTING-CHAIN-UPDATE.md` (2026-11-14), `scripts/recovery/README.md` (2026-11-13) |
| Partly current: check details against the code | `README.md` (2026-11-02), `CHANGELOG.md` (2026-11-13), `INFERENCE_DETERMINISM.md` (2026-10-11), `desktop/README.md` (2026-11-13), `docs/twin-execution.md` (2026-11-04), `docs/GETTING_STARTED.md` (2026-11-04), `docs/HEADLESS_INSTALL.md` (2026-11-02), `docs/COMMUNITY-NODE-WALKTHROUGH.md` (2026-10-26), `docs/MACOS-PRETAG-COMMUNITY-CANARY.md` (2026-09-08), `agents/README.md` (2026-03-21) |
| Historical, not current guidance | `ARCHITECTURE.md`, `ALERTS.md`, `EVOLUTION-LOG.md`, `PLAN.md`, `docs/STATUS.md`, `docs/SESSION_HANDOFF.md`, `docs/SCALE_ARCHITECTURE.md`, `docs/DEMO-RUNBOOK.md`, `docs/VALIDATOR-FLEET-ROLLOUT.md`, `docs/PRODUCTION-RECOVERY-AUDIT-2026-08-26.md`, the dated investigations in `docs/`, `docs/TIER1_ONCHAIN_INFERENCE_PLAN.md`, `docs/TIER1_INFERENCE_UX.md` |

Any doc not listed, including the folders under `docs/`, has not been checked
against v0.8.20. Treat it as historical. Some historical docs still carry
sentences the doc contract test requires, so do not move or delete one
without updating `tests/release/documentation_contract_test.sh`.

Code comments were removed after 8949910b, and CI keeps them out. Citations
in this file that point at a comment, such as `integer_engine.rs:1-8`, are
read at that commit: `git show 8949910b:<path>`. Some of those comments were
stale, so check them against the code. Comments there that cite "CLAUDE.md
rule N" (for example `desktop/src-tauri/src/commands.rs:1698`) mean the
numbered rules in the
[CLAUDE.md snapshot at 8949910b](https://github.com/FerrumVir/arc-chain/blob/8949910bdfd079bdef18d6a41b62f6838acf60b7/CLAUDE.md).
The current `CLAUDE.md` tags each kept rule with its snapshot number. Clap
help text stays, and the `--shard-range` help example (`main.rs:468-470`) is
not on the six-range grid.

## Keeping this file current

- When you change a flag, default, invariant or CI command named here, edit
  the matching line in the same PR.
- When you re-check this file against a new commit, update the "Checked
  against" line and every line number that moved. Use `git grep -n` at that
  commit; do not estimate.
- When a historical doc is rewritten to match the code, move it to the
  current row and remove its banner.
- Keep this file under about 350 lines; put long explanations in `docs/`.
- After any doc edit, run `bash tests/release/documentation_contract_test.sh`.
  It pins exact sentences in several docs, including `CLAUDE.md`
  (`CLAUDE_GUIDE` in that test).
