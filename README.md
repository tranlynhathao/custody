# custody

[![ci](https://github.com/tranlynhathao/custody/actions/workflows/ci.yml/badge.svg)](https://github.com/tranlynhathao/custody/actions/workflows/ci.yml)

A chain of custody for video evidence. A court should be able to check that a file is the one that was recorded, that every copy and every hidden face can be traced, and that nobody, the operator of the system included, changed the history unseen.

![An item in the web application: a video with the areas to hide drawn on it and their timeline below](docs/images/item.png)

The people in the footage are computer-generated; no real person appears in this repository's videos or pictures.

## What it does

- **Log.** Files are hashed as a Merkle tree over 1 MiB chunks. Every action, reads included, is an entry in an append-only log as in [RFC 6962](https://www.rfc-editor.org/rfc/rfc6962) / [RFC 9162](https://www.rfc-editor.org/rfc/rfc9162); checkpoints are [C2SP signed notes](https://c2sp.org/tlog-checkpoint) (Ed25519).
- **Witness.** A second service with its own key cosigns a checkpoint only if the log has grown from the last one it saw, as in [C2SP `tlog-witness`](https://c2sp.org/tlog-witness) with [`cosignature/v1`](https://c2sp.org/tlog-cosignature). Whoever holds the log key can sign a rewritten history; they cannot get this second signature for it.
- **Offline verification.** `custody verify` checks an exported bundle with no server: signature, inclusion, history, export, files. A second verifier in JavaScript fails the same checks on the same altered bundles.
- **Service.** Uploads follow [tus 1.0](https://tus.io/protocols/resumable-upload) and resume after a broken connection. Sign-in by OIDC access tokens, roles per case in [one place](crates/custody-server/src/policy.rs), Postgres, an S3-compatible store whose chunks are checked before they are sent.
- **Faces.** Evidence is untrusted input, so ffmpeg runs limited and, on Linux, jailed: Landlock leaves it its input, its output and the system libraries, and seccomp refuses it sockets, tracing and mounting ([jail.rs](crates/custody-video/tests/jail.rs) shows that outside files and connections are refused). [YuNet](https://github.com/opencv/opencv_zoo/tree/main/models/face_detection_yunet) (MIT) runs in pure Rust; a person corrects the areas before anything is rendered; the pixelated copy is a new item the log ties to the original.
- **Keeping.** Retention by kind of case, legal hold, and deletion that removes the content and leaves a signed entry saying what is gone, when and why.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/diagrams/architecture-dark.svg">
  <img alt="Officers and investigators use the HTTP API with tokens from an identity provider. The API queues video jobs and records every action in the log writer, which commits to Postgres and saves its last checkpoint outside the database. Each new checkpoint also goes to a witness on another host, which cosigns it only if the log grew. Files are kept as chunks in an S3 store. An exported bundle is checked without the server by custody verify, for a court, an auditor or the defence." src="docs/diagrams/architecture.svg">
</picture>

## Try it

The demo needs no service: a real exported bundle, checked in your browser, with its history in plain words beside the hash tree that was signed. Alter anything and the branch it sits on turns red. One button rebuilds the whole log with its real private key: every line then adds up, and only the missing signature of the witness gives it away.

```sh
python3 -m http.server -d demo          # then open http://localhost:8000
```

The whole system, with Postgres and SeaweedFS:

```sh
docker compose up --build               # http://127.0.0.1:8080
docker compose exec custody custody-server dev-token --user sam --role supervisor
scripts/smoke.sh                        # upload, export and verify from the command line
```

Paste the token into the page. The compose setup accepts tokens of a built-in test issuer; a deployment sets `CUSTODY_OIDC_ISSUER` and `CUSTODY_OIDC_JWKS`.

```sh
cargo run -p custody-cli -- verify BUNDLE --key LOG_KEY [--witness WITNESS_KEY] [--seen CHECKPOINT]
```

The witness belongs on another machine with another administrator. It prints its key when it starts:

```sh
cargo run -p custody-witness -- --log data/log.pub                    # listens on 127.0.0.1:8090
custody-server serve --witness "http://127.0.0.1:8090 $(cat witness-data/witness.pub)"
```

## Tampering, tried

The attacker in these tests runs the system and can write to the database and the file store ([attacks.rs](crates/custody-server/tests/attacks.rs)).

| Attempt | Outcome |
|---|---|
| Edit a log row | `verify` fails (`entry.inclusion`, `log.root`); the service refuses to restart |
| Swap a file in the store, even with its chunk list | Not served; a bundle holding it fails `content.match` |
| Cut the end of the log | Restart refused; with the saved checkpoint removed too, only a checkpoint held elsewhere shows it (`seen.consistent`) |
| Show two people different logs | A witness cosigns one of them only; without one, found when they compare checkpoints |
| Lift a hold or retention in the database, then delete | `history.hold`, `history.retention` |
| Add an account to a case in the database | The file is served to it; the read is logged and `verify` reports `history.access` |
| Replay an upload, or continue someone else's | Refused |
| Ask for another case's file | Answered as if it did not exist, and recorded |
| Start a new log with the real key, or rewrite the old one and sign it again | The witness refuses it: `verify --witness` fails `checkpoint.witnessed` ([witness.rs](crates/custody-server/tests/witness.rs)). Without a witness or a checkpoint kept by someone else, **not detected** |

## How often a face is missed

On a fixed sample of 500 images with 830 faces from [Open Images](https://storage.googleapis.com/openimages/web/index.html), a face counts as left visible when less than 80 % of its annotated box would be pixelated. The service searches the frame and four overlapping quarters at a threshold of 0.3:

| Face height | Faces | Left visible |
|---|---|---|
| under 32 px | 38 | **47 %** |
| 32 to 95 px | 230 | 6.5 % |
| 96 px and over | 562 | 10.9 % |
| all | 830 | **11.3 %** |

About one face in nine is missed, and nearly half of the small ones, so **the output is a draft for a person to correct, not a redaction**. These are still photographs, not body-camera footage; in video, tracking covers some frames the detector misses and none of the faces it never finds. [Other settings](bench/faces/results.md), [every face](bench/faces/faces.csv), and the command that repeats it: `python3 bench/faces/measure.py --data DIR` (Apple M1; images CC BY 2.0, annotations CC BY 4.0, neither stored here).

On the demo footage, where the renderer knows where everyone's eyes are, the three people near the camera are found in all 16 sampled frames and the small one crossing behind, in profile, in 3 of 16 (`cargo test -p custody-video --test footage -- --nocapture`).

## What it cannot do

- The detector misses faces and marks things that are not faces. A person has to watch the video before a copy leaves.
- Faces only: voices, name tags, number plates and screens are left as they are.
- A signed log shows what was recorded, not that the camera recorded the truth. Nothing here signs inside the camera.
- One witness, and it helps only if someone else runs it. It is shown the log every 10 seconds, so lines newer than that can still be rewritten unseen. A witness that loses its state can be told anything again.
- One service instance. Keys are files.
- No TLS of its own; put it behind a proxy that has it.
- The ffmpeg jail is Linux only, and needs a kernel with Landlock (5.13 or later): without it video jobs fail rather than run unconfined. It refuses a list of system calls and allows the rest, and it does not stop a kernel bug. The server that reads ffmpeg's output is not confined.
- Not reviewed by anyone outside, and not a certified evidence system.

## Neighbours

[Trillian](https://github.com/google/trillian) and [Sigstore's Rekor](https://docs.sigstore.dev/logging/overview/) are transparency logs of the same family, built to be run at scale and witnessed; custody applies a much smaller one to the handling of evidence. [Axon Evidence](https://www.axon.com/products/axon-evidence) and similar products are the commercial systems agencies use; custody does not replace one. It shows what checking a chain of custody without trusting the operator can look like.

## Development

```sh
cargo test                              # service tests are listed as ignored without Postgres
CUSTODY_TEST_DATABASE_URL=postgres://user@127.0.0.1/postgres cargo test -- --include-ignored   # needs ffmpeg
node demo/test.mjs target/debug/custody # the two verifiers agree
(cd e2e && npm ci && E2E_DATABASE_URL=postgres://user@127.0.0.1/empty_database node web.mjs ../target/debug/custody-server)
cargo +nightly fuzz run verify          # needs cargo-fuzz
scripts/make-sample.sh                  # rebuild the demo bundles; see .github/workflows/sample.yml
```

| Path | Holds |
|---|---|
| `crates/custody-core` | hashing, Merkle tree, checkpoints, bundle verification; no I/O |
| `crates/custody-cli` | `custody verify` |
| `crates/custody-video` | ffmpeg and its jail, face detection, tracks, pixelation |
| `crates/custody-server` | HTTP service |
| `crates/custody-witness` | the outside witness that cosigns checkpoints |
| `web`, `demo` | web application and static demo, no build step |

## Licence

[Apache-2.0](LICENSE). The face model is [MIT](crates/custody-video/model/LICENSE); the demo footage is [computer-generated](demo/footage/SOURCE.md), with avatars under MIT.
