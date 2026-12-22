# dyson-crypto

Encryption at rest for `dyson` and `dyson-swarm`: standard age v1 files, to one
of two kinds of recipient.

| `RecipientKind` | Name | Recipient | Identity |
|---|---|---|---|
| `X25519` | `x25519` | `age1…` | `AGE-SECRET-KEY-1…` |
| `MlKem768X25519` | `mlkem768x25519` | `age1pq1…` | `AGE-SECRET-KEY-PQ-1…` |

The hybrid (X-Wing) stays private while either ML-KEM-768 or X25519 holds. The
payload cipher is ChaCha20-Poly1305 for both.

- `Identity`, `Recipient`: generate, parse, print. `Debug` never shows a key.
- `EncryptWriter`, `DecryptReader`: streaming.
- `seal`, `seal_armored`, `open`, `open_armored`: whole values.
- `stream_payload_len`, `RecipientKind::ciphertext_len_bounds`: check a declared
  ciphertext length without reading the file.

An identity opens files of its own kind only. Which kind to write, which to
accept and where keys live are the caller's policy, not this crate's.

A hybrid file is about 1.5 KB longer than a classical one (2 KB armored).
`cargo run --release --example cost` measures size and time.

The stock `age` CLI opens these files (1.3 or later for the hybrid). Fixtures
in `tests/` were written by other age implementations; keep them, since stored
files must stay readable.
