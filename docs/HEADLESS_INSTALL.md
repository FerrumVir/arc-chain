# ARC headless/server installation

This guide is for EC2, VPS, SSH-only, and other machines with no graphical
session. The desktop `.dmg`, `.exe`, AppImage, `.deb`, and `.rpm` packages are
GUI applications; they are not substitutes for the headless `arc-node` binary.

> **Source-freeze release status (2026-08-31; tag-stable) — do not skip:** At
> this review cutoff, v0.8.0 was an unreleased recovery candidate, the public
> v0.7.11 release was desktop-only, and v0.8.0 was not published or deployed.
> This is historical status, not a live probe. The commands below are valid
> only when GitHub shows that exact immutable release with `arc-node`,
> `arc-cli`, `install.sh`, `genesis.toml`, `testnet-seeds.txt`, `SHA256SUMS`,
> and `SHA256SUMS.sig` assets. Publication never proves that the public seeds
> were deployed; require the signed coordinated-rollout evidence separately.

## Candidate release targets and tested runners

| Operating system | Architecture | Asset | Installer |
|---|---:|---|---|
| Linux | x86_64 / amd64 | `arc-node-linux-x86_64` | Yes |
| Linux | ARM64 / aarch64 | `arc-node-linux-arm64` | Yes |
| macOS (boot-tested on macOS 15) | Apple Silicon | `arc-node-macos-arm64` | Yes |
| macOS (boot-tested on macOS 15 Intel) | Intel | `arc-node-macos-x86_64` | Yes |
| Windows (boot-tested on GitHub `windows-latest`) | x86_64 | `arc-node-windows-x86_64.exe` | Manual |

Every row also has a matching `arc-cli-*` asset. The Linux x86_64/amd64
artifact is built on the oldest supported Ubuntu baseline, 22.04, then both
the node and CLI are executed and the real node is booted in clean Ubuntu
22.04, 24.04, and 26.04 containers with `DISPLAY` unset before publication.
Linux ARM64 is built on Ubuntu 24.04 ARM and receives the same GUI-free checks
on Ubuntu 24.04 and 26.04. Other Linux distributions may work when their glibc
is compatible, but are not claimed by that runtime gate. There is no Linux
ARM64 desktop bundle and no Windows ARM64 release. The candidate asset matrix
proves those architectures and named CI runners; it does not claim an older
macOS or Windows-version floor.

## Linux and macOS

For the published v0.8.32 release, download the installer from the
owner-created protected source tag and pin the same version when running it.
Keeping download and execution separate makes network errors visible and
lets you inspect the script first.

The v0.8.x release is intentionally not GitHub's global `latest` while legacy
v0.7 updaters remain deployed. Those unsigned updaters are not a migration
path. Published v0.8.32 (published `2026-12-02T06:02:29Z`, GitHub release ID
`465880401`, author `github-actions[bot]`, 30 immutable non-global `Latest`
assets, explicit release run `46809556914/1` with 27 required jobs succeeded
and 1 expected skipped draft-cleanup job, separate default tag-push run
`46809525551` failed closed as expected) uses
`existing-recovered-chain-update-v1` (`SHA256SUMS` SHA-256
`86c109d975a96e29ac1e43cc0170eb504618914edd614483474e7fc602449c53`,
`SHA256SUMS.sig` SHA-256
`ecf4b5fd359ca69789e3e216b531ed2132e55be722b80b883016e446fbe824ff`, update
attestation SHA-256
`093daf086cd600ed5afedd909a9c4164980341718256cdd2862be10210e54d0b`, and
unchanged installer SHA-256
`dad2d2499dc707ee15bb578d6cad7ace68ba3fc9d56fe8ac7ef7a7e09d361e44`). GitHub's
global `Latest` remains legacy bridge v0.7.15 (release ID `463811451`, 7
assets), which still pins published v0.8.29
(`380d83ca34a433da9775ff427afc8311229a21d4`, historical
`desktop-update-existing-validators-v1` profile against an attested validator
baseline of v0.8.26 at publication). Next legacy bridge candidate v0.7.16 pins
published v0.8.32 in source and is not yet qualified, published, or global
`Latest`; both historical (v0.7.14) and direct (v0.7.15) native qualification,
signed handoff (`desktop_tag=v0.8.32`), non-`Latest` publication, and both
non-`Latest` published-asset canaries (`published-canary-linux` and
`published-canary-v0715-linux`) are required before promoting v0.7.16 to
`Latest`.
The v0.8.32 update profile refuses legacy v0.7 migration. A separately qualified cutover release with authentic cutover and retirement evidence is required.
An exact protected tag and verified installer do not reconstruct those inputs.

