# Getting Started with ARC Node

> **Release and deployment status (2026-12-02):** v0.8.32 is the latest
> published modern release (published `2026-12-02T06:02:29Z`, GitHub release ID
> `465880401`, author `github-actions[bot]`, 30 immutable non-global `Latest`
> assets, explicit release run `46809556914/1` with 27 required jobs succeeded
> and 1 expected skipped draft-cleanup job, separate default tag-push run
> `46809525551` failed closed as expected); it shipped under
> `existing-recovered-chain-update-v1` (`SHA256SUMS` SHA-256
> `86c109d975a96e29ac1e43cc0170eb504618914edd614483474e7fc602449c53`,
> `SHA256SUMS.sig` SHA-256
> `ecf4b5fd359ca69789e3e216b531ed2132e55be722b80b883016e446fbe824ff`, update
> attestation SHA-256
> `093daf086cd600ed5afedd909a9c4164980341718256cdd2862be10210e54d0b`, and
> unchanged installer SHA-256
> `dad2d2499dc707ee15bb578d6cad7ace68ba3fc9d56fe8ac7ef7a7e09d361e44`). All six
> live public test network validators upgraded and independently finalized on exact
> v0.8.32 (`72d09e128bda379d91c75d6d70980eba13d34bab`, Linux x86_64 binary
> SHA-256 `0ffef56354abc2dcdb4bfe0dda8c27a95a9d7d6488f8fca78faf603c169340a3`;
> preflight run `46758791889/1` passed all 22 jobs and protected handoff run
> `46809049738/1` passed with artifact `15570247819` / digest
> `sha256:5f767ba0027af1d5ddd845f05ca5b708aa9c276fcbc27901b0da24fd49ec4d34`), so
> live validators no longer run v0.8.26, v0.8.30, or v0.8.31. Historical
> immutable tags v0.8.30 (`d7752d719dc4c4678ffc6b39f3c46adb23c352be`, explicit
> release run `46677060581` failed on `sdks/typescript` devDependency
> `cross-spawn` `7.0.6` / `GHSA-ghv9-86vm-4v8m`) and v0.8.31
> (`08b2a272e130c4c96ee00332c6e797e74dca21c0`, binary SHA-256
> `62cb44b2bf6fb5ec6f35db28995349652616f24482bb0092e57a7f674708d6a9`, explicit
> release run `46745638867/1` / `release-quality` job `142994948004` failed on
> `sdks/typescript` dev `minimatch` `11.0.1` / `GHSA-cf2h-pxjq-68xw` high and
> `GHSA-c859-jr93-m5j4` moderate; separate default tag-push run `46745623678`
> failed closed as expected) remain fixed and not published. GitHub's global
> `Latest` remains legacy bridge v0.7.15 (release ID `463811451`, 7 assets),
> which still pins published v0.8.29 (`380d83ca34a433da9775ff427afc8311229a21d4`,
> historical `desktop-update-existing-validators-v1` profile against an attested
> validator baseline of v0.8.26 at publication). Next legacy bridge candidate
> v0.7.16 pins published v0.8.32 in source and is not yet qualified, published,
> or global `Latest`; both historical (v0.7.14) and direct (v0.7.15) native
> qualification, signed handoff (`desktop_tag=v0.8.32`), non-`Latest`
> publication, and both non-`Latest` published-asset canaries
> (`published-canary-linux` and `published-canary-v0715-linux`) are required
> before promoting v0.7.16 to `Latest`. As observed on 2026-12-02
> (05:48–05:49 UTC across all six validator registries), live community
> inventory is 6 registered worker identities (4 eligible whole workers and 2
> ready partial workers covering `[0,6)` and `[6,12)`, with 4 ranges missing:
> `[12,17)`, `[17,22)`, `[22,27)`, `[27,32)`); the independent physical operator
> count is unknown, multi-worker partial-shard rewards remain disabled,
> publication does not prove installed-node uptake, there is no complete
> six-range community pipeline or 100-operator claim, and validators, fixtures,
> simulations, CI runners, temporary VMs/downloads, native cohort records, and
> historical 12-temporary-worker benchmarks are not operators. The v0.8.32
> update profile refuses legacy v0.7 migration.

> **Status (2026-11-02):** v0.8.16 was released on 2026-10-27. On 2026-10-31
> at 03:23 UTC, all six validators reported v0.8.16 and returned the same
> block hash and state root at height 14,743,000, so the public seeds are no
> longer split. Rewards are paid in testnet ARC, which has no monetary value.
> The 2026-08-31 notice below is kept as a dated record and is superseded by
> this status.

