# Keeper on vendored pqseal v1 (item 4b) — evidence

Scope: `tools/keeper` only. README seal wording is unchanged; it moves from "planned" to "hybrid" only after this merges.

## What changed

- `src/pqseal.rs`: the four design functions (`keygen`, `seal(to, pt, aad)`, `open(sk, env, aad)`, `detect`) and envelope `"PQS" | 0x01 | enc (1120 B) | ct || tag`.
  - KEM: X-Wing (ML-KEM-768 + X25519) from `x-wing =0.1.1`, inside the private `kem` module. Decapsulation rejects non-contributory X25519 shares.
  - KDF: HKDF-SHA256, no salt, `info = "PQS" | 0x01 | enc`, 44 bytes out (AES key 32 + nonce 12).
  - AEAD: AES-256-GCM, `aad = "PQS" | 0x01 | caller aad`.
  - Every open failure is `Error::Open`.
- Caller AAD: `keeper/secret/v1:<name>` for named secrets, `keeper/canary/v1` for the canary.
- X-Wing key: the 32-byte seed is derived from root R, `HKDF-SHA256(salt none, ikm R, info "keeper/x-wing-seed/v1")`, on every use. No key file is stored. The public key is derived from the seed on every seal and never read from disk. Safety argument below.
- Pinned: `x-wing =0.1.1`, `ml-kem =0.3.4`, `aes =0.8.4` (zeroize), `aes-gcm =0.10.3` (zeroize), `hkdf =0.12.4`, `sha2 =0.10.9`.

## Key derivation (no key file)

`seed = HKDF-SHA256(salt = none, ikm = R, info = "keeper/x-wing-seed/v1")`, 32 bytes, computed on every use and never stored. Nothing is written to `pq/` by this release, so there is no file to lose and escrow recovery of R covers every envelope.

Why this is safe:
- **Entropy:** R is 32 bytes from the OS-seeded CSPRNG at `init` (`generate_root`, the only place R is created). That is a uniform 256-bit key, which is what HKDF extract needs.
- **Independence and domain separation:** extract-and-expand with a unique info label gives an output that is computationally independent of R and of any other HKDF output.
- **No label collision.** Every use of R in `tools/keeper`:
  - Shamir split (`shamir_split`): R is the polynomial constant term. No hash is involved.
  - Legacy root wrap (`seal_under_root` and `open_under_root`): R is the AES-256-GCM key for `pq/decapsulation.seed.wrap.json` only. A different primitive, and nothing writes it now.
  - Every other `Hkdf` call takes a different input: device share (ikm is the machine fingerprint), YubiKey share (ikm is the response plus the challenge), the legacy ML-KEM payload key (ikm is the KEM secret), and the mock YubiKey (ikm is a test seed). Each has its own salt and info. No HMAC, scrypt or other call takes R.
  - Residual note: R is used both as a direct AES key (legacy files) and as HKDF input. These are different algorithms with no known related-key interaction; the legacy use is retired.
- **Seed compromise does not reveal R:** HKDF-SHA256 is one-way, so the seed does not give back R, the shares, the escrow or any factor.
- **No new trust:** anyone who can reconstruct R could already unwrap the old seed. The derived key is available to exactly the same parties.
- **Escrow format:** unchanged. R, the shares and the escrow file are byte for byte as before, so no redistribution is needed (laws 7–10 hold).
- **Cost:** R must stay fixed for a vault's life. `rebind`, `change_passphrase` and `reset_passphrase_with_escrow` all keep R (tested by `rebind_keeps_xwing_key_reachable`). If R rotation is ever added, it must reseal every envelope first.
- **Unmerged leftovers:** an earlier revision of this branch wrote `pq/x-wing.seed.wrap.json`. Nothing shipped, so the file is ignored (`losing_key_files_never_breaks_or_remints` plants one and shows it has no effect).

Route 2 (refuse to mint when envelopes exist, and report a missing file in status and drill) was not needed: there is no key file to mint or lose.

## Migration

```mermaid
flowchart LR
  R[read file] --> P{path}
  P -->|".pqs / canary.pqs"| M{PQS magic?}
  M -->|yes| N[pqseal open, key derived from R]
  M -->|no| F[refuse]
  P -->|".sealed.json"| J{PQS magic?}
  J -->|no| L[ML-KEM-768 v2 open]
  J -->|yes| F
  W[any put] --> S[reseal each legacy blob]
  S --> V[write .pqs atomically, open it back]
  V -->|same bytes| X[remove legacy file]
  V -->|fails| Y[keep legacy file]
```