**Release and deployment status (2026-12-02):** All six live public test network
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
failed closed as expected) remain fixed and not published. As observed on
2026-12-02 (05:48–05:49 UTC across all six validator registries), live
community inventory is 6 registered worker identities (4 eligible whole workers
and 2 ready partial workers covering `[0,6)` and `[6,12)`, with 4 ranges
missing: `[12,17)`, `[17,22)`, `[22,27)`, `[27,32)`); the independent physical
operator count is unknown, publication does not prove live fleet uptake, there
is no complete six-range community pipeline and no 100-operator claim, and
validators, fixtures, simulations, CI runners, temporary VMs/downloads, native
cohort records, and historical 12-temporary-worker benchmarks are not
operators.

Installs whose released v0.7 updater still runs unattended can instead use a
separately qualified, owner-published legacy bridge release. The bridge uses
its separate preserved-data path; it does not authorize the installer to
migrate old chain state. It starts the pinned, signature-verified v0.8 node
at stake 0 in a fresh data directory and leaves v0.7 data preserved. See
[LEGACY-BRIDGE.md](LEGACY-BRIDGE.md).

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

The branch above uses `sha256sum` on Linux and the standard `shasum` fallback
on macOS. A digest mismatch stops the command block before the installer runs.

That first script download is the bootstrap trust boundary: HTTPS reads it
from a semver tag whose creation is owner-only and whose update/deletion is
blocked for everyone. The script requires OpenSSH 8.1 or newer and verifies
the release's namespaced Ed25519 `SHA256SUMS.sig` against its embedded owner
public key before it downloads executable payloads or replaces any managed
file. An unsigned checksum file is never an authenticity boundary.

The installer does not resolve GitHub's global `latest` pointer for programs
or updates. An unpinned v0.8 installer scans a bounded release page for the
highest strict v0.8+ candidate, then resolves that one exact tag. It requires
GitHub to report the exact release as immutable, non-draft, and
non-prerelease, requires the server-authenticated release author to be
`github-actions[bot]`, validates a strict
`vMAJOR.MINOR.PATCH` tag and protected source commit, and downloads from that
exact tag. It verifies the signature first, then the
current platform's node and CLI plus seeds and genesis against `SHA256SUMS`; if
auto-update is enabled, it also verifies the installer copy it retains. A
desktop-only or otherwise incomplete platform bundle is an error; it never
silently walks backward to an old version. The release publisher separately
requires every supported platform before it can publish anything.

### Common server setups

Choose one setup after verifying the installer. These are alternatives.

Install a Linux user service under `~/.arc`:

```bash
bash install.sh --version 0.8.32
```

Install a Linux system service under `/var/lib/arc-chain`. The invoking `sudo`
user owns the node identity and data; a direct root login uses root:

```bash
sudo bash install.sh --version 0.8.32 --system-service
```

Choose a custom installation directory, data directory, and ports:

```bash
bash install.sh \
  --version 0.8.32 \
  --install-dir "$HOME/.arc-custom" \
  --data-dir "$HOME/arc-chain-data" \
  --port 19090 \
  --p2p-port 19091
```

Install files without starting a service or scheduling updates:

```bash
bash install.sh --version 0.8.32 --no-service --no-auto-update
```

Keep the node explicitly in guarded observer-only mode (persists compute off and passes `--no-model-autodiscovery`):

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

In published v0.8.32, omitting `--model` enrolls eligible installations in
compute by default: the installer verifies a reusable canonical artifact or
prepares the pinned canonical model before replacing the running service, then
runs memory and six-layer partial-shard admission. `--observer-only`
persistently disables compute (`resolved_worker_mode=observer`);
`--enable-compute` reenables automatic preparation. Explicit `--model`
selections remain separate from the automatically managed model, and passing
`--worker-mode full` or `--worker-mode shard` without `--model` is rejected.
A failed automatic preparation or admission stays in guarded observer mode and
is retried by later updater runs, without falling back to whole-model
execution. Stopped and disabled services retain their prior state.

