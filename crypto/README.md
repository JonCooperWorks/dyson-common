# dyson-crypto

Encryption at rest for `dyson` and `dyson-swarm`: standard age v1 files to a
hybrid post-quantum recipient.

| `RecipientKind` | Name | Recipient | Identity |
|---|---|---|---|
| `MlKem768X25519` | `mlkem768x25519` | `age1pq1…` | `AGE-SECRET-KEY-PQ-1…` |

The hybrid (X-Wing) stays private while either ML-KEM-768 or X25519 holds. The
payload cipher is ChaCha20-Poly1305. Classical X25519 keys and files are
refused; v0.1.20 is the last release that reads them.

- `Identity`, `Recipient`: generate, parse, print. `Debug` never shows a key.
- `EncryptWriter`, `DecryptReader`: streaming.
- `seal`, `seal_armored`, `open`, `open_armored`: whole values.
- `stream_payload_len`, `RecipientKind::ciphertext_len_bounds`: check a declared
  ciphertext length without reading the file.

Where keys live is the caller's policy, not this crate's.

The header adds about 1.6 KB to a file (2 KB armored).
`cargo run --release --example cost` measures size and time.

The stock `age` CLI opens these files (1.3 or later). Fixtures
in `tests/` were written by other age implementations; keep them, since stored
files must stay readable.