- Reads never migrate.
- The first write (`put`, any unlock path) reseals every legacy secret and the canary. A legacy file is removed only after an envelope for the same name opens (just written, or already present from an interrupted earlier run). A blob that fails stays where it is, and `sealAlgorithm` in meta keeps its old value until none are left.
- Format is strict by path: a `.pqs` file or `canary.pqs` without the magic is refused (the downgrade forgery), and a `.sealed.json` file holding an envelope is refused.
- `secrets/<name>.pqs` wins over `secrets/<name>.sealed.json`.
- The old ML-KEM seed wrap and encapsulation key stay on disk, only for opening legacy blobs. Nothing writes legacy blobs now: the legacy seal is test-only.
- Planting a legacy `NAME.sealed.json` after deleting the `.pqs` still opens with no name binding. This stays a follow-up until the legacy reader is removed or the cutoff state is authenticated under R.
- YubiKey: no factor or threshold logic changed. `effective_threshold` still floors k at 2, so the YubiKey share is never enough on its own.

## Dependencies and audit

`ml-kem` moves from `=0.3.2` to `=0.3.4` (0.3.3 and 0.3.4 fix secret-dependent CBD lookups, reduction hardening and zeroization). The lock moves `ctutils` 0.4.2 to 0.4.8, which clears RUSTSEC-2026-0385; `rustix` 1.1.4 to 1.1.6 (dev-only, through `tempfile`) clears RUSTSEC-2026-0486.

```
$ cargo audit        # cargo-audit 0.23.0, 1617 advisories loaded
Scanning Cargo.lock for vulnerabilities (120 crate dependencies)
(no vulnerabilities, no warnings)
```

The X-Wing draft-06 vectors and the envelope known-answer test pass unchanged on `ml-kem` 0.3.4, so the output is byte-identical.

Final `src/pqseal.rs` sha256 (the Ensembly copy must match it byte for byte): `6f178a0407537bf11e3fd20c5ae57aa004594874ce7cd8d4a15bcfc614d392e5`. Its data files are unchanged: `src/pqseal/envelope-v1-kat.hex` `f641f164e4ff3a89a31207c42eb976bf5b7137857151721270c323e398efc993`, `src/pqseal/xwing-draft06-vectors.json` `a8726596f4c7629590f727b1bbeb483f6932292fbf5fd85c9cbb803190014f00`. The earlier `d7df0a18…` bytes are superseded: doc comments removed, items `pub(crate)`, and `keygen`, `PublicKey::from_bytes`, `PublicKey::as_bytes`, `SecretKey::as_bytes` and the KEM `generate` and `public_is_valid` are `#[cfg(test)]`.

## Lints, dead code and unused dependencies (BeautifulRust rule)