Observer installs (`--observer-only` or observer fallback) enforce an
authenticated release at or above v0.8.29 (which carries
`--no-model-autodiscovery`) before changing files or services, launch with
`--stake 0 --community-mode --no-model-autodiscovery` and the EVM RPC disabled
alongside the six `--community-rpc-url` relay origins so default-path GGUFs
are not auto-discovered, scrub inherited `ARC_COMMUNITY_RPC_URLS` and
`ARC_MODEL_URL` in `run-arc-node` across all modes, keep pinned older releases
working with `--model`, and reconcile pre-guard observer or pre-scrub
`full`/`shard` runners on same-version `--update-only`. Installing a model
does not guarantee jobs or rewards; assignment and reward policy are network
behavior, not an installer promise. Release qualification and publication do
not prove live fleet adoption, unbounded scaling, or 100 active operators.

With `--model`, `--worker-mode` (`ARC_WORKER_MODE`) accepts `auto`, `shard`, or
`full` and defaults to `auto`. The installer writes `worker-policy.conf` with
`policy_revision`, `installer_sha256`, `configured_worker_mode`,
`resolved_worker_mode`, and `model_path`:

- **`auto` (default with `--model`)**: qualifies pinned partial-shard mode by
  checking the nominal 16 GB RAM floor, at least 6 GiB effective available RAM
  (crediting bounded reclaimable RSS only from a verified matching managed ARC
  worker service that the transaction will stop), a working-set cap of
  `min(visible_ram - 4 GiB, visible_ram / 2)`, and six-layer offline admission
  through `arc-node community-shard-worker --check-only` against the pinned
  canonical model commitment, Singapore coordinator identity, and recovered
  transaction domain. Eligible hosts launch `--community-shard-worker --threads 1`.
  Ineligible hosts keep `configured_worker_mode=auto`, fall back to
  `resolved_worker_mode=full` (`--full-integer-worker`), and are reassessed on
  later updates. Not all machines qualify.
- **`full` (`--worker-mode full`)**: persists `configured_worker_mode=full`
  across updates and passes `--full-integer-worker`. This loads the complete
  deterministic integer model required for whole-job `/inference/run` routing
  and `0x25` reward eligibility without announcing the residential machine as a
  validator layer shard. Never substitute `--shard-range 0:32` for
  `--full-integer-worker`: doing so publishes an overlapping shard that is
  normally unreachable behind NAT.
- **`shard` (`--worker-mode shard`)**: runs the same host-memory and offline
  six-layer `--check-only` qualification before changing the service; failed qualification exits before stopping or
  modifying the running node.

Partial-shard worker readiness and submitted layer steps are distinct from
completed whole-model jobs and rewards: multi-worker partial-shard rewards
remain disabled, and this release does not claim faster per-node execution,
complete six-range community coverage, or 100 online operators.

The recovery candidate bundles the checkpoint-bound complete validator set:
six rotated public identities and reward activation at block 137146. A
stake-zero process uses that recovered network identity while keeping local
consensus and voting disabled; community work and chain reads use the six
reviewed HTTPS origins. The file does not prove that the public cutover is
live. Confirm the rollout checks in
[VALIDATOR-FLEET-ROLLOUT.md](VALIDATOR-FLEET-ROLLOUT.md) before describing the
node as connected to the repaired fleet.

The activation height is part of the semantic network hash. Consensus still
rejects reward tx `0x25` until that height, and the independent
`--enable-community-rewards-v1` switch cannot override a mismatched network or
missing validator approval quorum. Absence means consensus rejects reward tx
`0x25`; a local flag cannot manufacture network activation.

### Worker hardware and model

- An observer/router does not need a model or GPU. Size CPU, RAM, storage, and
  bandwidth from measured local usage before exposing it as a public service.
- The current full-model worker target is Llama-2-7B Q4_K_M (about 4 GB on
  disk). For `--worker-mode full`, the release has not established a minimum-RAM
  figure; prove a complete model load and inference on the target host while
  leaving OS/chain headroom. Partial-shard worker qualification (`auto` or
  `shard`) separately enforces a nominal 16 GB RAM floor, available-memory
  headroom, and six-layer offline `--check-only` admission, and not every
  machine is eligible. More CPU cores can reduce whole-model latency. A GPU is
  optional and does not change correctness or reward eligibility.
