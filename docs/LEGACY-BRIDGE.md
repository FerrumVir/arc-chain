# Legacy v0.7 bridge

## Candidate v0.7.16 (unpublished; pins v0.8.32)

The next legacy bridge candidate in source is v0.7.16
(`crates/arc-legacy-bridge/Cargo.toml` = `0.7.16`,
`crates/arc-legacy-bridge/pins/active.json` pinning published v0.8.32).
Candidate v0.7.16 is **not yet qualified, published, or GitHub's global
`Latest`**. GitHub's global `Latest` remains published v0.7.15 (release ID
`463811451`, 7 assets, published 30 Nov 2026), which still pins published
v0.8.29 (`380d83ca34a433da9775ff427afc8311229a21d4`).

Candidate v0.7.16 pins the published, immutable, owner-signed v0.8.32 modern
node release (`72d09e128bda379d91c75d6d70980eba13d34bab`, GitHub release ID
`465880401`, published `2026-12-02T06:02:29Z`, 30 immutable non-global `Latest`
assets, `existing-recovered-chain-update-v1`, `SHA256SUMS` SHA-256
`86c109d975a96e29ac1e43cc0170eb504618914edd614483474e7fc602449c53`,
`SHA256SUMS.sig` SHA-256
`ecf4b5fd359ca69789e3e216b531ed2132e55be722b80b883016e446fbe824ff`, Linux
x86_64 `arc-node` SHA-256
`0ffef56354abc2dcdb4bfe0dda8c27a95a9d7d6488f8fca78faf603c169340a3`), its
checked-in signed manifest fixtures under
`crates/arc-legacy-bridge/fixtures/v0.8.32/SHA256SUMS{,.sig}`, and the
Singapore `shard_worker` pins.

In addition to preserving historical v0.7.14/v0.8.13 acceptance
(`tests/legacy-bridge/previous-release.json`, headless scenario
`previous-bridge`, and published canary `published-canary-linux`) and
historical signed v0.8.29 unit-test fixtures
(`crates/arc-legacy-bridge/fixtures/v0.8.29/SHA256SUMS{,.sig}` and
`HISTORICAL_V0829_*` tests in `crates/arc-legacy-bridge/src/pins.rs`),
candidate v0.7.16 adds direct v0.7.15 upgrade coverage:

- Checked-in authentic fixture `tests/legacy-bridge/previous-release-v0715.json`
  (`schema`: `arc.legacy-bridge.previous-release.v2`, `bridge_tag`: `v0.7.15`,
  `node_tag`: `v0.8.29`, `node_commit`:
  `380d83ca34a433da9775ff427afc8311229a21d4`) and scenario script
  `tests/legacy-bridge/headless-v0715-upgrade-scenario.sh`.
- Headless matrix scenario `previous-bridge-v0715` in
  `tests/legacy-bridge/headless-v07-acceptance.sh` and
  `.github/workflows/legacy-bridge.yml`
  (`scenario: [fresh, previous-bridge, previous-bridge-v0715]`), proving direct
  upgrade, rollback, and recovery from published v0.7.15 (v0.8.29) to the
  candidate (v0.8.32) through the unmodified v0.7 daily updater.
- A second read-only non-`Latest` published-asset canary job
  `published-canary-v0715-linux` in `.github/workflows/legacy-bridge.yml`
  alongside historical `published-canary-linux` (`previous-bridge`).

None of v0.7.16's release gates have passed yet. Before promoting v0.7.16 to
global `Latest`, all of the following must pass on the candidate commit and its
exact non-`Latest` published release:

1. Full native qualification in `.github/workflows/legacy-bridge.yml` (unit
   tests, harness/scripts checks, Linux/Windows/opt-in macOS desktop
   acceptance, and all three headless scenarios: `fresh`, historical
   `previous-bridge` from v0.7.14, and direct `previous-bridge-v0715` from
   v0.7.15).
2. Signed-asset handoff (`legacy-bridge-release-assets.yml`) with
   `desktop_tag=v0.8.32` and `"eligible_for_latest": true`.
3. Initial non-`Latest` publication of `v0.7.16`.
4. Passing **both** non-`Latest` published-asset canaries
   (`published-canary-linux` from v0.7.14 and `published-canary-v0715-linux`
   from v0.7.15) against the exact published Linux launcher without rebuilding
   it.

Modern v0.8.32 remains non-`Latest` (`existing-recovered-chain-update-v1`
refuses legacy v0.7 migration in `install.sh`). Qualification runners are not
independent operators, and bridge publication never establishes installed-node
uptake, complete six-range community coverage, or 100 active operators.

## Published v0.7.15

