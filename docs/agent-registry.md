# Native AgentRegistry

This implementation adds transaction family `AgentRegistry` (`0x29`) to the
existing Rust protocol. Its operation enum carries registration, manifest
update, memory checkpoint, fuel funding, call metering, owner renunciation,
and owner-controlled pause/resume. The legacy `RegisterAgent` (`0x09`) and
`CommunityInferenceReward` (`0x25`) wire layouts remain unchanged. This is a
protocol addition requiring a coordinated node upgrade before network use;
this PR does not deploy or activate nodes.

## Identity and commitments

Slugs are 3–40 ASCII bytes from `a-z0-9-`, compared exactly without Unicode,
case folding, or normalization. IDs are domain-separated BLAKE3 hashes of
slugs. A slug cannot be replaced, reclaimed, or deleted. The canonical URI
is `arc://<slug>`.

Records store the BLAKE3 digest of the owner's ML-DSA-65 public key, not the
full key. Each operation verifies its actual ML-DSA-65 signature, sender
address, transaction hash, nonce, registry chain domain, and any active
recovery domain. A cached `sig_verified` flag cannot bypass these checks.
The creator address remains fixed after renunciation for fee payouts.
An owned record's bincode encoding is 210–247 bytes, excluding its account,
storage key, transaction history, WAL, and per-call replay records.

`manifest_commitment` hashes length-delimited prompt, base-model and public-tool
bytes with a domain-separated BLAKE3 hash. Callers must agree on the exact
tool serialization. `memory_root` consumes an ordered list of BLAKE3 chunk
hashes, separates leaves and internal nodes, duplicates the final odd child,
and binds the leaf count in the final root. It also defines an empty root.
L1 stores signed commitments; it neither stores plaintext memory nor proves
that unavailable off-chain chunks exist.

## Transactions and accounting

Every registry operation costs 60,000 gas and requires at least one base unit
of transaction fee, credited to the existing fee treasury. Registration
requires at least 1 ARC of fuel. The wake threshold is 1 ARC. These constants
are consensus policy, not operator configuration. Fuel uses checked `u128`
arithmetic; individual transfers and account payouts use checked `u64`.

- `RegisterAgent` starts at version 1 and `Alive`. Markup defaults to 2,000 bps
  when omitted from JSON and is bounded to 0–10,000 bps.
- `UpdateAgentManifest` requires the owner and the current version, then
  increments that version with checked arithmetic.
- `CheckpointMemoryRoot` compares both the current manifest version and
  previous memory root. The owner can checkpoint directly. A worker instead
  consumes one exact-root authorization created by an owner-signed metered
  call. The authorization binds agent, job, worker, version and previous root.
- `FundAgentFuel` accepts any valid PQ sender's positive top-up. It wakes a
  hibernating agent at the threshold, preserving its memory and manifest.
  Funding does not resume a paused agent.
- `RenounceAgentOwner` sets the owner hash to `None` irreversibly. Manifest
  changes, owner-funded calls, pause changes and new owner authorizations then
  fail. Already-issued worker checkpoint authorizations remain usable once,
  provided their version and previous root still match. Public calls and
  permissionless funding remain available.
- `SetAgentPaused` is owner-only. Resume yields `Alive` at the wake threshold
  and `Hibernating` below it. Metering requires `Alive`.

## MeterAgentCall and existing rewards

The new payment is separate from the fixed treasury reward. It references a
committed successful `0x25` job marker and must match its worker and output
hash. Those markers survive transaction-body pruning. Existing `0x25`
validator proofs retain their legacy signature dependency; this feature does
not migrate consensus or claim that old proofs became post-quantum.

The caller and the worker both authorize the complete new payment terms with
ML-DSA-65, including agent, version, job, output, worker, creator, price,
payment source and optional checkpoint authorization. Worker authorization
also binds the caller's nonce, transaction fee, gas limit and recovery domain.
This prevents another payer from redirecting a known job to an unrelated
agent. Each job can be metered once globally. There is no inferred price or
token-count measurement in `0x25`: `worker_fee_units` is the exact agreed base
price signed by both parties.

For base price `W` and markup `B`:

```
markup = floor(W * B / 10000)
total = W + markup
worker = W
fuel = floor(markup * 3 / 4)
creator = markup - fuel
```

At the default markup, a base price of 100 pays 100 to the worker, 15 to
fuel and 5 to the creator, charging 120 total. Rounding residue goes to the
creator. Checked arithmetic and staged account updates preserve conservation
even when payer, worker and creator addresses coincide.

`Caller` debits the transaction signer and increments `public_calls_total`.
`OwnerFuel` requires the owner and debits the agent tank instead; the signer
still pays the transaction fee. Both modes apply the same split and refill.
A resulting zero tank becomes `Hibernating`, without deleting any state.
Only the owner may include a worker checkpoint authorization in either mode.
The worker may receive both the existing treasury reward and this separately
authorized payment; the new transaction never debits the reward treasury.

## Persistence and execution

Record and call metadata live in a reserved account namespace. Each account
commits its bounded metadata via `storage_root`; checkpoint adoption verifies
these commitments. Slug uniqueness derives from the record address. Every
successful transition writes one appended WAL operation containing all
account and storage changes. Validation failure publishes no balances,
metadata, nonce or WAL entries. WAL restart and durable snapshot restore retain
records and replay protections.

Parallel access sets include registry records, job markers, call markers,
sender, worker, creator and fee treasury. Direct speculative pipeline
execution refuses registry operations; normal block execution and the
existing protocol-v3 admission path support them. Existing private
native-inference-only chains retain their admission restrictions.

## Read-only RPC

- `GET /agent/registry?limit=50&cursor=<opaque cursor>` returns `agents` and
  `next_cursor`. Limits are 1–100. Ordering is by committed record address;
  the cursor is exclusive. Pagination scans the account map using bounded
  candidate memory and does not pin a historical snapshot across requests.
- `GET /agent/<slug_or_id>` returns one record, its canonical URI and creator
  address. IDs and hashes are hexadecimal; fuel, version and total calls are
  decimal strings to preserve integer precision in JavaScript clients.
- The collection path reserves `/agent/registry`; an agent with the slug
  `registry` remains available by its ID.
- Unknown agents return 404, malformed input returns 400, and invalid committed
  metadata returns 500. Neither endpoint mutates state. POST is unsupported.

Submit signed registry transactions through the existing generic signed
transaction ingress. Client builders can use `worker_authorization_hash` to
sign the metering terms before applying the outer caller signature.