- Pass the GGUF by absolute path. Whole-model capacity is advertised only after
  every model layer loads, and the request/coordinator must carry the streamed
  BLAKE3 ID of those exact artifact bytes; partial-shard mode requires the exact
  pinned canonical model commitment and loads only leased layers. A matching
  filename or architecture shape is not proof of identical weights. The
  coordinator independently recomputes every accepted community result.
- No hardware tier guarantees work. Promotional jobs depend on coordinator
  availability and policy, exact-artifact capacity, assignment, and independent
  verification. Validator recomputation proves output agreement, not customer
  demand.
  Payment applies only to whole-model `0x25` jobs (multi-worker partial-shard
  rewards remain disabled) and additionally requires reward-protocol activation,
  validator-approval collection, strict greater-than-two-thirds identity and
  active-stake authorization, treasury funding, remaining
  block/epoch/worker/coordinator promotional budget, and a successful mined
  `0x25` receipt.

#### Download and verify the exact worker model

Both the desktop app and default-enrolled v0.8.32 headless installs prepare and
verify this artifact automatically when eligible. A headless operator choosing
an explicit `--model` path (for example `--worker-mode full`,
`--worker-mode shard`, or an offline/pre-staged host) stages and verifies the
same bytes explicitly. The supported artifact is
`llama-2-7b-chat.Q4_K_M.gguf`, exactly 4,081,004,224 bytes, with SHA-256
`08a5566d61d7cb6b420c3e4387a39e0078e1f2fe5f055f3a03887385304d4bfa`.
The hash, not the filename or download host, is the trust boundary.

```bash
mkdir -p "$HOME/.arc-models"
curl --fail --location --retry 3 --continue-at - \
  --proto '=https' --proto-redir '=https' --tlsv1.2 \
  --output "$HOME/.arc-models/llama2-7b.gguf" \
  https://huggingface.co/TheBloke/Llama-2-7B-Chat-GGUF/resolve/191239b3e26b2882fb562ffccdd1cf0f65402adb/llama-2-7b-chat.Q4_K_M.gguf

test "$(wc -c < "$HOME/.arc-models/llama2-7b.gguf" | tr -d ' ')" = 4081004224
printf '%s  %s\n' \
  08a5566d61d7cb6b420c3e4387a39e0078e1f2fe5f055f3a03887385304d4bfa \
  "$HOME/.arc-models/llama2-7b.gguf" | sha256sum -c -

bash install.sh --version 0.8.32 \
  --model "$HOME/.arc-models/llama2-7b.gguf"
```

The command above uses the default `--worker-mode auto`, which selects partial
shards when the host qualifies or falls back to whole-model mode otherwise. Add
`--worker-mode full` when configuring a dedicated whole-job worker for `0x25`
reward eligibility, or `--worker-mode shard` when failed shard admission must
abort before stopping an existing service.

On macOS, replace the `sha256sum -c -` pipeline with:

```bash
printf '%s  %s\n' \
  08a5566d61d7cb6b420c3e4387a39e0078e1f2fe5f055f3a03887385304d4bfa \
  "$HOME/.arc-models/llama2-7b.gguf" | shasum -a 256 -c -
```

If either the byte count or digest differs, delete only the incomplete model
file and retry the download. Do not start a worker with unverified bytes. Model
verification proves artifact identity; it does not prove that the fleet is
ready, that a job will be assigned, or that a reward will be mined.

The installer never emits `--model ""`. It generates a persistent Ed25519 JSON
keyfile at `INSTALL_DIR/identity/validator-key.json`, mode `0600`, and passes
only its path to the node. Secret material never enters process arguments or
an environment file. Preserve that keyfile across restarts and back it up
privately; do not post it in a support channel. During the narrowly verified
v0.7 adoption, the file-only converter preserves the legacy public address and
keeps the old seed only in the protected legacy evidence archive.

`--data-dir` must name a normalized absolute directory dedicated to ARC. Paths
with `.`/`..`, repeated separators, symlinked components, or an overlap with
the program/identity tree are rejected before any directory or ownership
change. Do not pass a shared system location such as `/`, `/etc`, `/usr`,
`/var`, or `/var/lib`; use a dedicated descendant such as
`/var/lib/arc-chain/data`, `/srv/arc-data`, a mounted volume subdirectory, or
`$HOME/arc-chain-data`. For a system service, every existing parent of a custom
install or data directory must be root-owned and not group/world writable; the
final data directory remains owned by the node account.

