# Keeper on vendored pqseal v1 (item 4b) — evidence

Scope: `tools/keeper` only. README seal wording is unchanged; it moves from "planned" to "hybrid" only after this merges.

## What changed

- `src/pqseal.rs`: the four design functions (`keygen`, `seal(to, pt, aad)`, `open(sk, env, aad)`, `detect`) and envelope `"PQS" | 0x01 | enc (1120 B) | ct || tag`.
  - KEM: X-Wing (ML-KEM-768 + X25519) from `x-wing =0.1.1`, inside the private `kem` module. Decapsulation rejects non-contributory X25519 shares.
  - KDF: HKDF-SHA256, no salt, `info = "PQS" | 0x01 | enc`, 44 bytes out (AES key 32 + nonce 12).
  - AEAD: AES-256-GCM, `aad = "PQS" | 0x01 | caller aad`.
  - Every open failure is `Error::Open`.
- Caller AAD: `keeper/secret/v1:<name>` for named secrets, `keeper/canary/v1` for the canary.
- New X-Wing key: a 32-byte seed wrapped under root R with AES-256-GCM, with `x-wing-seed-v1` as AAD (`pq/x-wing.seed.wrap.json`, wrap v3). The public key is derived from the seed on every seal and never read from disk.
- Pinned: `x-wing =0.1.1`, `ml-kem =0.3.2`, `aes =0.8.4` (zeroize), `aes-gcm =0.10.3` (zeroize), `hkdf =0.12.4`, `sha2 =0.10.9`.

## Migration

```mermaid
flowchart LR
  R[read blob] --> D{detect}
  D -->|PQS 0x01| N[pqseal open]
  D -->|legacy JSON| L[ML-KEM-768 v2 open]
  W[any put] --> K[X-Wing key: load or create once]
  K --> S[reseal each legacy blob]
  S --> V[write .pqs atomically, open it back]
  V -->|same bytes| X[remove legacy file]
  V -->|fails| Y[keep legacy file]
```

- Reads never migrate and never create keys.
- The first write (`put`, any unlock path) creates the X-Wing key if it is missing. It then reseals every legacy secret and the canary. A legacy file is removed only after its envelope is written and opens back to the same plaintext; a blob that fails stays where it is, and `sealAlgorithm` in meta keeps its old value until none are left.
- `secrets/<name>.pqs` wins over `secrets/<name>.sealed.json`. A restored legacy backup still opens and is resealed on the next write.
- The old ML-KEM seed wrap and encapsulation key stay on disk, only for opening legacy blobs. Nothing writes legacy blobs now: the legacy seal is test-only.
- Escrow: root R, its shares and the escrow file format are unchanged, so no escrow redistribution is needed (laws 7–10 hold). The X-Wing seed lives in the vault, wrapped under R; escrow alone still opens nothing.
- YubiKey: no factor or threshold logic changed. `effective_threshold` still floors k at 2, so the YubiKey share is never enough on its own (compatible with the never-sole-factor work).
- Backups must include `pq/x-wing.seed.wrap.json` once a vault has written anything with this release.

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
| `crypto::tests::root_wrap_pq_seed`, `root_wrap_legacy_v2_opens` | purpose AAD binding; old wraps still open |
| `store::tests::atomic_write_replaces_and_create_once_keeps_first` | atomic replace, create-once, mode 600, no temp leftovers |

`cargo test --manifest-path tools/keeper/Cargo.toml`: 60 unit + 10 CLI integration, all pass. The fixture `tests/fixtures/legacy-vault-v2` is a throwaway vault built with the previous code, using a fake passphrase and fingerprint; it holds no real data.

KAT provenance: `src/pqseal/xwing-draft06-vectors.json` comes from the RustCrypto `x-wing` 0.1.1 test vectors. The seed, eseed and shared secret of all 3, and the ciphertexts of vectors 0 and 2, match the draft-connolly-cfrg-xwing-kem-06 text verbatim; the rest are split across page breaks in the text rendering.

## Strict-tier self-review (fresh eyes on the diff)

| Area | Finding | Status |
|------|---------|--------|
| Nonce reuse | AES key and nonce come from a fresh X-Wing secret per seal; deterministic encapsulation is `cfg(test)` only. Root wraps use random 96-bit nonces, and only a handful exist per vault. | ok |
| Key substitution | Old code sealed to an encapsulation key read from disk. New seals derive the public key from the wrapped seed, so a swapped file on disk cannot redirect them. | improved |
| AAD and transcript | Name-bound AAD stops blob swaps. `enc` is bound through HKDF info, and X-Wing binds the X25519 share and public key. | ok |
| Zeroize | Seed, shared secret, OKM, AES key and nonce, legacy seed and reseal plaintext are all `Zeroizing`; `SecretKey` zeroizes on drop; AES round keys zeroize via the `zeroize` features. The read-back plaintext in `seal_blob` was not wrapped at first; fixed. | fixed |
| Zeroize, residual | Root R (`Vec<u8>`) and the `String` returned by `get` are not zeroized (existing behaviour). Rust moves can leave stack copies of the 32-byte seed. | follow-up |
| Error paths | pqseal returns one `Error::Open`, mapped to `aead failure`. No key or plaintext appears in any message. Missing-key and legacy-parse messages show only state. | ok |
| Concurrency | Two first writes could each have created an X-Wing key, so the losing writer's envelopes would not open. Fixed: create-once via hard link, then re-read the winner's key. | fixed |
| Crash safety | Temp file plus rename, with fsync on the file and directory. The legacy file is removed only after the envelope verifies. | ok |
| Downgrade | Someone with write access to the vault could plant a legacy blob sealed to the old public key, because the legacy reader binds no name. That was already true before this change. Remove the legacy reader once reseal has run on every backup. | follow-up |
| Supply chain | `x-wing` and `ml-kem` have not had an independent audit. Mitigations: exact pins, draft KATs in CI, and the KEM behind one private module so it can be swapped. | noted |
| Mock YubiKey refusal | `vault_has_named_secrets` now counts `.pqs` too; without that, migrated vaults would have slipped past the mock refusal. | fixed |