- `tools/keeper/Cargo.toml` has a `[lints]` table: `dead_code = "deny"`, `unused = "deny"`, `clippy::allow_attributes = "deny"`, plus the BeautifulRust `lints.toml` set. `clippy.toml` is the BeautifulRust one. `rust-version = "1.85"` (needed by `x-wing`).
- `tools/keeper/scripts/check-lints.sh`, run by the keeper CI job, does three things: `cargo clippy --all-targets --all-features -- -D warnings`; a multi-line grep that fails on any `#[allow]` and on `#[expect]` or `#[warn]` naming `dead_code` or `unused*` (outer, inner `#![..]` and `cfg_attr` forms); and `cargo machete --with-metadata` (0.10.1), which also covers dev-dependencies.
- Dead code was deleted, not silenced. Only `cli` is `pub` in `lib.rs`; every other module is private, so rustc reports unused items (with `pub` modules it reports none). That surfaced 30 dead items; items nothing uses were deleted, items only tests use are `#[cfg(test)]`. Deleted: `unlock_yubi_passphrase`, `crypto::DEFAULT_K` and `DEFAULT_N`, the knowledge factor (`Confirmation::Knowledge`, `ShareRole::Knowledge`, its seal, open and key functions, blob path and file helpers), the `PublicIp` and `GeoIp` confirmations with `IpTrustForbidden` (an IP can no longer be expressed as a confirmation), `load_offline_share`, `read_escrow`, `write_canary`, `read_canary`, `write_secret`, `read_secret`, `write_pq_ek`, `read_pq_ek`, `write_pq_dk_wrap`, `PqEncapsulationKey`, `MockYubi::from_secret_bytes`, `YubiSealed`, `yubi_blob_as_generic_note`. Test-only: `recover_with_confirmations`, `seal_under_root`, `fingerprint_from_components`, `Paths::pq_ek`, and in pqseal `keygen`, `PublicKey::from_bytes`, `PublicKey::as_bytes`, `SecretKey::as_bytes`, `kem::generate`, `kem::public_is_valid`. Five tests of the deleted factors went with them; two release tests were rewritten on device plus offline.
- `pqseal.rs` has zero hits under every BeautifulRust lint it can trigger and carries no doc comments.
- `aes` is a feature-only direct dependency (it switches on zeroize for the AES round keys behind `aes-gcm`, which does not forward that feature). It is the single `cargo-machete` ignore, with the reason in `Cargo.toml`.
- Older Keeper code still trips 189 hits across 32 lints (549 across 36 before the modules went private, counted the same way: unique sites over lib, bin and test targets). The script passes `-A` for those 32 lints only (the `PENDING` list at the top); `dead_code`, `unused*`, `missing_debug_implementations`, `missing_errors_doc`, `missing_panics_doc` and `match_same_arms` are not on it. Cleanup PRs go per area, not per lint. Hits per lint: `missing_docs` 40 (the `cli` surface), `clippy::doc_markdown` 25, `clippy::as_conversions` 19, `clippy::map_unwrap_or` 15, `clippy::unwrap_used` 15, `clippy::print_stdout` 14, `clippy::redundant_clone` 10, `clippy::print_stderr` 7, `clippy::fn_params_excessive_bools` 4, `clippy::cast_possible_truncation` 4, `clippy::unnecessary_debug_formatting` 4, `clippy::redundant_closure_for_method_calls` 3, `clippy::multiple_unsafe_ops_per_block` 3, `clippy::exhaustive_enums` 2, `clippy::too_many_lines` 2, `clippy::uninlined_format_args` 2, `clippy::undocumented_unsafe_blocks` 2, `clippy::manual_inspect` 2, `clippy::needless_pass_by_value` 2, `clippy::assert_is_empty` 2, and 1 each for `unnested_or_patterns`, `case_sensitive_file_extension_comparisons`, `redundant_closure`, `doc_comment_double_space_linebreaks`, `cast_lossless`, `needless_range_loop`, `if_not_else`, `ref_option`, `single_match_else`, `manual_assert_eq`, `single_char_pattern`, `similar_names`.

## Tests (temp dirs and temp copies only)

| Test | Proves |
|------|--------|
| `pqseal::kem::kats::xwing_draft06_vectors` | all 3 draft-06 X-Wing vectors: keygen, deterministic encapsulation, decapsulation |
| `pqseal::tests::envelope_known_answer` | full envelope bytes for draft vector 0, cross-computed with Python `cryptography` (HKDF + AES-GCM) |
| `pqseal::tests::round_trip_lengths` | lengths 0, 1, 4095, 1 MiB |
| `pqseal::tests::fresh_kem_secret_per_seal` | two seals of the same input differ in `enc` and ciphertext |
| `pqseal::tests::tamper_fails` | flipped magic, version, `enc`, ciphertext and tag bytes; truncation; unknown version |
| `pqseal::tests::wrong_key_fails`, `wrong_aad_fails` | `Error::Open` |
| `pqseal::tests::detect_routes_legacy_json`, `public_key_checks` | routing and key parsing |
| `ceremony::tests::new_vault_writes_pqseal_only` | init writes envelopes only, no ML-KEM key |
| `ceremony::tests::aad_binds_secret_name` | a blob copied to another name, or the canary, does not open |
| `ceremony::tests::tampered_envelope_and_wrong_root_fail` | vault-level tamper and wrong root |
| `ceremony::tests::legacy_fixture_opens_with_old_path` | committed v2 fixture opens; reads change nothing |
| `ceremony::tests::legacy_reseals_on_next_write_then_opens_with_new_path` | reseal on write, then new-path open, list, canary, restored backup |
| `ceremony::tests::reseal_keeps_unreadable_legacy_blob` | a blob that cannot reseal is never dropped |
| `ceremony::tests::rebind_keeps_xwing_key_reachable` | rebind keeps R, so old and new blobs open |
| `ceremony::tests::xwing_key_is_derived_from_root_only` | fixed-R known answer (checked with Python HKDF), differs from R, differs per R, wrong length refused |
| `ceremony::tests::losing_key_files_never_breaks_or_remints` | a new vault stores no key file; deleting `pq/` and planting a stale wrap file changes nothing; old and new secrets and the canary open |
| `ceremony::tests::migrated_vault_opens_without_legacy_pq_files` | after migration, deleting the legacy ML-KEM files still leaves every secret readable and writable |
| `ceremony::tests::envelope_paths_require_pqs_magic` | forged legacy JSON (sealed with the public old encapsulation key) at `NAME.pqs` and `canary.pqs` is refused, also after a write; the legacy original is kept |
| `ceremony::tests::envelope_bytes_at_legacy_path_are_refused` | an envelope at `.sealed.json` is refused |
| `ceremony::tests::stale_legacy_file_next_to_valid_envelope_is_removed_on_write` | crash leftover from an interrupted reseal is cleaned on the next write |
| `ceremony::tests::corrupt_envelope_keeps_legacy_file` | a bad envelope never causes the legacy copy to be dropped |
| `ceremony::tests::pre55_sentinel_binary_vault_loads_and_reconstructs` | vault files written by the 95d8f0f binary load; passphrase+escrow reconstructs; no knowledge or IP fields on disk |
| `store::tests::atomic_write_replaces_and_leaves_no_temp_files` | atomic replace, mode 600, no temp leftovers |