Published v0.7.15 (GitHub release ID `463811451`, 7 assets) remains GitHub's
global `Latest` until candidate v0.7.16 completes native qualification,
non-`Latest` publication, and both published-asset canaries. The published
v0.7.15 bridge pins the immutable, owner-signed
v0.8.29 node release at `380d83ca34a433da9775ff427afc8311229a21d4` and its
matching desktop manifest. For v0.7.15, `crates/arc-legacy-bridge/pins/active.json`
was regenerated from the published v0.8.29 assets with
`pin-release.py --tag v0.8.29 --write`; the authentic published v0.8.29
`SHA256SUMS` and `SHA256SUMS.sig` unit-test fixtures remain preserved under
`crates/arc-legacy-bridge/fixtures/v0.8.29/` (`HISTORICAL_V0829_*` tests),
while checked-in `pins/active.json` now targets unpublished candidate v0.7.16
(v0.8.32) above.
[v0.7.15](https://github.com/FerrumVir/arc-chain/releases/tag/v0.7.15)
was published from merge `0f99b4651cb0a1d02245ee53eb83b59db9afc997` and promoted
to global Latest on 30 Nov 2026. Its source tree matches the qualified
`f98d81142afdb043e8bdcea1daa02aad8ff2e374` candidate exactly.
[Native acceptance](https://github.com/FerrumVir/arc-chain/actions/runs/46483144826),
the [signed handoff](https://github.com/FerrumVir/arc-chain/actions/runs/46483148204),
and the [published-asset canary](https://github.com/FerrumVir/arc-chain/actions/runs/46490743797)
passed before promotion (those qualification links apply to published v0.7.15
only and do not qualify candidate v0.7.16). The canary consumed the published Linux launcher
without rebuilding it, and its saved compute opt-in reached production-model
readiness in 27.027 seconds against the existing 30-second updater deadline.
The Linux launcher SHA-256 is
`7e266bae6c9ded964280eaf6424afe64103b2af3d4de7b551c5b1e48bef6c536`.
Latest metadata and public launcher and manifest downloads were checked after
promotion. Publication is not evidence of adoption. No historical installation estimate
establishes how many independent operator machines are currently online.

This update reaches a legacy headless installation when its existing daily
updater next runs. It preserves an existing bridge's identity, data and saved
compute choice. An absent compute choice enrolls eligible headless and desktop
installations automatically; an explicit saved opt-out keeps observer mode.
Enrolled installations reuse or download the pinned model while the observer
serves health, then drain it before activating partial inference. Model
preparation retains bounded retries, disk and memory admission, exact
artifact verification, and cancellation. Transient preparation failures
(`EX_TEMPFAIL` / `EX_UNAVAILABLE`) retry in three-attempt short bursts (5 s,
15 s) followed by a bounded 20-minute cancellable cooldown without restarting
the healthy observer, rechecking enrollment and memory/mode admission at every
retry boundary and never overlapping preparation children. Stop/cancellation,
explicit opt-outs, and unsupported memory suppress further preparation while
preserving observer behavior with no lowered floor; terminal configuration,
integrity, protocol, and unknown failures (including fresh digest mismatch,
fresh oversize, or non-transient HTTP 4xx fetch refusals such as fresh HTTP 416
returning `EX_CONFIG`) fail closed in observer mode without indefinite retries.
Resumed or pre-existing partial digest mismatches discard the partial and remain
`EX_UNAVAILABLE`, and narrow transient post-download verification/rename I/O
errors (`Interrupted`, `WouldBlock`, and Windows sharing/lock violations 32/33)
retry while keeping a verified partial reusable and map exhaustion to
`EX_UNAVAILABLE`. Symlinked model paths are rejected
before compute activation for every role. The launcher defaults to
`--worker-mode auto`: when the compiled pins include `shard_worker` (derived
from the pinned release's `install.sh` via `pin-release.py --write`) and the
host passes fresh memory qualification (nominal 16 GB floor, 6 GiB available,
4 GiB OS reserve, half-visible cap, clamped on Linux by effective cgroup v1/v2
limits including ancestors and on Windows by physical, commit, virtual and hard
working-set limits only when `IsProcessInJob` positively reports the process is
not in a Job Object; any direct or nested Windows Job Object membership or
failed query fails closed before spawning preflight because
`QueryInformationJobObject(NULL, ...)` only inspects the immediate job rather
than ancestor limits or aggregate job headroom) and a bounded 10-second
unverified header-admission check (`community-shard-worker
--check-header-only`, supervised in a Unix process group or suspended-spawn
kill-on-close Windows Job Object, requiring exact outer fields with
`mode="header-admission-only"`, `artifact_verified=false`, and at least 6
admitted layers) plus a post-preflight memory recheck, it starts the node with
`--community-shard-worker` (rewards disabled). Unresolved child-process,
Windows Job Object, or pipe-reader teardown failures during memory probing or
header-admission preflight propagate as typed fatal cleanup errors and refuse
node launch in both `auto` and explicit `shard` modes rather than falling back,
while verified-cleanup timeouts, output-cap overflows, probe unavailability,
and admission failures keep automatic activation in observer mode for retry.
Automatic activation never falls back to whole-model compute. The launched `arc-node` still
performs mandatory full-file BLAKE3 model verification after binding early
`/health` and before worker registration or weight preparation, while
`install.sh` keeps its full `--check-only` check unchanged. Unsupported
platforms fail closed before probing or spawning. Released v0.7 had no Windows
headless installer. Eligible Windows desktop installations can activate partial
inference after an authenticated clean observer shutdown; unresolved recovery
keeps the observer fence. The pinned `v0.8.29` node release
supports bounded `community-shard-worker --check-header-only` qualification
and `--no-model-autodiscovery` on observer launches.
Operators can persist an
explicit override in `compute-worker-mode` (`--legacy-bridge-worker-mode
auto|shard|full` or `--legacy-bridge-compute on --worker-mode ...`) without
mutating `BridgeState`'s v0.7.14 schema or saved compute consent: `full`
bypasses preflight, and `shard` fails closed on failed qualification. A v0.7
desktop reaches a new app only through its existing local Settings update check
against GitHub's global Latest `latest.json`. Because v0.8.29 remains
non-Latest, v0.7 Settings checks discover it through the qualified v0.7.15
bridge's `latest.json` on global Latest. The target desktop's automatic activation, update and recovery
paths select partial inference on eligible installations without another
compute question, while preserving explicit saved opt-outs.

The v0.7.15 publication required the legacy workflow's Linux
and Windows unit and desktop acceptance jobs, the opt-in macOS desktop leg, both
headless scenarios, and the signed-asset handoff with `desktop_tag=v0.8.29`
(push runs derive `desktop_tag` from `pins/active.json`, while any explicit
`desktop_tag` or `latest.json` version mismatch fails closed before
fetch/build/signature checks and again at handoff assembly). The
`previous-bridge` headless scenario first runs the immutable v0.7.14 launcher
and its real v0.8.13 node, then uses the unmodified daily updater to consume the
candidate and move to the pinned v0.8.29 node release. It verifies
retention of the private-key bytes, public identity, context and data paths,
saved compute opt-out, genesis binding and persisted WAL prefix. It then reopens
the upgraded data with v0.8.13 and verifies that the real updater recovers again.
Desktop acceptance also exercises that rollback after killing the child in
the same way as the old app. Fresh headless acceptance verifies default-enrolled
shard promotion and completed startup before checking identity and state. The
previous-bridge scenario additionally downloads the pinned model on an isolated
remote runner and qualifies a saved compute opt-in against the unmodified
updater's 30-second health deadline. Passing on the
runner does not establish startup time on slower operator hardware. These isolated CI
machines are not operators and cannot count toward deployed shard coverage.

The bridge also prevents a second-generation bridge from being kept or
restored as the original pre-bridge node. Rollback requires genuine earlier
node version output; an already preserved original stays untouched.

v0.7.15 was published non-Latest first; its exact handoff digests and published
canary were verified before promotion to Latest. Its tag also triggered the
separate modern release workflow, which refused publication because no
`workflow_dispatch` with a positive `cutover_handoff_artifact_id` was supplied;
all build and publication jobs in that run were skipped. The qualified legacy
handoff and canary remain the bridge's publication path. Never mark v0.8.29 Latest
or treat its update attestation as authorization to migrate old chain state
through `install.sh`. The bridge uses its existing separate preserved-data
path; it does not supply missing cutover or validator-retirement evidence.

The published-asset canary is a separate dispatch mode of
`legacy-bridge.yml`: set `published_bridge_tag` to the non-Latest bridge tag
and `expected_linux_sha256` to the qualified handoff digest, using that
exact tag as the workflow ref. It verifies immutable release metadata, the
checked-out tag and pins, every bridge checksum, the owner-signed node
manifest and the launcher's exact bridge and embedded node versions. For
v0.7.15 it ran the `previous-bridge` headless acceptance (`published-canary-linux`);
for candidate v0.7.16 onward the same dispatch runs **both**
`published-canary-linux` (`previous-bridge` from v0.7.14) and
`published-canary-v0715-linux` (`previous-bridge-v0715` from v0.7.15) against
the downloaded Linux x86_64 launcher, with all six production IPs blocked and
no source rebuild. The read-only jobs keep their evidence separately and
cannot promote Latest. These canaries qualify the published Linux launcher;
source-build desktop acceptance remains required for the other platforms.

The remaining sections document the published v0.7.14 rollout and its older
pins. Their release commands are historical, not instructions to republish
an immutable release. The qualification links above apply to published v0.7.15
only and do not qualify candidate v0.7.16.

## Published v0.7.14 design and historical rollout

Legacy ARC v0.7.x installs update only from GitHub's
global "Latest" release, and v0.8 releases are deliberately never "Latest".
Until the first bridge release, "Latest" was the desktop-only v0.7.11, so these
installs were stranded: the headless ones failed their daily update with a 404,
and v0.7.10/v0.7.11 desktops could not even start their node.

The legacy bridge is a series of v0.7.x releases built for exactly those
updaters. v0.7.12 carried the launchers only and pinned arc-node v0.8.11;
v0.7.13 pinned arc-node v0.8.12 and also carried the v0.8.12 desktop
`latest.json`. v0.7.14 pins arc-node v0.8.13 and carries the v0.8.13 desktop
`latest.json`, which fixes the desktop's start deadlock after an unclean node
exit (#202). Once the owner marks a bridge release "Latest", every v0.7
install moves itself onto the current network. Each install runs the pinned,
signature-verified v0.8 node at stake 0, in a fresh data directory, with
compute off until its owner opts in. The v0.7 data stays where it is,
unchanged.

Nothing here publishes anything. Publication is a separate owner action, in
stages, described in [Rollout](#rollout).

Why it matters: these returning machines are the start of the community
test lab and verifier fleet that ARC's verified-inference plan relies on.
Once their owners consent, they hold the pinned model, take community jobs,
and re-check answers through the twin execution in PR #139. Proof Kit
fingerprint reports can be added later through the same consent. The bridge
holds four rules: a fresh data directory, stake 0, compute off until
consent, and no publication without TJ's go.

## What released v0.7 updaters actually do

All citations are to tag `v0.7.11` unless marked otherwise.

| Updater | When it runs | What it fetches | Verification | What it runs afterwards |
|---|---|---|---|---|
| Desktop app update (Tauri) | Only when the user clicks Settings > Check for updates, then Install (`desktop/src/screens/Settings.tsx:22-52`). `config.autoUpdate` is stored but never acted on. | `releases/latest/download/latest.json` (`desktop/src-tauri/tauri.conf.json:58-66`) and the bundle URL it names | minisign signature of the bundle, key `9A970CAACE56473B` (same key in every desktop from v0.5.4 through v0.7.11 and in v0.8.10) | Replaces the app (`.app.tar.gz`, NSIS `-setup.exe`, AppImage) and relaunches |
| Desktop node binary (`ensure_binary`) | **Automatically, before every node start and restart** (`desktop/src-tauri/src/commands.rs:110`, `:140`), in every desktop from v0.6.0 on | `releases/latest/download/arc-node-{macos-arm64,macos-x86_64,windows-x86_64.exe,linux-x86_64}` whenever `~/.arc/bin/arc-node --version`'s second token differs from the app version (`commands.rs:974-1075`, `:1097-1128`) | None | Spawns it with `--rpc 127.0.0.1:<p> --p2p-port <q> --data-dir ~/.arc`, the wallet's recovery phrase as its identity seed argument, and `--eth-rpc-port 0 --seeds-file … --genesis … [--community-mode] [--model …]`. It never passes `--stake` (`desktop/src-tauri/src/node_manager.rs:126-211`) |
| Headless daily updater (`arc-auto-update.sh`, written by `scripts/install-community-node.sh:218-283`) | Daily at 04:17 local: launchd `StartCalendarInterval` (`:362-366`) or the systemd timer, which has `Persistent=true` (`:436-446`) | `api.github.com/repos/FerrumVir/arc-chain/releases/latest`, `tag_name` taken with `grep -m1 '"tag_name"' \| sed` that requires a bare `vX.Y.Z` (`:237-239`), then `releases/download/v<X.Y.Z>/arc-node-{macos-arm64,macos-x86_64,linux-x86_64,linux-aarch64}` (`:247`) | None. Any tag different from `version.txt` is installed (`:241-245`) | Copies the old binary to `arc-node.prev`, moves the new one into `bin/arc-node`, writes `version.txt`, restarts the service (`:249-261`), then rolls back if neither `localhost:9944/health` nor `:9090/health` answers within 30 s (`:262-281`). The service runs `--rpc 0.0.0.0:9944 --p2p-port 9945 --seeds-file … --genesis …`, the installer's seed as the identity seed argument, and `--stake 0 --min-stake 0 --eth-rpc-port 0 --data-dir ~/.arc/data [--model …] --community-mode` (`:306-341`, `:389-421`) |
| Older daemon (`scripts/auto-update.sh`) | Every 600 s while someone keeps it running (`:20`) | Same `releases/latest` parse; `releases/download/v<ver>/arc-node-<platform>` (`:73-101`) when the version is newer (`:180`) | None | Kills the matching `arc-node` process and restarts the new binary with the same arguments (`:103-157`) |

What a "Latest" release must therefore contain:

- a tag and release name of exactly `vX.Y.Z` (the headless `sed` parse);
- `arc-node-macos-arm64`, `arc-node-macos-x86_64`, `arc-node-linux-x86_64`,
  `arc-node-linux-aarch64` and `arc-node-windows-x86_64.exe`, all executables
  that are safe to start with the v0.7 command lines above;
- `latest.json` whose `version` is newer than the app and whose four platform
  bundles carry minisign signatures by key `9A970CAACE56473B`.

Three facts make "just mark v0.8 Latest" unsafe:

1. v0.8.10 ships assets under the same names as v0.7 (`arc-node-macos-arm64`
   and so on) plus a `latest.json` signed with the same key. Marking it Latest
   would hot-swap a raw v0.8 binary into every v0.7 supervisor, which then
   starts it with the v0.7 arguments and the v0.7 data directory. v0.8.10
   refuses a seed-derived identity outside its insecure development mode
   (`crates/arc-node/src/main.rs:5908` at `v0.8.10`). So those nodes would
   crash-loop and roll back daily rather than join anything.
2. The v0.7 desktop never passes `--stake`, and v0.7.11's default stake was
   5,000,000 (`crates/arc-node/src/main.rs:29-31`). v0.7 desktops therefore
   ran as staked validators. Nothing about their old invocation may carry
   over.
3. `release.yml:1616` and `:1987-1993` keep every v0.8 release
   `make_latest=false` on purpose. Every v0.8 consumer ignores "Latest": the
   desktop's `updater_channel.rs` selects the newest immutable bot-published
   release of v0.8.0 or later, and `install.sh` resolves exact tags.

### Why the existing legacy path does not help these installs

`install.sh` can adopt a recognized v0.7 layout (`docs/HEADLESS_INSTALL.md`,
"one narrow bridge for the affected community"), but only when an operator
runs it by hand, with sudo on Linux. It also needs a `cutover-v1` release that
carries the signed cutover boundary, checkpoint descriptor and policy assets.
No published release carries them. Every update-profile release (v0.8.6 and
later) deliberately refuses legacy migration (`install.sh:3127`). The
post-release acceptance proves that refusal with real v0.7.7 bytes
(`.github/workflows/post-release-acceptance.yml:356-600`; PRs #128 and #131).
An unattended v0.7 updater can only swap one executable, so it can never run
that path.

## Design

### The release

| Asset | What it is |
|---|---|
| `arc-node-linux-x86_64`, `arc-node-linux-aarch64` | The launcher (`crates/arc-legacy-bridge`), statically linked (musl) |
| `arc-node-macos-arm64`, `arc-node-macos-x86_64` | The launcher for macOS |
| `arc-node-windows-x86_64.exe` | The launcher for Windows (desktop only; v0.7 had no Windows headless installer) |
| `latest.json` | A byte-for-byte copy of a qualified v0.8 desktop release's `latest.json`. Its URLs and signatures point at that exact immutable v0.8 release. |
| `SHA256SUMS` | Digests of the above, for people. v0.7 updaters verify nothing. |

The tag is `v0.7.14`:

- every v0.8 consumer ignores releases below 0.8.0, so the bridge can be
  "Latest" without entering the v0.8 channel;
- the headless `sed` needs a bare `vX.Y.Z`;
- the old daemon needs a version above the v0.7.7 binaries it runs.

The version is set in `crates/arc-legacy-bridge/Cargo.toml` and
`pins/active.json`, and every test reads it from there. `v0.7.12` was the
first bridge release (2026-10-08): launchers only, pinning arc-node v0.8.11.
A release is immutable, so each new pin ships as the next v0.7.x number, which
every v0.7 updater treats as an update.

### The launcher

Released v0.7 supervisors keep starting `bin/arc-node` with their v0.7 command
line. The launcher sits in that slot permanently and on every start:

1. **Recognizes the invocation** (`src/argv.rs`). It accepts exactly the v0.7
   desktop and headless command lines above. Anything else exits 64 without
   touching the machine. An explicit `--stake` other than 0 is a validator
   and exits 78. The v0.7 identity seed argument is consumed and dropped, never
   stored, logged, transformed or forwarded.
2. **Resolves the layout** (`src/layout.rs`). The launcher must be
   `<ARC dir>/bin/arc-node`. A headless data directory must be
   `<ARC dir>/data`. A desktop data directory is `~/.arc` (or `.arc` relative
   to the app on Windows builds without `HOME`). The bridge owns only
   `<ARC dir>/legacy-bridge/`, created 0700 and refused if it is a link or
   writable by others.
3. **Refuses to run beside v0.7.** On Linux and macOS it refuses (exit 75,
   retried by the supervisor) while any v0.7 `arc-node` with
   a seed argument still runs on that data directory.
4. **Archives in place** (`src/archive.rs`). It records a stat-only manifest
   (path, type, size, mtime; links recorded, never followed) of the v0.7 data
   directory as `v0.7-data-archive-0001.json`. It writes a new generation only
   if the tree has changed, for example after a rollback ran v0.7 again. The
   bridge never opens a v0.7 file for writing, renaming or deletion.
5. **Fetches and verifies the pinned release** (`src/release.rs`,
   `src/sshsig.rs`, `src/manifest.rs`, `src/fetch.rs`). It downloads
   `SHA256SUMS` and `SHA256SUMS.sig` first and requires their pinned digests.
   It verifies the SSHSIG with the release key, principal `arc-release` and
   namespace `arc-release-manifest-v1`, as `install.sh:3055` does. It checks
   the four header lines (schema, repository, tag, commit) and that the
   signed digest of every used asset equals the compiled-in pin. Only then
   does it download this platform's `arc-node` and `arc-cli`, `genesis.toml`
   and `testnet-seeds.txt`, resumably, size-capped, with SHA-256 checked
   before an atomic rename. A cached file that no longer matches is deleted
   and fetched again, never executed.
6. **Probes** that both binaries run here and report the pinned version.
   Otherwise it exits 78, which, for example, catches a C library that is too
   old for the v0.8 Linux build.
7. **Creates a fresh identity** with the pinned `arc-cli keygen`, which
   writes the keyfile owner-only (mode 0600, or a protected DACL on Windows).
   It does not reuse the v0.7 identity: a v0.7 headless seed is
   `community-<hostname>-<8 hex>` (`install-community-node.sh:209-214`), about
   32 bits of secret, so that key could be brute-forced from its public
   address. The upgraded desktop app restores its BIP-39 identity itself.
8. **Decides compute** (`src/consent.rs`). Compute is always off under a v0.7
   desktop, because the upgraded app asks the question. A headless node
   computes only with an operator-recorded `yes` and a recorded,
   SHA-256-verified model. Released v0.7 has no opt-in signal to inherit:
   every v0.7 community installer hard-coded `--community-mode`, and `--model`
   named a file, not a choice about the new network. A pin whose node build
   would publish the computer's hostname (`main.rs:8749-8826` at `v0.8.10`,
   fixed by PR #134) runs with `--no-community` and no compute. The pinned
   v0.8.13 carries that fix (as do v0.8.11 and v0.8.12), so its nodes register
   under a privacy-safe public name.
9. **Starts the node exactly as `install.sh:4578-4595` would.**
   - **Network and stake:** `--rpc 127.0.0.1:<v0.7 port> --p2p-port <v0.7 port>`
     with the release's seeds and genesis, and `--stake 0 --min-stake 0
     --eth-rpc-port 0`.
   - **Fresh state:** `--data-dir <ARC dir>/legacy-bridge/nodes/<kind>-<id>/data`
     and the fresh keyfile.
   - **Community:** `--community-mode` with the six HTTPS origins, or
     `--no-community`.
   - **Worker flags:** `--model <verified> --full-integer-worker` only with
     consent.
   - **Model auto-discovery:** a stake-0 v0.8 node without `--model` loads any
     canonical GGUF it finds (`main.rs:4725` and `:6670` at `v0.8.10`). So the
     node runs with a private working directory and `HOME`, and the bridge
     refuses (exit 78) while `/opt/arc/llama2-7b.gguf` or
     `/var/lib/arc/llama2-7b.gguf` exists and compute is off.
   - **Process handling:** on Linux and macOS the launcher `exec`s the node,
     so the supervisor's PID, signals and stdio are the node's. On Windows the
     node runs in a kill-on-close job object, so the v0.7 desktop's "stop"
     still stops it.

A stake-0 v0.8.13 node never joins consensus
(`chain_participation_allowed`, `main.rs:5942` at `v0.8.13`). Its `/health`
reports `chain_participation_enabled: false` and `/node/info` reports
`stake: 0`. The acceptance asserts both.

### Desktop path

1. **Interim observer.** On its next node start, a v0.7 desktop downloads the
   launcher through `ensure_binary`. The node then runs as a stake-0 v0.8
   observer with compute off. The app's Logs screen shows "Your ARC node is
   upgrading to the new network" and the next step.
2. **App update.** Settings > Check for updates > Install installs the
   desktop release named by the bridge's `latest.json`.
3. **First launch of the new app.** It fences the v0.7 WAL (existing v0.8
   behavior) and asks once: **"Your ARC node is upgrading to the new network.
   Keep contributing compute?"** with **Yes, keep contributing** and **Not
   now** (`desktop/src/components/LegacyUpgradeDialog.tsx`,
   `desktop/src-tauri/src/legacy_upgrade.rs`). Until the user answers, the
   node auto-starts as an observer without a model, even if v0.7 ran it as a
   worker. The answer goes through `set_compute_contribution`, the same path
   as the Settings switch from PR #138. Yes downloads and verifies the model
   if needed and promotes the node; Not now keeps it an observer.

   An install counts as coming from v0.7 when any of these holds, so the
   question is never skipped for one:

   - the WAL fence moved v0.7 chain data on this launch (the node ran);
   - the bridge recorded running under the v0.7 app
     (`~/.arc/legacy-bridge/nodes/desktop-*/bridge-state.json`);
   - the stored `dataDir` is still `"~/.arc"`, which every v0.6.0..v0.7.11
     desktop wrote and no v0.8 build writes (the node never ran, because
     the v0.7.10/v0.7.11 updater returned 404);
   - an undismissed migration notice fenced the `~/.arc` root on an earlier
     launch (the first v0.8 build to open it had no question);
   - the `~/.arc` root still holds a v0.7 WAL (`state.wal` or `dag-wal`
     without a valid `genesis.network-hash`). The fence keeps those bytes in
     place, so this outlives a dismissed notice; no v0.8 install writes
     there.

   The hold is applied before the question is written, and the held
   observer config is persisted even when the question cannot be, so a
   failed write never lets an unasked install start as a worker. A v0.7
   install that never finished onboarding has no stored config; onboarding's
   compute step asks instead, and from v0.8.17 that step starts with
   Contribute compute on where the computer can run the model.

### Consent on every path

Compute stays off until the owner opts in on every path. Each row has a
test; `tests/legacy-bridge/check_v07_fixtures.py` proves the fixtures
match every released tag from v0.6.0 to v0.7.11.

| Path | Until the owner opts in | Tests |
|---|---|---|
| Headless launcher (any v0.7.x installer or updater) | `--stake 0 --min-stake 0`, no `--model`, no `--full-integer-worker`; private `HOME` and working directory; refuses while a system-wide GGUF exists | `consent.rs` `every_released_v07_command_line_bridges_with_compute_off` (19 command lines; the ones it cannot recognize never start a node); `launch.rs`; headless acceptance |
| Headless opt-in | only `--legacy-bridge-compute on` plus a verified model and a privacy-safe pin | `consent.rs` `headless_compute_needs_consent_a_verified_model_and_a_privacy_safe_pin` |
| Desktop, v0.7 app running the launcher | always off (`--no-community` or community without a model) | `consent.rs` `desktop_never_turns_compute_on` and the command-line fixture test; desktop acceptance |
| Desktop app updated, node already ran | held: observer, no model | `legacy_upgrade.rs` `a_v07_node_that_already_ran_is_fenced_and_held` |
| Desktop app updated, node never ran | held | `a_v07_node_that_never_ran_is_held` |
| Desktop app updated after the bridge ran | held | `a_desktop_the_bridge_ran_under_is_held` |
| Desktop opened first by a v0.8 build without the question, notice kept or dismissed | held | `a_v07_install_first_opened_by_a_build_without_the_question_is_still_held`, `a_v07_install_whose_earlier_notice_was_dismissed_is_still_held`, `only_a_v07_wal_at_the_root_counts` |
| Every v0.6.0..v0.7.11 desktop store (worker, observer, custom ports; ran or not) | held | `every_released_v07_desktop_store_is_held_until_its_owner_answers` |
| Relaunch before answering | still held | `relaunching_before_answering_keeps_the_hold` |
| Question cannot be written, or its record is unreadable | still held | `an_unrecordable_question_still_holds_the_node`, `an_unreadable_question_record_is_still_pending` |
| Answer | only an explicit Yes or Not now ends the hold | `only_an_explicit_answer_ends_the_hold` |

### Recovery

| Situation | What happens |
|---|---|
| Supervisor restarts the node | The launcher re-verifies the cache and `exec`s the same node; same identity and data |
| Updater runs again | `version.txt` equals the Latest tag: nothing to do |
| Cached binary corrupted or tampered with | Detected by digest, deleted, and fetched again before any start |
| Download fails or the network is down | Exit 69; v0.7 data untouched; the supervisor retries. Within the first 30 s the v0.7 headless updater rolls back to `arc-node.prev` by itself, and the next daily run resumes the partial download |
| Machine cannot run the pinned build | Exit 78 at the probe; the v0.7 updater rolls back to `arc-node.prev` |
| Operator wants v0.7 back (headless) | `~/.arc/bin/arc-node --legacy-bridge-rollback` restores the pre-bridge binary, which is kept under `legacy-bridge/preserved/`; restart the service |
| Operator wants the bridge again | `cp ~/.arc/legacy-bridge/arc-node-bridge-<version> ~/.arc/bin/arc-node.new && mv ~/.arc/bin/arc-node.new ~/.arc/bin/arc-node`, then restart |
| Start over | Remove `~/.arc/legacy-bridge/` and restart. A new identity and fresh data are created; v0.7 data is untouched |

Operator commands (all read the bridge's own files):

```bash
~/.arc/bin/arc-node --legacy-bridge-status
~/.arc/bin/arc-node --legacy-bridge-compute on --download-model     # or --model /path/to/model.gguf [--worker-mode auto|shard|full]
~/.arc/bin/arc-node --legacy-bridge-compute off
~/.arc/bin/arc-node --legacy-bridge-worker-mode auto|shard|full
~/.arc/bin/arc-node --legacy-bridge-verify-archive --hash
~/.arc/bin/arc-node --legacy-bridge-rollback
```

### Safety invariants

- The bridge never runs v0.7 code and never writes, renames, or deletes v0.7
  data.
- Bridged nodes are stake 0 and never validators. An explicit validator stake
  is refused, and `--shard-range`, validator seeds, and insecure development
  flags are never passed.
- Only bytes pinned at compile time are executed, after the owner-signed
  manifest verifies.
- No compute without consent.
- No registration from a node build that publishes hostnames.
- v0.7 and v0.8 never run side by side on the same data directory.
- No v0.8 release is ever marked "Latest".

## Evidence (CI)

`.github/workflows/legacy-bridge.yml` runs on every push to a non-main branch
that touches the bridge. Every acceptance job rejects all six live-network
addresses for its whole run, so nothing registers with or writes to the
public testnet. The jobs read only public release assets.

| Job | What it proves |
|---|---|
| bridge unit tests (Linux, Windows) | The real v0.8.13 `SHA256SUMS` signature verifies with the release key, and any byte change, wrong key or namespace fails. Every pin equals the signed manifest. Downloads resume after a cut and reject tampered or oversized bodies against a local HTTP server. Exact v0.7 command lines are accepted, validator stakes refused, and seeds never retained. The observer and worker command lines are correct. Auto-discovery hazards are refused. Archive generations and the stat-only manifest work. |
| headless acceptance (systemd, real updater) | The **unmodified v0.7.11 `install-community-node.sh`** installs the pinned v0.7.7 binary under systemd, and v0.7.7 writes real state. Its own **`arc-auto-update.sh`, run as `arc-updater.service`**, consumes a simulated v0.7.14 Latest and passes its 30-second health check. The service's process is the pinned v0.8.13 binary with `--stake 0 --min-stake 0`, a fresh data directory, `--community-mode` with the six pinned origins (the runner rejects every live-network address, so nothing registers) and no `--model`; `bridge-state.json` reports `community_registration` as the pin says. `/node/info` reports stake 0 and `/health` reports `chain_participation_enabled: false`. The v0.7 data is byte-identical to the moment systemd stopped v0.7, captured by an `ExecStartPre` hook. No seed appears anywhere the bridge wrote. A second updater run is a no-op, restarts reuse the cache, and a corrupted cache self-heals. Compute and validator command lines are refused. Rollback runs v0.7.7 again on its untouched data, and reinstall bridges again with the same identity. |
| desktop acceptance (Linux, Windows) | A line-for-line harness of the v0.7.11 app's `ensure_binary` and `NodeManager::start`, checked against the tag's source, reproduces today's stranding (HTTP 404 from the desktop-only Latest). With the bridge as Latest, the next start installs the launcher and runs the pinned node at stake 0 in a fresh directory, with the v0.7 `~/.arc` state byte-identical. Stopping the app's child stops the node (job object on Windows), and a restart reuses the verified cache. |
| Tauri updater check (Linux job) | The v0.8 desktop `latest.json` and all four platform bundles verify with the key embedded in v0.7.11, with a version above 0.7.11. A v0.7 desktop will install it. |
| `legacy-bridge-release-assets.yml` | `pin-release.py --check` re-derives every pin from the live release and its owner signature. The workflow builds the five launchers, verifies the desktop `latest.json`, and assembles the owner handoff with an `eligible_for_latest` verdict. |

## Rollout

Each stage needs TJ's explicit go. Every command below is an owner action.
None is automated.

### Stage 0: prerequisites (merges and a normal v0.8 release)

The bridge pins arc-node v0.8.13 (`pins/active.json` and `fixtures/v0.8.13`,
regenerated with `pin-release.py --tag v0.8.13 --bridge-version 0.7.14 --write`
plus the release's `SHA256SUMS` and `SHA256SUMS.sig`) and uses the v0.8.13
desktop `latest.json` as its CI stand-in. The real `desktop_tag` for the
handoff (step 4) is v0.8.13: it contains the first-launch question, and it
fixes the desktop start deadlock after an unclean node exit that v0.8.12 has
(#202).

1. Merge PRs #134 (privacy-safe worker names), #135, #138 (consent switch)
   and #159 (the bridge). (All four are on main.)
2. Cut the next v0.8 release through the normal `release.yml` pipeline. It
   stays non-latest automatically.
3. Re-pin the bridge's node to it, in a reviewed PR:
   `python3 scripts/legacy-bridge/pin-release.py --tag v0.8.13 --bridge-version 0.7.14 --write`.
   The generator refuses unless the release is immutable, bot-published and
   owner-signed. It sets `worker_names_privacy_safe` from the tag's source.
   v0.8.13 carries #134, so it qualifies for the headless node.
4. Run **Legacy bridge release handoff** (`workflow_dispatch`) with
   `desktop_tag` set to a **release that contains the first-launch
   question** (`legacy_upgrade::hold_at_startup`): v0.8.13. v0.8.12 was the
   first such release. v0.8.11 does not contain it, and a v0.8.11 desktop
   opens a v0.7 worker config as a worker without asking
   (#138 counts a pre-question worker with a model as opted in). Proceed only
   if `legacy-bridge-provenance.json` says `"eligible_for_latest": true`,
   which requires the pinned node to keep hostnames private and the desktop
   release to contain the question.

Do not mark any v0.8 release without the question as Latest while v0.7
desktops are in the field: its `latest.json` is signed with the key every
v0.7 desktop trusts, so their Check for updates would install it.

### Stage 1: canary as a non-latest tagged release

1. Create the protected tag on the merge commit that produced the handoff:
   `git tag v0.7.14 <commit> && git push origin v0.7.14`. The push also starts
   `release.yml`, which stops at its first step because the workspace version
   is not 0.7.14. That failed run creates nothing and is expected.
2. From the downloaded `legacy-bridge-release-handoff` artifact directory,
   publish it **not** as Latest, uploading exactly the handoff files:

   ```bash
   gh release create v0.7.14 --repo FerrumVir/arc-chain --verify-tag --latest=false \
     --title v0.7.14 --notes-file RELEASE-NOTES.md v0.7.14/*
   ```

   The release title must be exactly `v0.7.14`.
3. Confirm Latest did not move. This must still print the previous bridge
   release, `v0.7.13`:
   `gh api repos/FerrumVir/arc-chain/releases/latest --jq .tag_name`.
4. Compare the uploaded digests with the handoff `SHA256SUMS`:
   `gh api repos/FerrumVir/arc-chain/releases/tags/v0.7.14 --jq '.assets[] | "\(.digest) \(.name)"'`.

### Stage 2: manual opt-in test on one machine

- **Headless (one v0.7 Linux or macOS node):** first run the dry run, which
  prints the plan, then apply it:

  ```bash
  bash scripts/legacy-bridge/canary-consume.sh --tag v0.7.14 --expect-sha256 <digest from SHA256SUMS>
  bash scripts/legacy-bridge/canary-consume.sh --tag v0.7.14 --expect-sha256 <digest> --apply
  ```

  These are exactly the v0.7 updater's steps, plus a digest check.
- **Then check on that machine:**
  - `~/.arc/bin/arc-node --legacy-bridge-status` shows stake 0;
  - `curl -s localhost:9944/node/info` shows `"stake":0` and the pinned
    version;
  - `~/.arc/bin/arc-node --legacy-bridge-verify-archive --hash` reports
    "unchanged";
  - the node appears on `/workers/scoreboard` under a `node-…` name, not a
    hostname;
  - optionally `--legacy-bridge-compute on --download-model`, a restart, and
    jobs on the scoreboard.
- **Desktop (one v0.7.11 Mac or PC):** install the Stage 0 step 4 desktop
  release from its exact release over the v0.7.11 app (same bundle
  identifier, as the Tauri update would). Check that the first launch asks "Your ARC node is
  upgrading to the new network. Keep contributing compute?", that "Not now"
  leaves Settings > Contribute compute off, and that the v0.7 `~/.arc` files
  are untouched.

### Stage 3: mark Latest (TJ's explicit go)

```bash
gh release edit v0.7.14 --repo FerrumVir/arc-chain --latest
gh api repos/FerrumVir/arc-chain/releases/latest --jq .tag_name   # v0.7.14
```

From then on:

- headless v0.7 nodes bridge at their next 04:17 run;
- v0.7 desktops bridge at their next node start, and get the app on
  Settings > Check for updates.

Future v0.8 releases keep `make_latest=false`, which leaves Latest on the
bridge.

### Monitoring (first 72 hours, then weekly)

- **Downloads:** `gh api repos/FerrumVir/arc-chain/releases/tags/v0.7.14
  --jq '.assets[] | "\(.download_count) \(.name)"'`. Launcher downloads show
  updaters arriving; desktop launcher counts repeat because a v0.7 app
  re-fetches at every node start until it is updated. `latest.json`
  downloads show desktop update clicks.
- **Fleet impact:** the read-only public `/workers/scoreboard` and `/health`
  of each validator. Bridged nodes appear as community observers (and as
  workers after consent), and validator health and latency should not move.
- **Reports:** issues, and support messages that quote `bridge.log` or
  exit codes 64, 69, 75 or 78 (see `--help` and the table above).

### Rollback

- **Stop new bridges:** `gh release edit v0.7.13 --repo FerrumVir/arc-chain
  --latest` returns "Latest" to the previous bridge release. Its launcher pins
  arc-node v0.8.12, and its `latest.json` is the v0.8.12 desktop's, which has
  the start deadlock after an unclean node exit. Headless nodes that already
  installed the newer launcher install this one at their next daily run and
  keep their identity and data.
  `gh release edit v0.7.11 --repo FerrumVir/arc-chain --latest` stops all
  bridging instead: already-bridged headless nodes keep running the pinned v0.8
  node, because v0.7.11 has no node assets for their updater to fetch, and
  unbridged v0.7 installs return to the stranded state.
- **Fix a launcher bug:** publish the next v0.7.x with the fix through
  Stages 1-3. v0.7 updaters install any newer tag, and the launcher reuses
  each node's identity and data.
- **Per node:** `--legacy-bridge-rollback` (headless), or reinstall the v0.7
  app (desktop).
- **Never** mark a v0.8 release Latest, publish a handoff whose
  `eligible_for_latest` is false as Latest, or delete the v0.7.11, v0.7.12 or
  v0.7.13 release.

## Known limits

- **v0.7 desktops:** they reach the new app only when the user clicks Check
  for updates (v0.7 had no automatic app update). Until then they run the
  interim observer with compute off, under an interim identity.
- **Linux headless nodes without passwordless sudo:** the v0.7 updater cannot
  restart the service (`sudo systemctl restart` fails quietly), so the bridge
  takes effect at the next service restart or reboot.
- **v0.7 app crash or force-quit:** if the v0.7 app crashes or is force-quit
  while the bridged node runs, the node keeps running in the background, as a
  v0.7 node did. The app's next start then reports that the node's data
  directory is locked. The tray's "Quit ARC Node" stops the node cleanly
  (`tray.rs:53-63`); otherwise, restart the computer.
- **Custom layouts are refused (exit 64 or 78), not guessed:** source builds
  driven by the old daemon, custom data directories, and explicit stakes.
- **`arc-node-linux-aarch64`:** this asset was never published for v0.7, so
  no ARM64 Linux v0.7 install can have a working updater. It is included for
  completeness.
- **Old Linux C libraries:** the pinned v0.8 Linux node needs a C library at
  least as new as Ubuntu 22.04's. Older hosts stay on v0.7 through the
  updater's rollback.
- **Desktop observer auto-discovery:** a v0.8 desktop observer with a
  canonical GGUF at `$HOME/.arc-models/llama2-7b.gguf` could load it through
  model auto-discovery. The bridge's launcher hides those paths, but the
  desktop app does not; this is worth a follow-up in the consent work.
