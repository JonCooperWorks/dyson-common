# dyson-backup-crypto

A small Python module over `dyson-crypto`, loaded by the patched Barman in the
database backup image (`deploy/k3s/postgres/backup-image` in the root
repository). It holds no cipher and no policy: `dyson-crypto` owns the format,
the Barman patch decides what is encrypted.

- `Encryptor(recipient)`: `update(data) -> bytes`, then `finish() -> bytes`.
  The concatenated output is one standard age file. Using it after `finish`
  raises.
- `Decryptor(identities, source)`: `read(n) -> bytes` over any object with a
  `read(n)`. `identities` is an age identity file, newest key first. A read
  returns fewer than `n` bytes only at the authenticated end of the file;
  Barman takes a short read for the end. A cut or altered file raises.
- `recipient(identities) -> str`: the public recipient of the first identity.
- `generate() -> str`: a new identity file. Send it straight to where it is kept.

Errors never carry key material or plaintext.