`cargo test --manifest-path tools/keeper/Cargo.toml`: 66 unit + 10 CLI integration, all pass. The fixture `tests/fixtures/legacy-vault-v2` is a throwaway vault built with the previous code, using a fake passphrase and fingerprint; it holds no real data. `tests/fixtures/pre55-sentinel-vault` was written by the pre-#55 sentinel (`95d8f0f`) keeper binary in a temp HOME and temp root; `pre55_sentinel_binary_vault_loads_and_reconstructs` loads it and reconstructs with passphrase plus escrow. Confirmation was never serialized. On every sentinel revision, nothing in the CLI, ceremony or interactive path wrote a knowledge blob or a Knowledge share role, and PublicIp/GeoIp never reached disk.

KAT provenance: `src/pqseal/xwing-draft06-vectors.json` comes from the RustCrypto `x-wing` 0.1.1 test vectors. The seed, eseed and shared secret of all 3, and the ciphertexts of vectors 0 and 2, match the draft-connolly-cfrg-xwing-kem-06 text verbatim; the rest are split across page breaks in the text rendering.

## Strict-tier self-review (fresh eyes on the diff)

| Area | Finding | Status |
|------|---------|--------|
| Nonce reuse | AES key and nonce come from a fresh X-Wing secret per seal; deterministic encapsulation is `cfg(test)` only. Root wraps use random 96-bit nonces, and only a handful exist per vault. | ok |
| Key substitution | Old code sealed to an encapsulation key read from disk. New seals derive the key pair from R, so a swapped file on disk cannot redirect them. | improved |
| AAD and transcript | Name-bound AAD stops blob swaps. `enc` is bound through HKDF info, and X-Wing binds the X25519 share and public key. | ok |
| Zeroize | Seed, shared secret, OKM, AES key and nonce, legacy seed and reseal plaintext are all `Zeroizing`; `SecretKey` zeroizes on drop; AES round keys zeroize via the `zeroize` features. The read-back plaintext in `seal_blob` was not wrapped at first; fixed. | fixed |
| Zeroize, residual | Root R (`Vec<u8>`) and the `String` returned by `get` are not zeroized (existing behaviour). Rust moves can leave stack copies of the 32-byte seed, and the HKDF pseudorandom key inside `hkdf` 0.12 is not wiped. | follow-up |
| Error paths | pqseal returns one `Error::Open`, mapped to `aead failure`. No key or plaintext appears in any message. Missing-key and legacy-parse messages show only state. | ok |
| Key loss and concurrency | An earlier revision stored a wrap file that a later `put` could silently re-mint, bricking old secrets. The key is now derived from R: no file, no minting, no create race. | fixed (review round 1) |
| Crash safety | Temp file plus rename, with fsync on the file and directory. The legacy file is removed only after the envelope verifies. | ok |
| Downgrade | A legacy JSON blob at `NAME.pqs` or `canary.pqs` is now refused (magic required, tested with a forgery built from the public old encapsulation key). Planting `NAME.sealed.json` after deleting the `.pqs` still works, because the legacy reader binds no name. Remove the legacy reader once every backup is resealed. | `.pqs` fixed; `.sealed.json` follow-up |
| Supply chain | `x-wing` and `ml-kem` have not had an independent audit. Mitigations: exact pins, draft KATs in CI, and the KEM behind one private module so it can be swapped. | noted |
| Mock YubiKey refusal | `vault_has_named_secrets` now counts `.pqs` too; without that, migrated vaults would have slipped past the mock refusal. | fixed |