The install root is different from the chain data marker described below. A
fresh install atomically creates `.arc-chain-install-root`, bound to the exact
normalized install path. Later installs and updates require it and never adopt
an arbitrary existing unmarked directory. For releases carrying authentic cutover and retirement evidence, there is one
narrow bridge for the affected community: exact default `~/.arc` and `/var/lib/arc-chain` roots may
be adopted only when ownership, every ancestor's write permissions, all path
components, the v0.7.x binary/version pair, ARC genesis, seeds, identity, data,
and optional updater/model match the recognized legacy layout. Custom roots
and incomplete or hostile lookalikes fail before downloads or mutation.

While holding the install lock, that bridge first durably disables the unsigned
updater, archives the exact old configuration and supervisor definition under
`legacy-v0.7-preserved/`, and revalidates the live inputs. It then fsyncs a
pending marker bound to the exact install path, source version, fresh v0.8 data
path, service scope, supervisor kind, RPC/P2P ports, and model path. This
archive-first ordering cannot pin stale bytes behind a still-running updater.
It copies the exact identity to the protected v0.8 seed, leaves `data/` and the
model unchanged, retains verified custom ports/model selection, and uses
`data-v0.8/` for fresh state. A crash resumes only the bound scope and
configuration. The final purge-authorizing marker is promoted only after the
complete v0.8 install transaction commits; a pending migration cannot purge
the directory.

Supervisor adoption is deliberately exact. Linux accepts the historical
root-owned `/etc/systemd/system/arc-node.service` and either both old
`arc-updater` unit files or neither. macOS accepts `com.arc.inference` and the
optional `com.arc.updater` LaunchAgent. A detached install normally requires a
live `node.pid` whose owner and inspected command are the recognized v0.7
invocation. The bridge also recognizes v0.7.7's historical Linux no-root,
no-sudo fallback, which started exactly one process without writing
`node.pid`; it proves that process's owner and complete argv, archives the
untracked topology, retires it with TERM but never KILL, and preserves the
absence of a PID file on
rollback. Wrong users, multiple or ambiguous processes, extra lifecycle
directives, partial updater pairs, changed labels or executables, stale/reused
PIDs, symlinks, and group/world-writable ancestors fail before reservation or
download.

`.arc-node.lock` and its sibling namespace lock are v0.8 same-generation
guards. Released v0.7 binaries acquire neither lock, so seeing a v0.8 lock file
does not prove the old process or updater is gone. The first upgrade must stop
and verify absence of the exact v0.7 node and legacy updater before starting
v0.8. Never run the generations concurrently, even with separate data paths.

Released v0.7 cannot prove quiescence: its signal handler exits immediately and
does not close inference admission, join producer tasks, or establish a final
WAL barrier. Waiting longer does not turn that behavior into a drain. The
signed cutover policy instead fixes the capture-derived canonical height `H`
at the highest strictly replayed captured descendant of the trusted 137145
anchor, requires the v3 fleet at `H+1` or later, records unfinished v0.7 work as
`expired_noncanonical_at_cutover`, and explicitly sets
`legacy_exit_clean_claimed=false`. Before TERM, the installer authenticates the
policy, maintenance boundary, and quorum checkpoint, verifies all six exact v3
validator identities agree on recovery epoch/set/checkpoint/domain/genesis, and
checks that every old `:9090`/`:3001` claim/submit endpoint is closed. It then
writes a create-only intent bound to the old binary, identity, supervisor PID,
data tree, WAL, and signed release inputs. A read-only offline verifier must
prove TERM-without-KILL death, stable process/listener absence, unchanged
forensic data, and checkpoint-compatible replay before publishing the matching
receipt. v0.8 cannot start without that receipt. Canonical block-level history
continues from the signed checkpoint in fresh `data-v0.8/`; old `data/` remains
untouched for forensics.