> **Superseded by the status above.**
>
> **Source-freeze recovery notice (2026-08-31; tag-stable):** At this review
> cutoff, v0.8.0 was an unreleased recovery candidate, public v0.7.11 was
> desktop-only, and the public seeds still ran older split/stalled chain state.
> This is historical status, not a live probe. This guide predates that
> recovery and is not proof that community work or rewards are live. For an
> SSH/VPS node use [`HEADLESS_INSTALL.md`](HEADLESS_INSTALL.md), and do not
> record an earnings walkthrough unless signed evidence proves
> [`VALIDATOR-FLEET-ROLLOUT.md`](VALIDATOR-FLEET-ROLLOUT.md) is complete.

You downloaded a published ARC desktop package. Now what?

This historical GUI tour explains the controls; it does not promise a first
earned token. Reading time: ~5 minutes. Hands-on time: ~3 minutes.

---

## 1. Install

### macOS

1. Open the `.dmg` you downloaded.
2. Drag **ARC Node** into your Applications folder.
3. Eject the `.dmg`.
4. Open **Applications → ARC Node** for the first time.
5. macOS blocks the first launch because early releases are not notarized by
   Apple. Approve it once; after that, double-clicking works normally.
   - **macOS 15 Sequoia and later:** macOS says *"ARC Node" Not Opened*. Click
     **Done**, then open Apple menu → **System Settings** → **Privacy &
     Security**, scroll to **Security**, and click **Open Anyway** next to
     *"ARC Node" was blocked to protect your Mac*. Enter your login password,
     then click **Open Anyway** in the dialog that follows. The button appears
     for about an hour after the blocked launch; if it is missing, double-click
     ARC Node again first. The right-click → **Open** shortcut no longer works
     on macOS 15.
   - **macOS 14 Sonoma and earlier:** right-click (or Control-click) ARC Node in
     Applications, choose **Open**, then click **Open** in the dialog.

> **Got *"ARC Node is damaged and can't be opened. You should move it to the Trash"* instead?**
> That's the same Gatekeeper rejection in disguise — it isn't actually damaged, provided the `.dmg` matched the release's `SHA256SUMS`. macOS just refuses to verify a signature that doesn't exist on early builds, and usually offers no **Open Anyway** button for this message. Two fixes:
>
> - **Easy:** open Terminal and run `xattr -cr "/Applications/ARC Node.app"`, then double-click ARC Node again. The command strips the quarantine flag macOS adds to anything downloaded from a browser.
> - **Or:** delete the .app, re-download the .dmg, check it against `SHA256SUMS`, and repeat steps 1–5 for your macOS version.
>
> Permanent fix is on the roadmap — once the project is signed + notarized with an Apple Developer ID, this dialog goes away for everyone.

> **Apple Silicon vs Intel?** Apple menu → *About This Mac*. If the chip name
> starts with “Apple,” use the Apple Silicon `.dmg`; if it says “Intel,” use the
> Intel `.dmg`.

### Windows x86_64 candidate package

The release gate builds and packages on GitHub's `windows-latest` runner. It
does not yet establish a Windows 10/11 compatibility floor; claim a specific
Windows version only after a release-blocking runtime test covers it.

1. Run the `.exe` you downloaded.
2. Windows SmartScreen may say *"Windows protected your PC"*. That's normal for early releases.
   - Click **More info**.
   - Click **Run anyway**.
3. The installer launches. Click **Next → Install → Finish**.
4. ARC Node opens automatically.

### Linux (Ubuntu / Debian)

