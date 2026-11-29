# ARC provenance and upstream arithmetic backport

This directory contains all 63 regular files from the crates.io source archive
`curve25519-dalek` 4.1.3, plus this provenance document. Its canonical input is
`https://static.crates.io/crates/curve25519-dalek/curve25519-dalek-4.1.3.crate`.
The archive SHA-256 is `97fb8b7c4503de7d6ae7b42ab72a5a59857b4c937ec27a3d4539dba95b5ab2be`.
The archive's `.cargo_vcs_info.json` identifies upstream commit
`5312a0311ec40df95be953eacfa8a11b9a34bc54`.

ARC backports the arithmetic correction from upstream
[PR 933](https://github.com/dalek-cryptography/curve25519-dalek/pull/933), merge commit
`a2279ee75389421eac1b9bb31930b9ffa05b4225`, for
[RUSTSEC-2026-0620](https://rustsec.org/advisories/RUSTSEC-2026-0620.html).
The advisory was published on 29 November 2026. The upstream 5.1.0 fix computes
`p_times(32)`. The 4.1.3 backport uses the identical two limb values directly:
`32 * (2^51 - 19) = 72057594037927328` and
`32 * (2^51 - 1) = 72057594037927904`.

Only two archive files change: the two constants in IFMA `negate_lazy` and the
existing Edwards arithmetic diagram's three `16p` labels to `32p`.
No public API, dependency requirement, backend selection, signature format,
serialization, or quorum rule changes. This repairs previously incorrect IFMA
arithmetic; it does not assert identical results for inputs that triggered the
upstream bug. All other upstream bytes, including licenses, are unchanged.
No advisory is suppressed in `deny.toml`. Registry-shadow auditing retains the
upstream package identity and accepts this specific finding only alongside the
source reconstruction contract; unexpected findings still fail closed.

Tree hashes sort archive-member paths and hash the concatenation of
`<file-sha256><two spaces><relative-path><newline>`. This document is excluded.

| Input | SHA-256 |
| --- | --- |
| Canonical archive-member tree | `4743e7c6445ec35375ccb69108bff0647e5ff642d8a59cb802770d502211f67e` |
| Patched archive-member tree | `02bfb993eff92b7949079e588d39e00eb48a0a55f205e901400cb849bce7d2d7` |
| Canonical IFMA field source | `e78789524cad9bdb4be2da87970da0a7852eb823c18a08df54f68683e69e4c0f` |
| Patched IFMA field source | `da01aa2645a2759334264fcf5561eccebf5483d170efc94807b2ce27f3d7d8ce` |
| Canonical IFMA Edwards source | `84ca8c236dafe186599294dfbd5fc00f3961b7a631e4add1946c9b1d97aee3cb` |
| Patched IFMA Edwards source | `849c7b25f11a3dfd19d8dc43891cdef5ca88108e2702318643b5e56dbb436b3d` |
| Unchanged Cargo.toml | `ef9a2ca89de6eb3e09adf27478df06d246f27ee025150241e847aff26d78129d` |
| Unchanged LICENSE | `cca0bd3c4fcdba74145ef9d49c62337e2c9fbf9368288f11d0547f1b0273219f` |

The ARC cryptographic regression pins the upstream three-point Edwards example
and its fixed compressed answer. Cross-platform and an IFMA-capable negative
control must pass before release. Vendoring this source alone is not evidence
of successful execution or deployment.