For the common Linux `~/.arc` topology, the one-time migration uses sudo to
retire the old global units transactionally. It replaces them with root-owned
managed units, but both the node and signed updater execute as the original
community user. The old unsigned `arc-auto-update.sh` and `arc-updater` timer
are fenced before release resolution, their archived inputs are revalidated
before the transaction, and they are removed before the node binary changes,
so they cannot overwrite v0.8. Scheduled updates need no recurring sudo: the user-owned,
checksummed installer replaces only user-owned ARC files and signals the exact
owned node PID; systemd's root-owned `Restart=always` unit relaunches it. If
failure happens before the create-only retirement intent, rollback restores the
exact v0.7 binary/unit files and prior node state but never re-enables the
unsigned updater. After that intent, the machine remains stopped and fenced;
v0.7 is never restarted, and v0.8 waits for the offline receipt.

Managed v0.8 macOS nodes use the same durable quiescence contract. The node
LaunchAgent sets
`ExitTimeOut=4420`, covering the 4,000-second public inference window, the
300-second late-submit grace, and 120 seconds for task joins and WAL fsync.
On later v0.8 updates, the installer disables the exact verified label, sends
SIGTERM to its inspected node PID, and waits for the real admission-close,
task-join, and WAL barrier before `bootout`; it never relies on launchd's
shorter default.
A scheduled signed `network.arc.update` job is not unloaded while it may be
running the installer itself. The one-time v0.7 bridge instead permanently
fences `com.arc.updater` and treats TERM-only process death as retirement
evidence—not as a graceful-drain claim—under the signed policy and offline
receipt described above.

### v2 data directories are not upgrade inputs

v0.8.16 binds persisted state to the exact network identity. On first use of a
fresh data directory it writes `genesis.network-hash`. Startup fails closed if
an existing WAL has no marker or if the stored hash differs from the selected
genesis. A reachable HTTP process is not permission to bypass that check.

Do not point v0.8.32 at a v0.7.11-or-earlier data directory. For a stake-zero
observer, stop the old service, back up its identity and data for forensics, and
install with a fresh data directory (for example a new `--data-dir` path). Do
not copy the old WAL into it. A validator may move state only through the
approved canonical checkpoint migration in the coordinated fleet runbook; a
unilateral reset or reuse of an old WAL is not a recovery procedure.

For a Linux system service, the default install root is
`/var/lib/arc-chain`. Its programs and updater are root-owned because the daily
timer executes the updater as root; allowing the node account to replace that
script would be a privilege-escalation bug. The identity and data directories
remain owned by the normalized invoking user. A custom system install root is
accepted only beneath a root-owned, non-writable parent and never beneath the
user's home or a temporary directory.

The adopted v0.7 Linux `~/.arc` bridge is intentionally different from a new
root system install: its global unit files are root-owned, but programs,
identity, data, node process, and updater process remain owned by the original
community user. `install.conf` records the internal `system-user` scope so
every later update follows that same boundary. During an update that
unprivileged bridge (which is v0.8 after the one-time migration commits) sends
SIGTERM only to its verified node PID, then follows
the systemd unit through the complete graceful drain and `Restart=always`
transition. The wait covers the node's 4,000-second inference window plus its
300-second crash/late-submit grace for already-owned community work, its
writer/fsync barrier, and restart allowance; an inactive, failed, unexpected,
or timed-out unit rolls the file transaction back instead of claiming success.

### Service commands

Linux system service:

```bash
sudo systemctl status arc-node
sudo journalctl -u arc-node -f
sudo systemctl restart arc-node
```

The same commands inspect an adopted v0.7 Linux `system-user` bridge. Do not
use `systemctl --user` for that migrated topology; `install.conf` identifies
it as `service_scope=system-user`.

Linux user service:

```bash
systemctl --user status arc-node
journalctl --user -u arc-node -f
systemctl --user restart arc-node
```

A user service is enabled for future logins. If it must start at boot before
that user logs in, an administrator can opt in explicitly:

```bash
sudo loginctl enable-linger "$USER"
```

macOS:

```bash
launchctl print "gui/$(id -u)/network.arc.node" \
  || launchctl print "user/$(id -u)/network.arc.node"
tail -f "$HOME/.arc/node.log"
```

Do not run the macOS installer through `sudo`; doing so would create the
LaunchAgent and private files for the wrong account, so the installer refuses.

### Ports and EC2/VPS firewalls

