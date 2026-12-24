# custody

A chain of custody for video evidence: a court should be able to check that a file is the one that was recorded, and that nobody, the operator of the system included, changed its history unseen.

## What works today

The offline core, in Rust:

- files are hashed as a Merkle tree over 1 MiB chunks;
- every action is an entry in an append-only log as in [RFC 6962](https://www.rfc-editor.org/rfc/rfc6962) / [RFC 9162](https://www.rfc-editor.org/rfc/rfc9162), with inclusion and consistency proofs;
- checkpoints are [C2SP signed notes](https://c2sp.org/tlog-checkpoint) (Ed25519);
- `custody verify` checks a bundle without any server.

It finds an edited or removed entry, a swapped or missing file, a history cut before its export, and, given a checkpoint you saved earlier, a truncated or forked log.

## Run it

```sh
cargo test                                  # published vectors, property tests, altered bundles
cargo run -p custody-cli -- hash FILE
cargo run -p custody-cli -- verify BUNDLE --key LOG_KEY [--seen CHECKPOINT]
cargo +nightly fuzz run verify              # needs cargo-fuzz
```

## What it cannot do

- There is no service yet: no upload, no sign-in, no storage, and nothing that writes bundles.
- Without `--key`, `verify` only shows that a bundle agrees with itself, not who signed it.
- One log key and no outside witness: a fork is found only by someone who holds an earlier checkpoint.
- A signed log shows what was recorded, not that the camera recorded the truth.

## Licence

[Apache-2.0](LICENSE)