Use the normalized desktop asset name from the
[v0.8.32 release](https://github.com/FerrumVir/arc-chain/releases/tag/v0.8.32):

```bash
sudo apt install ./arc-desktop-linux-x86_64.deb
arc-desktop
```

### Linux (Fedora / RHEL)

```bash
sudo rpm -i ./arc-desktop-linux-x86_64.rpm
arc-desktop
```

### Linux (any distro, AppImage)

```bash
chmod +x ./arc-desktop-linux-x86_64.AppImage
./arc-desktop-linux-x86_64.AppImage
```

---

## 2. First-launch onboarding (4 short screens)

When ARC Node opens for the first time, you'll see a four-screen welcome flow.

### Screen 1: Welcome

Brief overview. Click **Continue**.

### Screen 2: Identity

ARC Node generates a fresh **BIP-39 seed phrase** (12 words) and the current
64-hex-character ARC address derived from its Ed25519 public key.

> **Save the seed phrase offline or in a trusted password manager.** Do not take
> a screenshot, paste it into chat, or store it in an unencrypted note. You'll
> need it if you ever reinstall or move to a new machine.

The seed phrase is stored in the native app's private local `store.json` for
backup/restoration and to verify or recreate the persistent Ed25519 keyfile.
The node receives only that keyfile path—never the phrase in argv,
environment, or logs. The phrase is excluded from frontend `localStorage` and
is never sent to a server by the identity flow. The app-data directory and
store are owner-validated through open handles (`0700`/`0600` on Unix; a
protected current-user/SYSTEM/Administrators DACL on Windows), and writes are
atomic/no-follow. v0.8.32 does not yet use an OS keychain. Save a separate
offline backup: ARC Node has no “forgot password” recovery.

Click **Continue**.

### Screen 3: Share your computer's spare power

This screen says what contributing compute does and has one switch,
**Contribute compute**. It starts on when the computer meets the app's memory
requirement for the exact network model (the model is marked **Recommended**)
and off otherwise. Skip turns it off too.

- **On (worker candidate)**: ARC Node uses up to a quarter of the processor
  cores for AI jobs, at low operating-system priority so your own apps come
  first, and about 8 GB of memory while it is ready for jobs. It keeps running
  on battery, and it keeps running after you close the window (ARC stays in the
  menu bar or system tray) until you quit ARC from there. The node can
  advertise compute only after the complete artifact loads. It is eligible only
  for requests carrying that exact artifact ID. This does not guarantee peers,
  assignment, verification, or payment.
- **Off (observer/router)**: no local model execution. It can still query the
  selected coordinator and follow whatever chain services the approved rollout
  enables.

You can change either answer later: **Settings → Contribute compute** turns it
on or off (off stops ARC jobs and frees that memory), and **Settings → Compute
contribution** sets how many cores jobs may use. Click **Continue**.

Since v0.8.29 (including v0.8.32), an existing eligible installation that has no saved compute opt-out
is enrolled automatically at startup without the earlier upgrade opt-in dialog:
it verifies or prepares the pinned canonical model in the background and selects
partial-shard worker mode when host memory and offline admission qualify. An
explicit saved opt-out remains off, a manually stopped node stays stopped, and
you can change the choice at any time in **Settings → Contribute compute**.

### Screen 4: Launch

Review the summary, then click **Start my node**. The app downloads the node
build, starts the process, and attempts a configured coordinator connection.
With Contribute compute on, it then downloads the model in the background and
restarts the node as a worker once the model is verified; setup does not wait
for that download. A model chosen on a computer below the memory requirement
downloads before the node starts instead. It does **not** silently request
faucet credit; use the Wallet screen's explicit **Claim from faucet** action
after onboarding if you want testnet ARC. Startup and connectivity are reported
separately.

If the node can't start, setup doesn't stop there: click **Continue to ARC**
(or **Try again**). ARC opens on Home, and the one-line node strip at the top
says what the node needs and offers its one fix.

---

## 3. What happens next

After setup:

- ARC opens on Home, **Ask ARC**: the chat, which answers from the network
  even while your node is off, blocked, starting or updating. The strip above
  it says what your node is doing in one sentence, with one button when there
  is something to do (Start node, Restart ARC, Update ARC).
- The Dashboard distinguishes a running process from peer connectivity and
  selected-host chain health. Do not treat a `live` health string or advancing
  DAG round as proof of block production or cross-seed agreement.
- The **Network** tab attributes every chain number to one selected host and
  intentionally does not blend hosts into one number. The public seeds were
  divergent at the 2026-08-31 source freeze; on 2026-10-31 all six validators
  returned the same block hash and state root at height 14,743,000.
- The tray icon (🟣 dot, top-right of your menu bar / system tray) tells you
  the desktop process is present when the window is closed. Use Dashboard health
  and peer fields to check the node process and network state separately.
- If **Start node on app launch** is enabled and the OS login item is actually
  registered, ARC opens and starts the process after login. Settings reports
  the config flag and registration separately.

**Close the window any time.** The node keeps running in the tray. Closing the window does not stop the node. To actually stop, click the tray icon → **Quit**.

---

## 4. Try the features

### Run an AI inference

1. Open **Ask ARC**, the first item in the sidebar (ARC opens there).
2. Type a prompt. Example: `What is the capital of France?`
3. Click **Ask**.

The result states which host says it served the request and exactly what
agreement evidence came back. A raw `InferenceAttestation` (`0x16`) is only a
computation claim; even a successful mined `0x16` receipt is not a worker
payment.

One click may perform body-free readiness checks against more than one origin,
but it selects one coordinator and sends at most one inference POST. If that
POST times out, resets, returns an error, or has a malformed response, the app
reports an ambiguous possibly-settled outcome and does not replay the prompt on
another route. Check the job or transaction evidence before trying again.

4. If the selected path succeeds, the response can include output, input/output
   commitments, route metadata, and a claim transaction hash. Each field is
   reported independently. A missing `tx_hash`, a host-reported agreement
   summary, or an HTTP success must not be upgraded into proof of mining,
   independent signatures, community assignment, or payment.

**How long this took in the historical public-path sample.** The old path was
roughly **10 seconds per token**, so a 16-token response often took **1–3
minutes**. One cold run spent 14.5 s and 16.5 s on two individual ranges. These
are dated observations, not a latency promise for the recovery candidate.
Millisecond figures in the README are single-node local measurements. A fast
repeat can be a cache hit rather than recomputation; inspect the returned
evidence instead of inferring it from timing.

**About that `tx_hash`.** In the legacy public-fleet snapshot observed on
2026-08-17 and rechecked during the 2026-08-26 recovery audit, the attestation
entered the mempool while four of six seeds had not sealed a block in about six
days. Looking it up returned `block_height: null`. That is dated public-v2
evidence, not a promise about the recovery candidate or a bug in your node.

**Prompt quality.** The INT16 engine on this build degrades badly on some
prompts. Prompts phrased as `Explain <topic>` reliably return newline spam.
`What is …?` and `How does … work?` phrasings behave. See
`INFERENCE_DETERMINISM.md` for the underlying quantization defect.

### Claim from the testnet faucet

1. Click the **Wallet** tab.
2. Click **Claim from faucet** (top right).
3. Read the returned transaction status, then verify a successful mined receipt
   and the balance on the same selected host. A submitted or pending claim is
   not yet a balance change.

The Aug 17 public endpoint reported a **60-second cooldown** and a 10,000 ARC
testnet claim amount. Treat those as host-reported snapshot values and check the
selected host before quoting them:

```bash
curl http://140.82.16.112:9090/faucet/status
# {"claim_amount":10000,"rate_limit_secs":60,...}
```

This is testnet ARC — no real-world value.

> **Read your balance from one seed only.** In that public-v2 snapshot, the six
> seeds were independent chains, not replicas. A faucet credit on one seed does not appear on
> another, so a balance that "disappears" is almost always a different seed
> answering, not a lost transaction.

### See your earnings

1. Click the **Earnings** tab.
2. Treat only a successful mined `CommunityInferenceReward` (`0x25`) receipt as
   payment. Raw `0x16` rows are shown separately as unpaid inference claims.

v0.8.16 configures 2.5 testnet ARC per successful `0x25` receipt, but
issuance also requires exact-artifact work assignment, authenticated
recomputation, a signed worker certificate, active genesis protocol
activation, validator approval collection, strict greater-than-two-thirds
identity and active-stake approval, a funded treasury, and successful block
inclusion. With six equally staked validators, five must
approve. Approval collection is implemented, and the checkpoint-bound
recovered genesis schedules activation at block 137146. If any requirement is
missing, issuance fails closed and the app shows no forward reward projection.

The v2 seeds that ran before v0.8.16 exposed legacy count × constant display arithmetic. That
does not reconcile to payment and must not be described as earnings. The Aug 26
read-only snapshot showed community `total_work_completed: 0` across all
workers and no successful community reward receipt.

### Check the legacy diagnostic dashboard

The old v2 dashboard at <http://140.82.16.112:3200> is a legacy diagnostic
view, not the corrected product surface and not proof that the fleet is one
healthy chain. On Aug 26, all six reachable seeds returned different block
hashes and state roots at the same audited height. Pin one source, show its
version and block age, and stop any reward demo if the common-height fork
warning appears.

### Verify a block, transaction, or reward in the explorer

The corrected static explorer is built but is not yet a supported public
service. It stays in maintenance mode until its live gates pass, rather than
inventing a canonical chain.

After a proven cutover, **Canonical timeline** retains blocks `0..H` from the
signed checkpoint and continues with the exact parent-linked v3 block at
`H+1`. Search a reward transaction from the same selected host and require a
successful mined `0x25` receipt. Explicit alternate-source views remain
labelled non-canonical and are never added into balances, earnings, or the
canonical history. Until that recovered configuration is published, there is
no supported explorer URL to use in a walkthrough.

---

## 5. Common questions

**Does ARC Node use GPU?**

A GPU is optional. The candidate's blocking cross-architecture known-answer
test covers the CPU I8/I16 whole-model and three-way-shard paths on ARM and x86.
It does not yet prove a GPU backend or production 7B GGUF, so do not claim
cross-GPU bit identity from the current test gate.

**How much will I earn?**

No amount is guaranteed. Testnet ARC has no monetary value. The Earnings tab
shows a forward figure only when the selected coordinator confirms reward
protocol and approval readiness and has enough successful mined `0x25` history
to measure an address-specific rate. Hardware size is not a reward multiplier.

**Will it slow down my computer?**

Measure this on your own machine; the app does not promise a universal CPU
figure. An observer needs no model. The current full-model worker target is
about 4 GB on disk, and a node with the model loaded holds about 8 GB of memory
while it is ready for jobs.
The release has not established a minimum-RAM figure; prove a complete model
load and inference on the target host while leaving OS and chain headroom. The
node starts at low operating-system priority, so your own apps get the
processor first when it is busy, and it keeps running on battery; this release
has no rule that pauses it for idle time, heat, or free memory. **Settings →
Compute contribution** controls the worker thread ceiling, not a reward
multiplier. A setup that turns compute on starts that ceiling at a quarter of
the logical cores (at least one); an install that already has a ceiling keeps
it.

**How do I update?**

When **Check for app updates automatically** is on, ARC checks shortly after
startup and every 24 hours. Since v0.8.14, **Install signed app updates
automatically when idle** is also on by default: ARC downloads a signed update
in the background, installs it when no jobs are running, and restarts. v0.8.14
turned it on once for desktops that had it off; turn it off in Settings to
confirm each install yourself, and that choice is kept. On macOS, keep ARC
Node in your Applications folder and open it from there: since v0.8.16, ARC
defers an update it can't apply where it runs (the mounted `.dmg`, the folder
it was downloaded to, or another drive) and asks you to drag ARC Node into
Applications. The macOS, Windows NSIS,
and Linux AppImage builds consume the signed Tauri
`latest.json` manifest. The updater refuses an artifact whose signature does
not match the public key pinned in `desktop/src-tauri/tauri.conf.json`. Linux
`.deb` and `.rpm` installs remain owned by their package managers, so update
those by downloading and installing the new package; the app must not overwrite
package-managed files. Headless/server updates are separate and documented in
[`HEADLESS_INSTALL.md`](HEADLESS_INSTALL.md).