The RPC default is TCP `9944` bound only to `127.0.0.1`; the QUIC P2P default
is UDP `9945`. Custom `--port` and `--p2p-port` values persist in
`install.conf` and are reused by auto-update, but `--port` does not make RPC
public. Managed stake-zero community nodes are outbound-only by default, and
there is no supported installer option that binds unauthenticated RPC to every
interface. A future public-RPC mode requires a separate security review. A
cloud security group or host firewall must still allow any intended peer
traffic; peer connectivity can require outbound UDP.

Check local health on the configured RPC port:

```bash
curl --fail http://127.0.0.1:9944/health
```

Treat the JSON status literally. `ok` means the node's current liveness checks
pass; `degraded` means the process and RPC are reachable but one or more chain
readiness checks do not. The installer accepts both as proof that the new
binary booted, but it prints a warning for `degraded` and never calls that
state healthy.

### Troubleshooting and permissions

First identify which installation scope owns the node. Do not alternate
between a user install and a sudo/system install while trying random fixes:

```bash
# User scope
test -f "$HOME/.arc/install.conf" && sed -n '1,20p' "$HOME/.arc/install.conf"
systemctl --user --no-pager status arc-node

# System scope
sudo test -f /var/lib/arc-chain/install.conf \
  && sudo sed -n '1,20p' /var/lib/arc-chain/install.conf
sudo systemctl --no-pager status arc-node
```

`install.conf` contains paths, ports, and service scope, not private identity
material. Do not paste `identity/validator-key.json`, any legacy evidence,
process arguments, environment contents, or a recovery phrase into a support
channel. Do not use
`chmod -R 777`, `chown -R`, or delete the data directory to make an error go
away; those actions can weaken the identity boundary or destroy the evidence
needed to diagnose a failed recovery.

| Symptom | Safe check and action |
|---|---|
| `sudo authorization failed` | Install as the login user with `bash install.sh --version 0.8.32 --user-service`, or deliberately use `sudo bash install.sh --version 0.8.32 --system-service`. Do not mix the two scopes. |
| `No systemd user manager is reachable` over SSH | Use the explicit system service command above, or install with `--no-service` and run the printed command under your own supervisor. `sudo loginctl enable-linger "$USER"` is an optional administrator decision for a user service that must start before login. |
| Model file is unreadable | As the account that will run the node, use `test -r /absolute/path/to/model.gguf`. Move the model to a directory that account can traverse or correct only the specific file/directory ownership; do not make the model or identity world-writable. |
| Port is already in use | On Linux inspect `ss -ltnp` for RPC and `ss -lunp` for P2P, then choose unused explicit values with `--port` and `--p2p-port`. Do not kill an unidentified process. |
| Service starts but health is `degraded` | Read the matching user/system journal above, confirm peers and the selected genesis/checkpoint, and run `bash scripts/arc-diagnose.sh` from a reviewed checkout. `degraded` is not fixed by exposing RPC publicly or reusing an old WAL. |
| Update says no existing installation | Run the updater from the same install scope and exact install directory recorded in `install.conf`. Installs created with `--no-service` or `--no-auto-update` intentionally have no retained `arc-installer`; download, verify, and rerun `install.sh` manually. |
| Legacy adoption rejects a service or PID | Do not rename or weaken files to bypass the check. Confirm that the service is the unmodified v0.7 default, that both `arc-updater` units are present or absent together, that `node.pid` still names the live ARC process, and that `~/.arc` plus its ancestors are not symlinks or group/world writable. Stop and preserve an unrecognized custom layout for manual review. |
| Installer reports an incomplete release or checksum/signature failure | Stop. Confirm the exact v0.8.32 release contains every required platform asset and signed manifest. Never fall back to a desktop package, a moving URL, or an unsigned older binary. |

For a support report, share the operating system/architecture, release version,
service scope, redacted journal error, local `/health` response, and the output
of `scripts/arc-diagnose.sh`. That diagnostic intentionally excludes process
arguments and validator material and compares same-height hashes/state roots;
an advancing DAG round alone is not a healthy-chain result.

## Updates and rollback behavior

