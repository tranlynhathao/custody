# custody

A chain of custody for video evidence: a court should be able to check that a file is the one that was recorded, and that nobody, the operator of the system included, changed its history unseen.

## What works today

- **The log** (`custody-core`, no I/O): files hashed as a Merkle tree over 1 MiB chunks; every action an entry in an append-only log as in [RFC 6962](https://www.rfc-editor.org/rfc/rfc6962) / [RFC 9162](https://www.rfc-editor.org/rfc/rfc9162); checkpoints as [C2SP signed notes](https://c2sp.org/tlog-checkpoint) (Ed25519).
- **The verifier** (`custody verify`): checks an exported bundle without any server.
- **The service** (`custody-server`): [tus 1.0](https://tus.io/protocols/resumable-upload) uploads that resume after a broken connection, OIDC access tokens, roles per case, Postgres, an S3-compatible store. Every read is written to the log before the data is sent.
- **Keeping and deleting:** retention by kind of case, legal hold on a case or a file, and deletion that removes the content and leaves a signed entry saying what is gone, when and why. `verify` reports a deletion made under a hold or before its time.

- **Video:** preview and thumbnail by ffmpeg in a limited process; faces found with [YuNet](https://github.com/opencv/opencv_zoo/tree/main/models/face_detection_yunet) (MIT) run in pure Rust, joined into tracks that a person corrects; the hidden copy is a new item that the log ties to the original.
- **Web application:** resumable upload, the case, the areas to hide on a timeline, each item's history with its proofs checked in the browser, export.
- **Demo** (`demo/`): a real exported bundle and a second verifier in JavaScript. Change a byte or an entry and see which check breaks.

## Run it

```sh
docker compose up --build        # Postgres, SeaweedFS and the service on 127.0.0.1:8080
docker compose exec custody custody-server dev-token --user sam --role supervisor   # paste into the page
python3 -m http.server -d demo   # the demo, no service needed
scripts/smoke.sh                 # upload, export, verify offline

cargo test                       # core; service tests are skipped as ignored
CUSTODY_TEST_DATABASE_URL=postgres://user@127.0.0.1/postgres cargo test -- --include-ignored
cargo run -p custody-cli -- verify BUNDLE --key LOG_KEY [--seen CHECKPOINT]
cargo +nightly fuzz run verify   # needs cargo-fuzz
```

The compose setup accepts tokens of a built-in test issuer (`custody-server dev-token`). A deployment sets `CUSTODY_OIDC_ISSUER` and `CUSTODY_OIDC_JWKS` to its identity provider.

## Tampering, tried

The attacker in these tests runs the system and can write to the database and the file store ([attacks.rs](crates/custody-server/tests/attacks.rs)).

| Attempt | Outcome |
|---|---|
| Edit a log row | `verify` fails (`entry.inclusion`, `log.root`); the service refuses to restart |
| Swap a file in the store, even with its chunk list | Not served; a bundle holding it fails `content.match` |
| Cut the end of the log | Restart refused; with the saved checkpoint removed too, only a checkpoint held elsewhere shows it (`seen.consistent`) |
| Show two people different logs | Found when they compare checkpoints, not before |
| Lift a hold or retention in the database, then delete | `history.hold`, `history.retention` |
| Add an account to a case in the database | The file is served to it; the read is logged and `verify` reports `history.access` |
| Replay an upload, or continue someone else's | Refused |
| Ask for another case's file | Answered as if it did not exist, and recorded |
| **Start a new log with the real key and record lies** | **Not detected** without a checkpoint that someone else kept |

## What it cannot do

- The detector misses faces, above all small ones and faces seen from the side, and marks things that are not faces. A person has to watch the video.
- Faces only: voices, name tags, number plates and screens are left as they are.
- ffmpeg is limited in time, memory and output, and may only read known containers; it is not confined by namespaces or seccomp.
- One instance only: the log has a single writer.
- No TLS; put it behind a proxy that does.
- The log key is a file on the server, and there is no outside witness. The service refuses to start on a log that does not extend the checkpoint it saved, or when that file is gone; whoever runs the server can override this, and then only someone who kept an earlier checkpoint notices.
- A signed log shows what was recorded, not that the camera recorded the truth.

## Licence

[Apache-2.0](LICENSE)
