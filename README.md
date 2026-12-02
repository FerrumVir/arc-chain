![Rust](https://img.shields.io/badge/Rust-220K%2B_LOC-orange)
![Tests](https://img.shields.io/badge/Rust_tests-2%2C100%2B_defined-brightgreen)
![License](https://img.shields.io/badge/license-BUSL--1.1-blue)
![Inference](https://img.shields.io/badge/inference-CPU_KAT--verified-purple)

# ARC Chain - Trustworthy AI

**A Rust Layer 1 testnet designed to make AI inference
reproducible, independently recomputed, and explicitly authorized before a
community reward can settle.**

ARC's protocol and product code are developed in this repository. Reviewed
upstream components vendored for reproducibility are identified under
`vendor/`; they are not represented as ARC-authored code.

## v0.8.32 release status and quickstart

**Published update:** v0.8.32 is the latest published modern release
(published `2026-12-02T06:02:29Z`, GitHub release ID `465880401`, author
`github-actions[bot]`, 30 immutable non-global `Latest` assets, explicit
release run `46809556914/1` with 27 required jobs succeeded and 1 expected
skipped draft-cleanup job, separate default tag-push run `46809525551` failed
closed as expected); it shipped under the
`existing-recovered-chain-update-v1` release profile (owner-signed
`SHA256SUMS` SHA-256
`86c109d975a96e29ac1e43cc0170eb504618914edd614483474e7fc602449c53`,
`SHA256SUMS.sig` SHA-256
`ecf4b5fd359ca69789e3e216b531ed2132e55be722b80b883016e446fbe824ff`, update
attestation SHA-256
`093daf086cd600ed5afedd909a9c4164980341718256cdd2862be10210e54d0b`, and
unchanged `install.sh` SHA-256
`dad2d2499dc707ee15bb578d6cad7ace68ba3fc9d56fe8ac7ef7a7e09d361e44`). It
enrolls eligible desktop
and headless installations without a saved compute opt-out by default, prepares
and verifies the pinned canonical model under bounded recovery and admission
checks, selects partial-shard worker mode when eligible, and guards model-free
observer launches with `--no-model-autodiscovery` and scrubbed inherited
environment variables. Explicit compute opt-outs, manual-stop state, explicit
`--worker-mode full`, and admission boundaries remain preserved; failed
automatic model preparation or shard admission stays observer without falling
back to whole-model execution. See the [headless guide](docs/HEADLESS_INSTALL.md)
for mode choices, `--observer-only` / `--enable-compute` controls, and upgrade steps.

**Release and deployment status (2026-12-02):** All six live production
validators upgraded and independently finalized on exact v0.8.32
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
`GHSA-c859-jr93-m5j4` moderate; separate default tag-push run `46745623678`
failed closed as expected) remain fixed and not published. GitHub's global
`Latest` remains legacy bridge v0.7.15 (release ID `463811451`, 7 assets,
published 30 Nov 2026), which still pins published v0.8.29
(`380d83ca34a433da9775ff427afc8311229a21d4`, historical
`desktop-update-existing-validators-v1` profile against an attested validator
baseline of v0.8.26 at publication). Next legacy bridge candidate v0.7.16 pins
published v0.8.32 in source and is not yet qualified, published, or global
`Latest`; both historical (v0.7.14) and direct (v0.7.15) native qualification,
signed handoff (`desktop_tag=v0.8.32`), non-`Latest` publication, and both
non-`Latest` published-asset canaries (`published-canary-linux` and
`published-canary-v0715-linux`) are required before promoting v0.7.16 to
`Latest`.

As observed on 2026-12-02 (05:48–05:49 UTC across all six validator
registries), live community inventory is 6 registered worker identities (4
eligible whole workers and 2 ready partial workers covering `[0,6)` and
`[6,12)`, with 4 ranges missing: `[12,17)`, `[17,22)`, `[22,27)`, `[27,32)`);
the independent physical operator count is unknown, and validators, fixtures,
simulations, CI runners, temporary VMs/downloads, native cohort records, and
historical 12-temporary-worker benchmarks are not operators.
Partial-worker readiness and submitted shard steps are not whole jobs or rewards.
Multi-worker partial-shard rewards remain disabled. Release qualification and publication
are not live fleet-adoption proof and do not establish installed-node uptake,
complete six-range community coverage, unbounded scaling, or 100 active
operators.

The v0.8.32 update profile refuses legacy v0.7 migration. A separately qualified cutover release with authentic cutover and retirement evidence is required.
The dated v0.8.16 observation below remains a historical record.

<!-- ARC_PUBLIC_TRUTH_BEGIN -->
> **Status (2026-11-02):** v0.8.16 was released on 2026-10-27. On 2026-10-31
> at 03:23 UTC, all six validators reported v0.8.16 and returned the same
> block hash and state root at height 14,743,000:
>
> - block hash `01b9bdd1218e88f814ec2a686114c5b589a62f99d0712265e868c7b9b7714f60`
> - state root `b4f83133e1f61fbfda06b943df33113942bf7c376c21bdfd2f6a644bd9ecc333`
>
> Community rewards are paid in testnet ARC, which has no monetary value. This
> is a dated record, not a live status probe. The
> [2026-08-31 source-freeze snapshot](#history-2026-08-31-source-freeze-snapshot)
> is superseded and kept under History. Older sections that describe the
> 2026-08-31 source freeze or a release candidate are historical where they
> differ from this status.

This README does not use the moving `latest` release as an install source. The
immutable v0.8.x release is intentionally not promoted to GitHub's global
`latest` channel while unsigned v0.7 updaters remain in the field. The
legacy updater is not a supported migration mechanism. The published v0.8.32 release uses
`existing-recovered-chain-update-v1` and refuses legacy migration; an exact tag does not
change that release profile. As of 2026-12-02, all six live validators run
published v0.8.32, GitHub's global `Latest` remains legacy bridge v0.7.15
(still pinning v0.8.29), and legacy bridge candidate v0.7.16 (pinning published
v0.8.32 in source) is not yet qualified, published, or global `Latest`.

The protected v0.8.0 tag has no published assets, and both immutable v0.8.30
and v0.8.31 tags remain fixed and not published. The latest published modern
release is v0.8.32. The
[exact v0.8.32 release](https://github.com/FerrumVir/arc-chain/releases/tag/v0.8.32)
carries the signed release assets, `SHA256SUMS`, and `SHA256SUMS.sig`, so an
SSH/EC2/VPS operator can run this quickstart (eligible hosts enroll in bounded
canonical model preparation and partial-shard admission by default; pass
`--observer-only` for a guarded model-free observer or `--worker-mode full --model ...`
for explicit whole-model execution):

```bash
curl -fsSLO --proto '=https' --proto-redir '=https' --tlsv1.2 https://raw.githubusercontent.com/FerrumVir/arc-chain/v0.8.32/install.sh
ARC_INSTALL_SHA256=dad2d2499dc707ee15bb578d6cad7ace68ba3fc9d56fe8ac7ef7a7e09d361e44
if command -v sha256sum >/dev/null 2>&1; then
  printf '%s  %s\n' "$ARC_INSTALL_SHA256" install.sh | sha256sum -c -
else
  printf '%s  %s\n' "$ARC_INSTALL_SHA256" install.sh | shasum -a 256 -c -
fi
bash install.sh --version 0.8.32
```

Expected `install.sh` SHA-256 for v0.8.32:
`dad2d2499dc707ee15bb578d6cad7ace68ba3fc9d56fe8ac7ef7a7e09d361e44`.

The unified release contract restores headless Linux amd64 and arm64, Intel
and Apple Silicon macOS, Windows CLI binaries, signed desktop-updater payloads,
normalized desktop installers, and one checksummed installer. Publication alone
never proves fleet deployment: the public fleet also requires the
[coordinated recovery/cutover gate](docs/VALIDATOR-FLEET-ROLLOUT.md).
Unsigned artifacts, updater signatures, the owner-signed checksum manifest,
draft publication, and read-only release verification cross separate
exact-ID/digest-bound jobs; protected key windows execute only reviewed direct
signing tools and never repository programs.

Use the [headless/server guide](docs/HEADLESS_INSTALL.md) for the complete
platform, update, permissions, and troubleshooting contract. After the seed
cutover is proven, the
[2–3 minute community-node walkthrough](docs/COMMUNITY-NODE-WALKTHROUGH.md)
demonstrates install, assignment, inference verification, a mined reward
receipt, earnings, and the matching explorer block without overstating any
missing evidence.
<!-- ARC_PUBLIC_TRUTH_END -->

📄 Paper: *On the Foundations of Trustworthy Artificial Intelligence*

## Community and help

- Discord: <https://discord.com/invite/arcreactorai>
- Telegram: <https://t.me/JoinTheARC>

**Get help:** ask in Discord or Telegram. To report a reproducible bug, open a
[GitHub issue](https://github.com/FerrumVir/arc-chain/issues) with your
operating system, your ARC version, and what you saw. Never post your 12-word
recovery phrase or a private key in a chat or an issue.

---

## The claim

Every AI response from a cloud provider is a claim you can't check. You don't know which model ran. You don't know whether the output was truncated, cached, routed, or silently modified. You trust the logo.

ARC's release candidate makes inference reproducible enough for validators to
recompute and compare a 32-byte commitment. The production CPU engine uses
integer arithmetic, and a hardcoded synthetic-model KAT now proves its I8/I16
whole-model and three-way-shard paths on ARM and x86. That test does **not** yet
cover GPU backends or a production 7B GGUF. The new community path rejects a
worker result unless the coordinator obtains a 2-of-3 authenticated quorum for
every range and token position; automatic slashing is not wired. The current
public seeds did not run this release candidate at the 2026-08-31 source
freeze.

The design goal is AI that can pass consensus. The current candidate proves a
bounded CPU path and fails closed when exact-model, recomputation, validator
authorization, or chain-readiness evidence is missing. It is not yet a claim of
trustless inference at arbitrary scale or on every hardware backend.

---

## Why this doesn't exist anywhere else

Five things, in one runtime. Every row is checkable, and the commands are in
[`docs/RECEIPTS.md`](docs/RECEIPTS.md).

| | Everywhere else | Here |
|---|---|---|
| **Verifying an AI answer** | Trust the API, or pay orders of magnitude more to prove it in zero-knowledge | Re-run it and compare one 32-byte hash — the cost of a single forward pass |
| **Same answer on different chips** | Floating-point execution can drift | Blocking CPU I8/I16 KAT on ARM and x86; GPU and full-GGUF vectors still required |
| **Inference verification before community reward** | Trust a worker or external oracle | Coordinator recomputes through authenticated 2-of-3 range quorums; mismatches are rejected, not auto-slashed |
| **Post-quantum signatures** | Common chains still center classical signatures | Current source includes ML-DSA-65 and Falcon-512 transaction verification; public-fleet deployment is not claimed |
| **Post-quantum verify inside a contract** | Common contract runtimes do not expose Falcon verification | Current source defines `falcon512_verify` precompile `0x08`; public-fleet deployment is not claimed |

**I don't know of another chain that has all five.** If you know one, open an
issue and I'll put it in this table myself.

And a result that surprised me: **the post-quantum signature verifies faster
than the classical one it replaces.** Falcon-512 at 20.9 µs against Ed25519's
30.1 µs, through the same code path the mempool uses. Everyone assumes
quantum-safe means slow and heavy. On Apple silicon it's the opposite.

```bash
cargo run --release -p arc-crypto --example pq_bench
```

### On the zero-knowledge side, to be straight with you

The Circle STARK prover here is **StarkWare's Stwo** — the best prover in the
world, and I use it on purpose. What's mine is the circuit built on top of it:
an AIR that proves a Llama-2-7B dense layer and actually *binds* the result.
A full 4096 × 4096 attention projection — 16.7 million multiply-accumulates,
a 2²⁴-row trace — proves as a single STARK in 30 seconds on a desktop.

The interesting part isn't that it proves. It's that it refuses:

```bash
cargo run --release --example soundness_check --features stwo-prover
```

Four forged outputs, all rejected. My first version of that circuit had four
constraints, two of which did nothing, and it would have signed off on a fake
answer. I found it, fixed it, and left the test in so nobody has to take my
word for it.

**Lagrange's DeepProve is ahead of me on zkML and it isn't close** — they prove
full LLM inference in production. I went the other direction: make the
computation reproducible so you don't need the expensive proof. Different
trade, not a better prover.

---

## Test it yourself

### Desktop GUI (requires a screen)

| Desktop build target | Normalized v0.8.32 asset |
|---|---|
| **macOS — Apple Silicon** (built/packaged on macOS 15) | [DMG](https://github.com/FerrumVir/arc-chain/releases/download/v0.8.32/arc-desktop-macos-arm64.dmg) |
| **macOS — Intel** (built/packaged on macOS 15 Intel) | [DMG](https://github.com/FerrumVir/arc-chain/releases/download/v0.8.32/arc-desktop-macos-x86_64.dmg) |
| **Windows — x86_64** (built/packaged on GitHub `windows-latest`) | [NSIS installer](https://github.com/FerrumVir/arc-chain/releases/download/v0.8.32/arc-desktop-windows-x86_64-setup.exe) · [MSI](https://github.com/FerrumVir/arc-chain/releases/download/v0.8.32/arc-desktop-windows-x86_64.msi) |
| **Linux desktop — x86_64** (built/packaged on Ubuntu 24.04) | [AppImage](https://github.com/FerrumVir/arc-chain/releases/download/v0.8.32/arc-desktop-linux-x86_64.AppImage) · [.deb](https://github.com/FerrumVir/arc-chain/releases/download/v0.8.32/arc-desktop-linux-x86_64.deb) · [.rpm](https://github.com/FerrumVir/arc-chain/releases/download/v0.8.32/arc-desktop-linux-x86_64.rpm) |

These stable names are generated by the unified v0.8.32 release pipeline, and
the links point at the published v0.8.32 release.
The macOS package metadata declares 11.0 as its minimum, but CI currently runs
the package only on macOS 15; no older-macOS or Windows-version runtime floor is
claimed until those exact versions receive a release-blocking test.
The GUI is not a server binary: it needs a
graphical session. An EC2/VPS/SSH-only machine should use the headless installer
below. Linux ARM64 is also headless-only.

The public v0.7.11 desktop could manually check, verify, and install a signed
update from Settings, but its saved automatic-update preference never started
a scheduler. v0.8 desktops check the signed manifest shortly after startup and
on a recurring schedule when **Check for app updates automatically** is on. In
v0.8.28, native ticks recover overdue startup, periodic, failed-check retry,
auto-install, and shutdown-reconciliation waits when webview timers suspend—including
manual shutdown reconciliation while automatic checks are disabled—and one
deadline wrapper prevents cancelled or replaced callbacks from running stale
checks. In v0.8.29, eligible existing installations without a saved compute
opt-out enroll automatically without the earlier upgrade opt-in dialog, share
one managed shutdown boundary across Quit, tray Quit, and window close without
a tray, scrub inherited `ARC_COMMUNITY_RPC_URLS` and `ARC_MODEL_URL`, and
require `--no-community --no-model-autodiscovery` on ordinary observer launches
while preserving explicit opt-outs and manual-stop state. Since
v0.8.14, **Install signed app updates automatically when idle** is also on by
default: ARC downloads a signed update in the background, installs it when no
jobs are running, and restarts. v0.8.14 turned it on once for desktops that
had it off; turn it off in Settings to confirm each install yourself, and that
choice is kept. On macOS, run ARC from the Applications folder: since v0.8.16,
ARC defers an update it can't apply where it runs (the mounted `.dmg`, the
folder it was downloaded to, or another drive) and asks you to drag ARC Node
into Applications. macOS, Windows, and Linux AppImage update in place. `.deb`
and `.rpm` remain owned by their package managers; the app reports the
available version but cannot invoke in-app replacement for those channels.

**📖 Desktop controls:** [Getting Started with ARC Node](docs/GETTING_STARTED.md)
— release gates, identity, inference evidence, faucet, mined reward receipts,
and FAQ.

---

### Headless / server node (no GUI or display required)

The v0.8.32 headless assets target Linux x86_64/amd64 and ARM64, macOS Apple
Silicon and Intel, and Windows x86_64. The installer supports Linux and macOS;
Windows Server operators download the two `.exe` assets and `SHA256SUMS`
manually from the exact v0.8.32 release. The Linux x86_64/amd64 artifact is
built on Ubuntu 22.04 and must boot with `DISPLAY` unset on Ubuntu 22.04,
24.04, and 26.04 before publication; the ARM64 artifact has the same GUI-free
runtime gate on Ubuntu 24.04 and 26.04. The macOS binaries boot on macOS 15
Apple-Silicon and Intel runners, and the Windows x86_64 binary boots on GitHub's
`windows-latest` runner; those gates do not establish older OS-version floors.

The following recovery command is intentionally pinned to the complete
`v0.8.32` release. The moving `latest` alias is never used by the initial
install command.

```bash
curl -fsSLO --proto '=https' --proto-redir '=https' --tlsv1.2 https://raw.githubusercontent.com/FerrumVir/arc-chain/v0.8.32/install.sh
ARC_INSTALL_SHA256=dad2d2499dc707ee15bb578d6cad7ace68ba3fc9d56fe8ac7ef7a7e09d361e44
if command -v sha256sum >/dev/null 2>&1; then
  printf '%s  %s\n' "$ARC_INSTALL_SHA256" install.sh | sha256sum -c -
else
  printf '%s  %s\n' "$ARC_INSTALL_SHA256" install.sh | shasum -a 256 -c -
fi
bash install.sh --version 0.8.32
```

Expected `install.sh` SHA-256:
`dad2d2499dc707ee15bb578d6cad7ace68ba3fc9d56fe8ac7ef7a7e09d361e44`.

The bootstrap installer comes from the owner-created protected source tag.
It resolves an exact immutable, non-draft release, requires GitHub to identify
the publisher as `github-actions[bot]`, and verifies the owner-signed
`SHA256SUMS.sig` before trusting checksums for `arc-node`, `arc-cli`, seeds,
genesis, or the retained updater. It refuses unsigned, mutable/prerelease,
missing, unknown-version, and downgrade paths. On Linux it installs a systemd
system service when run as root and a systemd user service otherwise; on macOS
it installs a LaunchAgent. It preserves a mode-`0600` private Ed25519 keyfile
across upgrades and never places secret identity material in the process
command line or environment. Managed stake-zero
nodes bind RPC to `127.0.0.1` only; `--port` changes the local port, not the
interface, so a permissive EC2 security group cannot expose RPC accidentally.
`--data-dir` must be an absolute, dedicated directory. The installer rejects
relative/traversal-shaped paths, symlinked paths, operating-system roots such
as `/etc`, `/usr`, and `/var`, and any data path that contains or overlaps the
managed program/identity tree before it runs `mkdir`, `chown`, or `chmod`.
Dedicated descendants such as `/var/lib/arc-chain/data`, `/srv/arc-data`, and
`$HOME/arc-chain-data` remain supported.

A fresh install atomically claims its dedicated install directory with an
ARC marker bound to that exact normalized path. Updates require the marker, so
the installer will not silently claim a pre-existing unmarked directory. The
only compatibility exception, for a release carrying authentic cutover and
retirement evidence, is an exact default `~/.arc` (or the system
default `/var/lib/arc-chain`) containing a fully recognized, correctly owned,
non-symlinked v0.7.x community-node layout beneath non-writable ancestors. It
is processed only while the install lock is held: the unsigned updater is
durably fenced first, the exact legacy inputs are archived and revalidated,
then a path/data/version/service-manager/supervisor/port/model-bound pending
marker is fsynced before any v0.8 replacement. Custom roots and
partial/lookalike layouts remain blocked. The bridge recognizes only the real
v0.7 Linux global units (`arc-node.service` plus the optional
`arc-updater.service`/`.timer` pair), macOS labels `com.arc.inference` and
`com.arc.updater`, an exact live `node.pid` command, or v0.7.7's exact single
no-root/no-sudo process that was historically started without a PID file. The
latter's owner and complete argv are verified and its untracked topology is
preserved for rollback. Ambiguous supervisors/processes, changed directives,
stale PIDs, symlinks, and unsafe `~/.arc` ancestors fail before reservation or
release download.
Every uninstall requires the final marker's contents, owner, permissions, and
path binding; a pending adoption marker is not an uninstall capability.
`--uninstall --purge` validates the final marker again immediately before
recursive deletion. It removes only the marked install root; a custom
`--data-dir` outside that root is deliberately preserved.

v0.8.16 writes `genesis.network-hash` into fresh persisted state and fails
closed when an existing WAL has no marker or its hash differs from the selected
genesis. Do not reuse a v0.7.11-or-earlier data directory. Back up an observer's
identity and old data for forensics, then select a fresh `--data-dir`; validators
require the approved canonical checkpoint migration. On a failed install or
update, the installer restores every managed binary, network file, runner,
config, identity file, and service unit. For an ordinary v0.8 transaction it
also restores the prior service/timer state. A legacy unsigned updater is never
re-enabled. After a durable v0.7 retirement intent exists, failure is
deliberately fail-stopped: v0.7 stays stopped and fenced, and v0.8 cannot start
without the matching offline-retirement receipt. Rollback never rewrites the
model or chain data; rollback is not a migration.
For the narrowly verified default v0.7.x layout, the installer automates this:
it retains `data/`, the model, and the exact identity, archives the old
version/seeds/genesis/identity under `legacy-v0.7-preserved/`, and configures
fresh v0.8 state at `data-v0.8/`. It also retains verified custom RPC/P2P
ports and the active model. On Linux, the historical root-owned global service
is replaced with root-owned managed units whose node and checksummed updater
both execute as the original community user; the old unsigned updater is
fenced before release resolution, its archived inputs are revalidated, and
the updater/timer are removed before the binary changes. The one-time bridge
uses sudo, while later scheduled updates run as that user and signal only the
owned node process. Before the retirement boundary, a failed bridge restores
the exact old binary and unit files while leaving the unsigned updater fenced.
After the create-only retirement intent, it never restarts v0.7. Purge stays
disabled while adoption is pending and becomes eligible only after the complete
v0.8 transaction commits.

The v0.8 `.arc-node.lock` is a same-generation single-writer guard, not a
v0.7-to-v0.8 migration fence. Released v0.7 binaries acquire neither the v0.8
data lock nor its sibling namespace lock. The first upgrade must therefore stop
the exact old node and updater and prove they are absent before any v0.8 node
starts. A timeout is not a v0.7 drain: released v0.7 exits directly from its
signal handler and has no admission-close/task-join barrier. The signed cutover
policy therefore closes legacy admission at the capture-derived canonical
height `H` (the highest strictly replayed captured descendant of the trusted
137145 anchor), classifies
unfinished legacy jobs as `expired_noncanonical_at_cutover`, and explicitly
sets `legacy_exit_clean_claimed=false`. The installer authenticates that policy,
the maintenance boundary, and the quorum recovery checkpoint; verifies all six
exact v3 validators at `H+1` or later and the old claim/submit ports
closed; writes a create-only retirement intent; sends TERM but never KILL; and
requires a matching offline-retirement receipt before v0.8 starts. The old
`data/` tree remains untouched for forensics, while canonical block-level
history continues from the signed checkpoint in fresh `data-v0.8/` state. The
presence of a new lock never makes mixed v0.7/v0.8 overlap safe.

Choose one setup after downloading and verifying the installer above.

Use custom ports and a dedicated data volume:

```bash
bash install.sh --version 0.8.32 \
  --port 19090 --p2p-port 19091 --data-dir /srv/arc-data
```

Install files without starting a service or scheduling updates:

```bash
bash install.sh --version 0.8.32 --no-service --no-auto-update
```

Keep the node explicitly in guarded observer-only mode (persists compute off and launches with `--no-model-autodiscovery`):

```bash
bash install.sh --version 0.8.32 --observer-only
```

Provide a verified model and let automatic mode choose the worker role:

```bash
bash install.sh --version 0.8.32 --model /absolute/path/to/model.gguf
```

Keep whole-model execution explicitly:

```bash
bash install.sh --version 0.8.32 --worker-mode full --model /absolute/path/to/model.gguf
```

Require partial-shard qualification before changing an existing service:

```bash
bash install.sh --version 0.8.32 --worker-mode shard --model /absolute/path/to/model.gguf
```

For an install that kept the scheduled updater, choose the command matching
its service scope.

Linux user service, macOS LaunchAgent, or unprivileged adopted `system-user` bridge:

```bash
"$HOME/.arc/bin/arc-installer" --update-only --install-dir "$HOME/.arc"
```

Linux system service:

```bash
sudo /var/lib/arc-chain/bin/arc-installer --update-only --install-dir /var/lib/arc-chain --system-service
```

Update mode intentionally resolves the newest immutable, non-draft release,
requires the complete bundle for the installed platform, verifies its signed
manifest, and refuses any downgrade; do not add `--version 0.8.32` when the goal
is to discover a later safe update. Same-version `--update-only` reconciles
missing or stale `worker-policy.conf`, retries pending canonical model
preparation, reconciles pre-guard observer or pre-scrub runners, and can
promote an `auto` whole-model fallback to `shard` when qualification now
passes; an already reconciled unchanged policy exits as a no-op (`Already up to
date`). Older scheduled installers first update the node and replace
`arc-installer` with the signed new installer, then reconcile launcher policy on
the next scheduled cycle. Installs created with `--no-service` or
`--no-auto-update` do not install `arc-installer` or a timer, so operators must
manually rerun a freshly verified `install.sh` instead of assuming
`arc-installer` exists.

Managed v0.8 macOS nodes receive a 4,420-second launchd `ExitTimeOut`, covering
their admission-close, task-join, and final WAL-fsync barrier. A later
v0.8-to-v0.8 update waits for that real quiescence barrier, and the signed
scheduled updater remains loaded while it may be running the transaction. The
one-time v0.7 bridge is different: it permanently fences the unsigned legacy
updater and treats TERM-only process death as retirement evidence, never as a
graceful-drain claim; the signed cutover and offline receipt govern whether
v0.8 may start.

Since v0.8.29 (including v0.8.32), omitting `--model` enrolls eligible hosts in compute by default:
the installer verifies a reusable pinned canonical model or prepares the pinned
download before replacing the service, then runs memory and six-layer
partial-shard admission. Failed automatic preparation or admission stays in
guarded observer mode (`--stake 0 --community-mode --no-model-autodiscovery`)
without falling back to whole-model execution, and later updater runs retry
pending preparation. Pass `--observer-only` to persist compute off (observer
installs enforce release `>= 0.8.29` and pass `--no-model-autodiscovery`), or
`--enable-compute` to reenable automatic preparation; `run-arc-node` scrubs
inherited `ARC_COMMUNITY_RPC_URLS` and `ARC_MODEL_URL` across all modes, and
stopped or disabled services retain their prior state. Stake-zero remains the
safe community posture, and rewards and work assignment are determined by the
network rather than guaranteed by the installer. See
[`docs/HEADLESS_INSTALL.md`](docs/HEADLESS_INSTALL.md) for service commands,
firewall notes, upgrade behavior, and Windows verification. The short operator
demo is [`docs/COMMUNITY-NODE-WALKTHROUGH.md`](docs/COMMUNITY-NODE-WALKTHROUGH.md).

With an explicit `--model` (kept separate from the automatically managed
model), `--worker-mode` defaults to `auto` and persists configured mode,
resolved mode, model path, policy revision, and the running installer SHA-256 in
`worker-policy.conf` (which rolls back atomically with the service). `auto`
qualifies pinned partial-shard mode (`--community-shard-worker`) only when the
host meets the nominal 16 GB RAM floor, has sufficient available memory
(crediting bounded reclaimable RSS only from a verified matching managed worker
service that the transaction will stop), and passes six-layer offline admission
via `arc-node community-shard-worker --check-only` against the pinned canonical
model and coordinator; not all machines are eligible. When `auto` does not
qualify, it retains `configured_worker_mode=auto`, falls back to whole-model
mode (`--full-integer-worker`), and reassesses on later updates. Explicit
`--worker-mode full` persists whole-model mode across updates for whole-job
execution and `0x25` reward eligibility without emitting validator `ShardInfo`;
do not replace `--full-integer-worker` with `--shard-range 0:32`, which would
announce an overlapping, normally NAT-unreachable validator shard and poison the
displayed coverage map. Explicit `--worker-mode shard` runs qualification before
stopping an existing service and fails closed without altering the running node
when admission fails. Partial-shard worker readiness and submitted layer steps
are separate from completed whole-model jobs and rewards: multi-worker
partial-shard rewards remain disabled, and partial sharding does not claim
faster per-node execution, complete six-range community coverage, or 100 online
operators.

**📖 Desktop walkthrough:** [Getting Started with ARC Node](docs/GETTING_STARTED.md).

---

### Command-line network demos

**Inspect a public inference response, its trace, and the evidence the selected
coordinator actually returns:**

```bash
ARC_COORDINATOR=http://127.0.0.1:9944 bash scripts/arc-demo.sh
```

Run this only against a controlled local or reviewed recovery-candidate
coordinator. Automatic public-fleet discovery is disabled in this script; it
was turned off during production recovery, when the public v2 seeds had mixed
versions and divergent state. The script inspects the selected
pipeline, dispatches a prompt, prints its trace, and asks for recomputation.

A word on that re-run, because it is the point of the demo. The coordinator
caches by (model, prompt, max_tokens), so simply POSTing the same prompt twice
is answered out of cache and proves nothing. The script sends
`force_recompute`: a supporting candidate reports `✓ DETERMINISTIC` after two
pipeline walks; a cache response is labeled `● SERVED FROM CACHE (hash match)`.

**Attempt to recompute a past public inference claim on your own machine:**

```bash
ARC_COORDINATOR=http://127.0.0.1:9944 bash scripts/arc-verify.sh --latest
```

The historical script sweeps seeds for an inference record, replays its prompt,
and compares reported commitments. Its `VERIFIED` label means only that those
reported hashes matched. A cache response is not recomputation, and the public
v2 model ID below does not bind the weight bytes, so this is not exact-artifact
proof.

In the read-only 2026-08-28 public-v2 snapshot, `model_hash` was still a BLAKE3 of the model's
shape label (`arc-32L-4096d-32h-32000v`), not of the weight bytes. It proves
the same declared shape, not the same tensors. v0.8.16 (protocol v3), which
all six validators reported running on 2026-10-31, instead streams the
complete `--model` artifact through BLAKE3 and uses that exact byte commitment
for shard routing, worker eligibility, caches, attestations, and verification.

---

## The improvements that made this real

The core thesis - "inference that passes consensus" - only works if the
arithmetic is perfectly reproducible. The list below separates mechanisms from
their evidence; it is not a claim that every item was deployed on the
version-skewed public fleet observed at the 2026-08-31 source freeze:

1. **Integer transformer path.** The candidate's production CPU I8/I16 path
   uses fixed-point kernels for its covered transformer operations. The
   blocking KAT is the evidence boundary; it does not establish that every
   optional backend or production model is float-free.

2. **Cross-architecture CPU KAT.** A committed synthetic model now produces the
   same reviewed token, logits, KV-cache, hidden-state, and output hashes on
   Apple arm64 and x86_64. The blocking workflow covers Linux, Windows, Apple
   Silicon, and Intel macOS. This is not yet a GPU or full-Llama-2-7B proof; see
   [`INFERENCE_DETERMINISM.md`](INFERENCE_DETERMINISM.md).

3. **Constant-size commitment comparison.** Comparing two BLAKE3 commitments is
   constant size, but obtaining independent evidence still requires another
   forward pass. A matching hash is useful only when the verifier really
   recomputed the exact artifact and input.

4. **Sharded inference with transit integrity.** The historical public layout
   splits 32 layers into six ranges with three replicas each. Each request binds
   the received hidden-state bytes to a BLAKE3 digest, which detects accidental
   or in-transit modification. A malicious shard can hash its own wrong output;
   authenticated independent recomputation—not the transit hash—is what rejects
   a bad result in the candidate.

5. **Pipelined prefill across shards.** Prompt prefill runs one task per shard joined by channels, so the node holding layers 6–12 works on position *p* while the node holding 0–6 is already on *p+1*. The per-token decode loop that follows is necessarily sequential — each token depends on the previous token's logits — so a long prompt pipelines well and a long generation does not.

6. **Latency-aware replica selection.** Each layer range has 3 replicas; the coordinator keeps a rolling EWMA of per-hop latency and dispatches to the fastest. Because the engine is deterministic, the output is identical whichever replica answers, so this is a free speed knob. (Racing the top-K in parallel rather than picking one is designed but not shipped - see the roadmap.)

7. **Deterministic result cache, content-addressed.** Integer-only means identical inputs produce identical outputs, so results are addressable by (model, prompt, length) and a repeat serves in microseconds. Worth being precise about what that does and does not show: a cache hit is not evidence that the pipeline recomputed. `force_recompute` exists to get a real second walk.

8. **Legacy VRF committee metadata.** The source can select and record a
   deterministic committee for the older inference gas lane, but that path
   does not collect votes or auto-slash. Treat a `committee` field as metadata,
   not verification. Community reward `0x25` uses a separate strict active-set
   authorization contract. The v3 candidate collects independent approvals
   from the explicit HTTPS validator origins and requires five of six. The
   checked-in recovered genesis binds the rotated six-validator set and block
   137146 activation boundary; issuance still fails closed until the
   coordinated rollout is live and the independent runtime switch is enabled.

9. **Post-quantum signature code paths.** Falcon-512 and ML-DSA exist alongside
   Ed25519, BLS12-381, and secp256k1 in the current source tree. This is not a
   claim that the divergent public fleet runs one coordinated release of them.

10. **DashMap lock-inversion repair in `index_account_tx`.** The source no
    longer holds one shard write lock while acquiring another. That removes one
   identified deadlock; it is not evidence that the forked public fleet
   observed at the 2026-08-31 source freeze was healthy.

---

## Measured performance

> **Scope note (2026-11-02):** The GPU bit-identity, speed, throughput and
> node-count figures in this section and in the papers under `papers/` are
> historical lab and testnet results, not current claims. The current proven
> scope covers CPUs only: the known-answer tests on ARM and x86 in
> [`INFERENCE_DETERMINISM.md`](INFERENCE_DETERMINISM.md), and a run in which
> one 7-billion-parameter model gave the same answer, bit for bit, on the
> Linux, Windows, Intel Mac and Apple Silicon CPUs tested
> ([`docs/determinism-proof.md`](docs/determinism-proof.md)).

The values below are historical lab or public-path observations, not the
v0.8.16 release gate and not an earnings promise. Re-run the linked harness on
the exact commit, model artifact, backend, and hardware before quoting one.
The blocking candidate evidence currently covers CPU ARM/x86 KATs; it does not
validate GPU determinism. The 7B model result above was measured in a separate
workflow run and is not a blocking gate.

**Read this row first, because it is the one people get wrong.** There are two
very different latency stories here and the millisecond numbers below are the
*local single-node* one.

| Where | Latency | What it is |
|---|---|---|
| **One node, whole model in memory, M2 Ultra** | **76–139 ms/token** | the numbers in the table below |
| **Sharded across 6 public v2 seeds (historical snapshot)** | **~2–10 s/token** | dated observation; not current recovery-candidate evidence |

In that historical public-v2 snapshot, a 16-token response took roughly **1–3
minutes**, not milliseconds. Those measurements do not establish current fleet
health or candidate performance and should not be used as a live demo promise.

All numbers below on Apple M2 Ultra (24 cores, 64 GB) unless noted, single node.

| Metric | Value | Conditions |
|---|---|---|
| Historical integer GPU path | 76 ms/token | single-node lab measurement; outside current determinism gate |
| Historical integer CPU path | 139 ms/token | single-node lab measurement; rerun required on candidate |
| Standard float (Candle Q4) | 175 ms/token | Not deterministic |
| Single-node peak TPS | 183,000 | CPU verify + sequential exec |
| Multi-node sustained TPS | 33,230 | 2 validators, real QUIC, real DAG |
| Peak TPS | 350,000 | 1-second burst window |
| Commit rate | 100% | 500 K / 500 K transactions |
| State lookups | 22.3 M/sec | DashMap baseline |
| GPU Ed25519 verify | 379,000 / sec | Metal compute shader (13.68× CPU) |
| Ed25519 signing | 82,800 / sec | Single-core |
| DAG finality | ~24 ms | 2-round commit rule |

The historical lab run measured the integer path faster than its float control.
That result is workload- and backend-specific and does not establish universal
GPU speed or cross-GPU bit identity.

---

## How the sharding works

```
                  Llama-2-7B - 32 transformer layers, 6 seed nodes,
                    3× replication per layer range

  token id  →  [0,6)  →  [6,12)  →  [12,17)  →  [17,22)  →  [22,27)  →  [27,32)  →  token id
                EMBED                                                      LM HEAD

  range           replicas (any one answers, failover to the next)
  ─────           ────────────────────────────────────────────────
  [0,6)           AMS · LAX · NYC
  [6,12)          LHR · NRT · SGP
  [12,17)         NYC · LAX · LHR
  [17,22)         NYC · AMS · NRT
  [22,27)         LAX · NRT · SGP
  [27,32)         AMS · LHR · SGP

  NYC 149.28.32.76   LAX 140.82.16.112   AMS 136.244.109.1
  LHR 104.238.171.11 NRT 202.182.107.41  SGP 149.28.153.31
```

Each `→` is a validator-only HTTPS `POST /inference/forward_shard` to the next
shard. The public gateway denies that route unless the source is one of the six
sealed validator IPs. Each shard verifies the previous shard's BLAKE3 hash
before computing. The last shard runs `final_norm + LM head + argmax` and
returns the next token id. The coordinator collects tokens until `max_tokens`
or EOS.

Coordinators batch the whole prompt into one round-trip per shard (`"prefill":"batch"`) and pick the lowest-latency replica for each range. Racing several replicas at once and taking the first to finish is designed but not shipped.

Each node holds exactly 16 of the 32 layers, and every layer has exactly three
validator replicas. Once the locked rollout has installed and verified the v3
gateways, verify the post-cutover map through the reviewed HTTPS origin, for
example `curl https://104.238.171.11/shards`.

Neither half of that is true of the live fleet before the cutover, and the
pre-cutover reality is the inverse: measured 2026-09-03, all six legacy
coordinators refuse TCP 443 (connection refused, no gateway installed) and all
six still serve raw `http://IP:9090` publicly. Treat any `:9090` response as
pre-cutover legacy diagnostics from the superseded validator identities, never
as v3 evidence, and do not rely on `:9090` being closed until the rollout has
installed the gateways and closed it.

---

## Architecture

```
Users / AI Agents
       │
       ▼
┌─ arc-net ────────────────────────────────────────────────┐
│  QUIC transport (quinn 0.11), TLS 1.3, shred propagation, │
│  XOR FEC, TX gossip, peer exchange (PEX)                  │
└──────────────────────┬───────────────────────────────────┘
                       ▼
┌─ arc-consensus ──────────────────────────────────────┐
│  DAG block proposals (Mysticeti-inspired),            │
│  stake-weighted 2-round finality, VRF proposer select │
└──────────────────────┬───────────────────────────────┘
                       ▼
┌─ arc-node ───────────────────────────────────────────┐
│  Block production, HTTP/JSON RPC + ETH JSON-RPC,       │
│  sharded inference coordinator, consensus manager     │
└──────┬────────────────────────┬──────────────────────┘
       ▼                        ▼
┌─ arc-state ──────────┐ ┌─ arc-vm ──────────────────┐
│  DashMap + JMT        │ │  Wasmer 6.0 WASM runtime   │
│  GPU-resident cache   │ │  revm 19 EVM interpreter    │
│  BlockSTM parallel    │ │  Gas metering, precompiles  │
│  WAL persistence      │ └─────────────────────────────┘
└───────────────────────┘
       │
┌─ arc-inference ──────────────┐ ┌─ arc-olm ────────────────┐
│  Pure-integer INT8/INT16     │ │  On-chain LM runtime,     │
│  transformer engine,         │ │  INT16 deterministic      │
│  committee selection,        │ │  inference                │
│  distributed dispatch        │ └───────────────────────────┘
└──────────────────────────────┘
       │
┌─ arc-gpu ──────────────────┐
│  Metal/WGSL Ed25519 batch   │
│  GPU state cache (wgpu)     │
│  Unified memory             │
└─────────────────────────────┘
```

---

## Codebase

The current checkout contains more than 220,000 physical lines of checked-in,
non-vendored Rust across ARC's crates, agents, relayer, faucet, desktop backend,
and integration tests: 17 ARC packages, plus one narrowly
vendored `wasmer-derive` workspace member that is excluded from that line count.
More than 2,100 Rust test functions are defined in the same non-vendored tree. These
are source-tree counts, not test-pass claims; the commands below are the release
evidence. Run the complete release gate from the repository root:

```bash
./scripts/ci_check.sh             # full release/security/integration/UI suite
./scripts/ci_check.sh --quick     # shorter edit loop
```

The full command covers release and installer contracts, a releasable-worktree
secret scan, ShellCheck, workflow syntax, rustfmt, Clippy, every workspace
target, unit/integration/doc tests, multi-node scenarios, dashboard/explorer
contracts (including reproducible compiled dashboard CSS), deterministic
desktop TypeScript/Playwright/Tauri tests, and a clean build plus packed-install
smoke of the supported TypeScript SDK. CI scans the
exact checked-out commit. Node.js 24 LTS (see `.node-version`) is required locally.
Failures retain complete logs under `target/ci-check/`.
The local shell harness targets macOS/Linux POSIX hosts; Windows-specific SDK,
desktop, and packaging behavior is enforced by the blocking Windows CI legs.

| Crate | What it does |
|---|---|
| `arc-types` | transaction types, blocks, accounts, governance, staking, bridge, inference certificates/rewards |
| `arc-state` | state DB, Jellyfish Merkle Tree, WAL, parallel execution, GPU-resident cache |
| `arc-crypto` | Ed25519, secp256k1, BLS12-381, BLAKE3, Falcon-512, ML-DSA, VRF, Stwo STARK prover |
| `arc-olm` | on-chain language-model runtime and deterministic INT16 inference |
| `arc-vm` | Wasmer WASM + revm EVM, gas metering, precompiles, inference oracle |
| `arc-node` | block production, RPC, community work coordination, sharded inference |
| `arc-inference` | pure-integer engine, model loading, committee selection, distributed dispatch |
| `arc-consensus` | DAG consensus, 2-round finality, slashing, VRF, epoch transitions |
| `arc-gpu` | Metal/WGSL verification and GPU memory support |
| `arc-net` | QUIC transport, shred propagation, FEC, gossip, peer exchange |
| `arc-mempool` | queueing and deduplication; encrypted submission is not enabled in v0.8 |
| `arc-cli`, `arc-channel`, `arc-bench`, `arc-relayer`, `arc-agents` | CLI, payment channels, benchmarks, bridge, example agents |

The tree also contains Python and TypeScript SDKs, Solidity contracts, the
desktop app, dashboard, and a dependency-free static block explorer.

---

## What existed in the 2026-08-31 source-freeze candidate

This table describes the source-freeze tree. At that cutoff, the public testnet
was still on v0.7.2/v0.7.9. These rows can be described as deployed together
only when the coordinated rollout evidence proves it.

| | |
|---|---|
| DAG consensus, 2-round commit | implemented in source; v3 trusted-set cutover not performed |
| Self-heal daemon | scripts and service units exist; does not repair a forked trust root |
| Deterministic CPU I8/I16 inference | ✅ hardcoded ARM/x86 KAT; GPU/full-GGUF unverified |
| Sharded inference, 3× range replication, transit BLAKE3 | candidate endpoints implemented; not deployed to the public fleet at the source freeze |
| Authenticated range recomputation | candidate requires 2-of-3 for every range/token; not deployed at the source freeze |
| Latency-aware replica selection per layer range | ✅ rolling EWMA |
| Auto-shard node onboarding | ✅ `--auto-shard` flag |
| Inference computation certificate | legacy/history-only tx `0x16`; v3 rejects standalone submission and embeds/reverifies the worker certificate inside payable `0x25` |
| Community reward settlement | tx `0x25`, five-of-six active-validator identity + stake approvals; implemented and receipt-gated; recovered genesis activates at block 137146, but the candidate was not deployed at the source freeze |
| EVM (Solidity) + WASM (Rust / C / Go) both | ✅ revm 19, Wasmer 6.0 |
| 5 signature algorithms incl. 2 post-quantum | ✅ Ed25519 · Falcon-512 · BLS · ML-DSA · secp256k1 |
| BLS threshold encrypted mempool (MEV protection) | not shipped: v0.8 explicitly leaves the proposer-local, non-replicated prototype disabled |
| Zero-fee agent settlements | ✅ `Settle` (0x06) · `RegisterAgent` (0x07) |
| Wallet and dashboard UIs | public diagnostics exist; corrected candidate UI was not deployed at the source freeze |

### Built but not doing its job at the source freeze

Listed separately because the code existed and the endpoint answered, but the
thing you would assume from the name was not happening at the review cutoff:

| | |
|---|---|
| Validator slashing (equivocation, liveness) | implemented in `arc-consensus`; no slash has been triggered on the live net |
| VRF committee re-execution | committee is selected and recorded; votes are never collected |
| Legacy inference claims in historical blocks | host-dependent on the forked fleet; v3 rejects new standalone `0x16`, and a historical mined `0x16` pays nothing |
| Exact model identity | public v2 `model_hash` is shape-derived; v0.8.16 (protocol v3) commits to every byte of the source model artifact |

### Roadmap — designed, not shipped

Previous versions of this README listed these as live. They are not; the
endpoints return 404 on the current binary.

| | |
|---|---|
| Content-addressed model chunks (no GGUF download) | `/chunks/get/{hash}` — planned |
| Heterogeneous hardware scheduler, race-top-K | `/inference/plan` — planned |
| Peer-to-peer weight distribution | planned |
| Replicated chain across the seeds (one shared state) | v3 repair candidate built; public cutover blocked on validator key rotation and an approved genesis/checkpoint |
| Block explorer | source-pinned static candidate built; not publicly deployed at the source freeze; support requires live rollout evidence and an exact published URL |

---

## Block-level history and explorer continuity

Recovery does not call the six divergent v2 databases one chain, discard their
evidence, or restart height at zero. Before production mutation, the rollout
contract fences the six controlled writers and content-indexes every retained
source. An independently preserved reference snapshot/WAL pair must reproduce
the approved block and state root at height H. Each divergent source is kept
and labelled canonical, non-canonical, or unclassified; it is never silently
merged into balances or transaction history.

The selected checkpoint imports the canonical blocks `0..H` into every v3
validator. The recovery boundary is exactly `H+1`, whose parent hash must equal
the signed block H hash; the rollout then proves the same advancing
height/hash/state-root commitment on all six validators, including after
one-at-a-time restarts. That is a block-level continuation, not a reset or a
claim that every old fork became canonical.

The dashboard and explorer consume configuration generated from that sealed
rollout. They do not label anything canonical until the exact H/H+1 boundary,
network identity, and all six replica identities verify live. The explorer's
automatic timeline serves retained history through H and the v3 continuation
from H+1; explicit alternate-source views keep their provenance and are never
promoted into canonical search results. The checked-in public configuration is
still maintenance-only, so no public explorer URL is supported yet.

### Freeze, archive, and late-fork safety

The cutover is a sealed transaction, not a rolling best-effort upgrade. Before
any new validator key is installed, all six legacy writers are fenced and two
independent quarantine samples—at least 120 seconds apart—must agree per host
that its writer, listeners, and persisted head stayed stable. Fleet-wide head
equality is deliberately not required: the six divergent lineages are the
incident evidence being preserved. Each source is content-indexed and assigned
an explicit canonical, non-canonical-fork, or unclassified disposition.

The local archive, its inventory, the maintenance boundary, the public-height
cutoff, and the separately downloaded Google Drive completion evidence are
hash-bound into the finalized rollout. Drive is transport and redundant
storage, not a WORM trust anchor; the cryptographic manifests are what make a
replacement or partial upload detectable. The new fleet remains offline until
those archive roots and the checkpoint boundary verify together.

Recovery also seals a declared legacy-source set and the exact monitoring tool.
After cutover, every gateway publishes a short-lived maintenance-interlock
status. The dashboard and explorer require fresh healthy status from all six;
a missing, stale, or tripped replica pauses canonical, inference, balance, and
earnings claims. If any official or declared legacy source coherently serves a
block above the pre-maintenance cutoff, the monitor creates a persistent
incident and returns to maintenance. It does not auto-clear the incident or
silently make that late fork canonical; disposition remains an offline,
operator-authorized recovery action.

Rotated validator keys use a separate one-shot delivery boundary. The retained
passphrase-encrypted vault is validated without extracting members, rewrapped
to an operator-supplied CMS certificate, and restored only against the exact
protected-main commit and protected pre-tag Linux artifacts. Installation is
create-only over strict pinned SSH and requires authenticated offline-stop
evidence v2 for all six legacy writers, so a successful archive alone cannot
authorize private-key delivery.

---

## Network endpoints

The production-v3 candidate configuration uses these six explicit, literal-IPv4
TLS origins. P2P addresses are separate and are never converted into RPC URLs
at runtime. The locked rollout stages SHA-pinned Caddy 2.11.4 and requests a
publicly trusted IP-address certificate from Let's Encrypt's production ACME
service with the `shortlived` profile and HTTP-01 challenge. This removes the
shared `nip.io`/`sslip.io` wildcard-DNS dependency; certificate issuance and
renewal still fail closed on the public ACME and port-80 reachability checks.
These candidate origins are not evidence that the v3 cutover is complete: use
them only after the locked rollout has installed and verified every gateway.

| Node | Location | v3 HTTPS RPC origin |
|---|---|---|
| NYC | New York | `https://149.28.32.76` |
| LAX | Los Angeles | `https://140.82.16.112` |
| AMS | Amsterdam | `https://136.244.109.1` |
| LHR | London | `https://104.238.171.11` |
| NRT | Tokyo | `https://202.182.107.41` |
| SGP | Singapore | `https://149.28.153.31` |

Raw public `http://IP:9090` origins are legacy diagnostics, not supported v3
client or validator configuration. Non-loopback production RPC must use HTTPS.

The sealed protocol-v3 gateway exposes only the following exact public API.
Unknown paths and methods return 404/405; a handler existing in source does not
make it public.

Public GET paths carried verbatim in the sealed rollout manifest:

<!-- ARC_PUBLIC_GET_BEGIN -->
`/health`
`/info`
`/network/info`
`/stats`
`/validators`
`/block/latest`
`/blocks`
`/inference/readiness`
`/inference/attestations`
`/economics/rewards`
`/faucet/status`
`/community/reward_policy`
`/workers/scoreboard`
`/shards`
`/models`
`/models/shards`
<!-- ARC_PUBLIC_GET_END -->

`/community/list` remains an internal wire-compatibility handler, but it is not
exposed by the protocol-v3 public gateway because its GET implementation prunes
stale in-memory registrations. Dashboards, walkthroughs, health checks, and
recovery probes use the read-only `/workers/scoreboard` endpoint and query
`/community/reward_policy` separately for issuance readiness.

The gateway also admits these strictly shaped public GET routes:

<!-- ARC_PUBLIC_PARAMETERIZED_GET_BEGIN -->
`/block/{height}`
`/block/{height}/txs`
`/tx/{hash}`
`/tx/{hash}/full`
`/account/{address}`
`/account/{address}/txs`
`/worker/earnings/{address}`
`/community/reward_receipt/{tx_hash}`
`/community/reward_job/{job_id}`
<!-- ARC_PUBLIC_PARAMETERIZED_GET_END -->

Public POST paths carried verbatim in the sealed rollout manifest:

<!-- ARC_PUBLIC_POST_BEGIN -->
`/inference/run`
`/inference/run_consensus`
`/community/register`
`/community/heartbeat`
`/community/claim_work`
`/community/submit_work`
`/tx/submit`
`/tx/submit_signed`
`/tx/submit_batch`
`/faucet/claim`
<!-- ARC_PUBLIC_POST_END -->

Clients may probe the mutation-free `/inference/readiness` contract at multiple
origins, but one inference click selects one origin and sends at most one POST.
Every timeout, reset, HTTP error, or malformed response after that POST is an
ambiguous possibly-settled outcome and is never replayed on another route.
`/inference/run*` has a 4,000-second upstream timeout, worker submission has a
2,700-second timeout, and the validator-only approval path has a 1,500-second
timeout. The faucet POST is only a submission; only a successful mined receipt confirms the 1 ARC credit.

`/internal/community/reward/approve`, `/shards/announce`,
`/inference/forward_shard`, and `/inference/cleanup_shard` are restricted to the
six sealed validator IPs and have no browser CORS policy. The source handlers
`/inference/run_sharded`, `/inference/results`,
`/community/reward_approval/{job_id}`, and `/eth` are intentionally not routed
by the public v3 gateway. Legacy/demo documents describing those paths are not
the production API contract. `/tx/submit` is the public flat transfer contract
and `/tx/submit_batch` is its batch form, used across the supported SDKs. The
batch contract has a hard 64-item maximum and shares the atomic 10 tx/s
per-sender admission policy with the single and generic signed routes. The node
rejects every request item that omits either the transaction signature or its
public key; publishing these routes does not restore unsigned transaction
submission.

`/worker/earnings/{address}` returns only confirmed mined `0x25` receipt rows.
The v0.8 production rollout forces archive mode on all six selectable public
validators, disables receipt/transaction/WAL pruning in that mode, requires
`archive_mode=true` from every earnings response, and restarts every validator
after the two rollout receipts are mined before re-proving both rows. Once that
cutover passes, this is complete gross reward history since the v3 recovery
boundary across every later recovery epoch—not a wallet's net balance after
transfers or spending. The exact `history_domain` field makes that all-v3
scope machine-checkable. Historical receipt rows retain their own
`recovery_epoch`, `validator_set_id`, and `transaction_domain`; the matching
top-level fields describe the current issuance/readiness context and need not
equal older rows. The desktop
keeps a valid zero separate from an unavailable or malformed RPC response and
never turns a failed read into “0 ARC.” Projection is null with an explicit
reason unless policy, confirmed history, treasury, and remaining consensus
budget all permit one. These durability claims are still candidate behavior
until the protected production cutover completes.

The public v2 seeds had two known API bugs: `/models` double-counts
replicated layer coverage, and `/worker/earnings/{addr}` reports display
arithmetic rather than mined income. v0.8.16 (protocol v3) fixes both: coverage is a
range union, while earnings count only successful retained
`CommunityInferenceReward` receipts. A submitted reward, raw `0x16`
attestation, failed receipt, or faucet POST never increments confirmed ARC.
Forward projections are available only from an explicit active reward policy,
confirmed receipt history, a treasury that can fund another full reward, and
remaining consensus block/epoch/worker/coordinator budget; otherwise the value is null and the API returns the reason. The v0.8 reward is a protocol-capped
testnet promotional compute subsidy, not customer demand or revenue. Five-of-six
recomputation proves output agreement, not that a customer paid for the job.
All six validators reported v0.8.16 on 2026-10-31.

See `docs/HOW-SHARDING-WORKS.md` for the wire protocol.

---

## History: 2026-08-31 source-freeze snapshot

**Superseded.** This section is the dated record from the 2026-08-31 source
freeze, kept for history. It was written before v0.8.16 was released on
2026-10-27 and no longer describes the network. For the current status, see
[v0.8.32 release status and quickstart](#v0832-release-status-and-quickstart).

> **Source-freeze snapshot (2026-08-31; tag-stable):** At this commit's review
> cutoff, v0.8.0 / protocol v3 was not published or deployed, and GitHub
> `latest` was still the desktop-only v0.7.11 bundle. This is a historical
> pre-tag statement, not a live status probe. An immutable v0.8.0 tag keeps
> this source-freeze record; determine current release and fleet status only
> from the exact release evidence and signed rollout receipts described below.
> The default branch may receive a reviewed post-rollout status update.

### Community support answer sheet

| Community question | Evidence-backed answer at the 2026-08-31 source freeze |
|---|---|
| Can an SSH-only EC2/VPS install ARC? | Not from public v0.7.11. The complete v0.8.0 release restores real headless `arc-node` assets for Linux amd64 and arm64; the GUI packages are not server binaries. |
| Are Intel and Apple Silicon Macs supported? | The v0.8.0 contract builds separate Intel and Apple Silicon CLI and desktop assets. Treat those links as installable only when the exact immutable release exposes the complete signed asset set. |
| Does automatic update work? | The first v0.7-to-v0.8 transition is manual and exact-tag pinned; the unsigned legacy updater is not allowed to perform that migration. Public v0.7.11 saved the desktop preference but never scheduled checks. The v0.8.0 source-freeze candidate adds signed desktop checks after startup and every 24 hours, plus a transactional daily headless updater. Desktop updates still require confirmation; `.deb` and `.rpm` remain package-manager owned. |
| When are the seeds upgraded? | At the source freeze they had not been upgraded, and there is no honest calendar promise in this repository. Publishing v0.8.0 alone does not update them. Current deployment requires signed rollout receipts proving one coordinated, archive-bound checkpoint cutover and agreement by all six above the greatest block height users saw before maintenance. |
| Can a stake-zero worker earn the configured 2.5 testnet ARC? | Stake zero is eligible, but registration and raw inference tx `0x16` pay nothing. Exact-model assignment, independent verification, five-of-six reward authorization, activation, treasury limits, and a successful mined `0x25` receipt are all required. At the source freeze, that payment path was not live on the public v2 fleet. |
| What should a worker run? | A router needs no model or GPU. The current full-worker target is Llama-2-7B Q4_K_M (about 4 GB on disk). The release has no validated minimum-RAM claim yet: prove a complete model load and inference with OS/chain headroom on the target host. GPU is optional and hardware never guarantees work. |
| Where are earnings and the block explorer? | At the source freeze, the corrected dashboard and source-pinned explorer were candidates rather than supported public services. They fail closed to maintenance mode unless live checkpoint, replica, inference, and receipt gates pass; projections fail closed to null when evidence is insufficient. |

### Public fleet snapshot

**Read-only public-fleet snapshot, 2026-08-31 around 13:19 CDT.** These are
observations, not a standing uptime promise:

| Seed | Version | State height | Peers | DAG round |
|---|---:|---:|---:|---:|
| NYC | 0.7.2 | 138,244 | 8 | 9,841,293 |
| LAX | 0.7.9 | 129,637 | 8 | 9,841,293 |
| AMS | 0.7.9 | 89,633 | 8 | 9,841,293 |
| LHR | 0.7.9 | 51,422 | 8 | 9,841,292 |
| NRT | 0.7.9 | 96,770 | 8 | 9,841,292 |
| SGP | 0.7.9 | 97,591 | 8 | 9,841,292 |

At common height 50,000, all six reachable seeds returned **six different
block hashes and six different state roots**. The dashboard independently
repeated the comparison at the highest common height, 51,422, with the same
6/6 divergence. Nearly matching DAG rounds in the newer snapshot do not repair
that block/state disagreement. Therefore the public fleet is not one replicated chain.
Stop reward issuance, pin one source for diagnosis, and choose an approved
canonical recovery state before any rollout. An advancing DAG round or
`status: ok` does not override this result.

The same snapshot found community `total_work_completed: 0` across the worker
list. No public inference job, validator-authorized `0x25` reward, or mined
community payment was demonstrated. A raw `InferenceAttestation` (`0x16`) is a
computation claim and pays nothing.

Version skew is real too: NYC runs v0.7.2, the other five run v0.7.9, and
**nothing on the network runs v0.7.11** — that version exists only as a desktop
bundle. See [`ALERTS.md`](ALERTS.md) for the dated 2026-08-17 alert record;
re-probe the fleet rather than treating it as current status.

The concise evidence record is
[`docs/PRODUCTION-RECOVERY-AUDIT-2026-08-26.md`](docs/PRODUCTION-RECOVERY-AUDIT-2026-08-26.md).

There is also a trust-root incident: legacy production validator seed material
was published in repository history. Those six identities must be replaced;
deleting the strings from the current tree does not make them safe. The v3
candidate requires mode-`0600` Ed25519 keyfiles and a complete public-address
genesis, and intentionally refuses staked production startup until operators
approve a new genesis/checkpoint and coordinated quorum cutover. Rewards remain
off during that migration.

---

## ARC Token

ARC's Ethereum ERC-20 contract is `0x672fdba7055bddfa8fd6bd45b1455ce5eb97f499`.

Fixed supply: 1.03 B. No inflation. No burns.

When mainnet launches, ERC-20 holders migrate to native ARC via a bridge contract. On testnet, use the faucet.

---

## Disclaimer

ARC Chain is in active development. This is a testnet. Do not use real funds. Software is provided as-is, no warranty.

---

## License

BUSL-1.1. Source-available under that license; becomes Apache 2.0 on
2030-03-25.

**Free forever:**
- Any project under $10 M revenue - full production rights, no approval
- Anything built on ARC Chain at any scale (contracts, tokens, agents, L2s, rollups)
- Validators, inference providers, observers
- Research, education, personal projects, forks, experiments

**Commercial license ($50 K/yr) for $10 M+ revenue orgs that want to:**
- Fork this codebase to launch a competing L1
- Extract consensus / inference / crypto for a competing network
- Repackage the code as their own chain

ARC-specific work is offered under this repository's terms; reviewed third-party
code retains its documented provenance and licenses. Commercial licensing:
tj@arc.ai.