The optional daily systemd timer/LaunchAgent runs the checksummed installer
copy from the installed release. It resolves the latest immutable, non-draft,
non-prerelease release, requires its complete bundle for the installed platform,
refuses a version lower than the installed binary, verifies downloads, replaces
files atomically, restarts the same service scope, and checks the saved custom
RPC port. Before the first replacement it snapshots every managed binary, network
file, runner, install config, `worker-policy.conf`, identity file, service definition, and the active
and enabled service/timer state. A copy, service-manager, or health failure
restores that complete snapshot (or removes a newly introduced managed file)
and returns the service and updater timer to their prior state. Existing model
and chain-data contents are never replacement targets.

That transaction also catches an attempted unsafe in-place upgrade whose old
WAL lacks the network marker or has the wrong genesis hash. Rollback is not
state migration, so the operator must still select a fresh stake-zero data
directory or an approved validator checkpoint migration before retrying.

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

Those commands intentionally do not pin v0.8.32: update mode resolves the
newest complete release and refuses any downgrade. When the resolved release
matches the installed version, `--update-only` checks `worker-policy.conf`: if
the policy revision, running installer SHA-256, configured mode, model path, and
`run-arc-node` launcher already match—and any `auto` whole-model fallback still
does not qualify for partial shards—it exits as a no-op (`Already up to date`).
When `worker-policy.conf` is missing or stale, when pending automatic canonical
model preparation or a pre-guard observer/pre-scrub runner needs
reconciliation, or when an `auto` whole-model fallback now passes host-memory
and offline `--check-only` qualification, same-version `--update-only` verifies
the signed release manifest and reconciles the launcher policy in place
(promoting `auto` from `full` to `shard` when eligible). On an older
installation whose scheduled `arc-installer` predates
`worker-policy.conf`, the first scheduled update upgrades `arc-node` and
replaces `arc-installer` with the signed new installer, and the next scheduled
cycle (or manual `--update-only` run) reconciles the worker policy. `arc-installer`
is available only when the install kept both a managed service and auto-update
enabled; an install made with `--no-service` or `--no-auto-update` does not
install `arc-installer` and must be updated or reconciled by manually rerunning
a freshly downloaded and SHA-256-verified `install.sh`.

Pinning is deterministic and never means “nearest available version”:

```bash
bash install.sh --version 0.8.32
```

If `v0.8.32` lacks any required asset or checksum, installation fails with the
missing filename. If a newer version is already installed, the command refuses
to downgrade it.

## Windows Server manual verification

PowerShell does not use this Bash installer. Download these four files from
the same release and the allowed-signers file from the protected source tag:

- `arc-node-windows-x86_64.exe`
- `arc-cli-windows-x86_64.exe`
- `SHA256SUMS`
- `SHA256SUMS.sig`
- `release/arc-release-allowed-signers` from tag `v0.8.32`

Windows OpenSSH 8.1 or newer is required; `ssh -V` prints the installed
version. First use that client to authenticate the exact manifest, then compare
PowerShell's digest with the corresponding signed manifest line. The blocking
cross-OS preflight exercises this exact `cmd.exe` verification path on Windows
before the release tag is created:

```powershell
cmd.exe /d /c "ssh-keygen -Y verify -f arc-release-allowed-signers -I arc-release -n arc-release-manifest-v1 -s SHA256SUMS.sig < SHA256SUMS"
Get-FileHash .\arc-node-windows-x86_64.exe -Algorithm SHA256
Get-Content .\SHA256SUMS | Select-String 'arc-node-windows-x86_64.exe'
```

Run `arc-node-windows-x86_64.exe --help` to construct a service command for the
Windows service manager of your choice. The repository currently publishes the
binary but does not claim a supported automatic Windows Server service setup.

## Uninstall

```bash
# Remove service definitions and programs; preserve identity and chain data.
bash install.sh --uninstall

# System-service install:
sudo bash install.sh --uninstall --system-service

# Explicitly remove everything under the selected install directory.
bash install.sh --uninstall --purge
```

`--purge` is destructive, but it is intentionally narrow. A fresh installer
creates `.arc-chain-install-root` with the exact normalized install path.
Install, update, and every uninstall refuse a pre-existing directory without
that final marker; a pending adoption marker cannot authorize removal. Purge
revalidates the final marker's regular-file type, exact contents, owner, and
permissions immediately before recursion. Broad roots, path traversal, and
symlinked roots/markers are rejected. Purge removes only the marked install
root; a custom data directory outside it is preserved and reported. Back up
the identity first if the node address must be retained.