**How do I uninstall?**

- **macOS**: drag ARC Node from Applications to Trash. Then `~/Library/LaunchAgents/ARC Node.plist` and `~/Library/Application Support/network.arc.desktop/`.
- **Windows**: Settings → Apps → ARC Node → Uninstall.
- **Linux**: `sudo apt remove arc-desktop` (or rpm equivalent), then `~/.config/network.arc.desktop/`.

Keep the recovery phrase you saved during setup. The native app retains it in
its private local store for backup/restoration and keyfile verification; the
node restarts from its persistent private Ed25519 keyfile and never receives
the phrase. The local phrase copy is not a substitute for an offline backup
and is removed if you delete the app-data directory. Do not reset or uninstall
until you have verified your backup.

**Where do I get help or report bugs?**

Ask in the ARC community on [Discord](https://discord.com/invite/arcreactorai)
or [Telegram](https://t.me/JoinTheARC). To report a reproducible bug, open a
GitHub issue: <https://github.com/FerrumVir/arc-chain/issues>. Never post your
12-word recovery phrase or a private key in a chat or an issue.

---

## 6. Want to go deeper?

- **Run from CLI instead of the desktop app?** Use the current
  [headless/server guide](HEADLESS_INSTALL.md); archived command-line demos are
  not installation instructions.
- **Inspect a past attestation from a reviewed checkout?** Run `ARC_COORDINATOR=http://127.0.0.1:9944 bash scripts/arc-verify.sh --latest` from the repository root against a controlled candidate. Its hash comparison is not payment proof or exact-artifact recomputation unless that coordinator supplies those fields.
- **Read the paper:** *On the Foundations of Trustworthy Artificial Intelligence* (in the repo root).
- **Architecture deep-dive:** [ARCHITECTURE.md](../ARCHITECTURE.md).

Welcome to ARC.
