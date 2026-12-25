# custody

[![ci](https://github.com/tranlynhathao/custody/actions/workflows/ci.yml/badge.svg)](https://github.com/tranlynhathao/custody/actions/workflows/ci.yml)

A chain of custody for video evidence. A court should be able to check that a file is the one that was recorded, that every copy, every hidden face and every silenced word can be traced, and that nobody, the operator of the system included, changed the history unseen.

![An item in the web application: a video with the areas to hide drawn on it, the sound curve with a stretch picked to be taken out, and the timeline of the areas](docs/images/item.png)

The people in the footage are computer-generated; no real person appears in this repository's videos or pictures.

## What it does

- **Log.** Files are hashed as a Merkle tree over 1 MiB chunks. Every action, reads included, is an entry in an append-only log as in [RFC 6962](https://www.rfc-editor.org/rfc/rfc6962) / [RFC 9162](https://www.rfc-editor.org/rfc/rfc9162); checkpoints are [C2SP signed notes](https://c2sp.org/tlog-checkpoint) (Ed25519).
- **Witnesses.** Other services with keys of their own cosign a checkpoint only if the log has grown from the last one they saw, as in [C2SP `tlog-witness`](https://c2sp.org/tlog-witness) with [`cosignature/v1`](https://c2sp.org/tlog-cosignature). Whoever holds the log key can sign a rewritten history; they cannot get these signatures for it. An export waits for them (all, or k of n) and hands out nothing without.
- **Offline verification.** `custody verify` checks an exported bundle with no server: signature, inclusion, history, export, files. A second verifier in JavaScript fails the same checks on the same altered bundles.
- **Service.** Uploads follow [tus 1.0](https://tus.io/protocols/resumable-upload) and resume after a broken connection. Sign-in by OIDC access tokens, roles per case in [one place](crates/custody-server/src/policy.rs), Postgres, an S3-compatible store whose chunks are checked before they are sent.
- **Redaction.** [YuNet](https://github.com/opencv/opencv_zoo/tree/main/models/face_detection_yunet) (MIT) looks for faces and [YOLOX-s](https://github.com/Megvii-BaseDetection/YOLOX) (Apache-2.0) for people, both in pure Rust, and every person's head is hidden whether or not a face is seen. A person corrects the areas, picks stretches of sound on its curve to silence or beep (every sample of them replaced: [ffmpeg.rs](crates/custody-video/tests/ffmpeg.rs)), and the copy is a new item the log ties to the original.
- **Untrusted files.** ffmpeg runs limited and, on Linux, jailed: Landlock leaves it its input, its output and the system libraries, and seccomp refuses it sockets, tracing and mounting ([jail.rs](crates/custody-video/tests/jail.rs) shows that outside files and connections are refused).
- **Two instances.** Start a second `custody-server serve` on the same database, store and key directory: one of them writes to the log at a time, and when one is killed, halfway through a write included, the other carries on with the same unbroken log ([instances.rs](crates/custody-server/tests/instances.rs)).
- **Keeping.** Retention by kind of case, legal hold, and deletion that removes the content and leaves a signed entry saying what is gone, when and why.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/diagrams/architecture-dark.svg">
  <img alt="Officers and investigators use the HTTP API with tokens from an identity provider. The API queues video jobs and records every action in the log writer, which commits to Postgres and saves its last checkpoint outside the database. Each new checkpoint also goes to witnesses on other hosts, which cosign it only if the log grew. Files are kept as chunks in an S3 store. An exported bundle is checked without the server by custody verify, for a court, an auditor or the defence." src="docs/diagrams/architecture.svg">
</picture>

## Try it

The demo needs no service: a real exported bundle (a recording, and a copy with the heads hidden and an address beeped out), checked in your browser, with its history in plain words beside the hash tree that was signed. Alter anything and the branch it sits on turns red. One button rebuilds the whole log with its real private key: every line then adds up, and only the missing signature of the witness gives it away.

```sh
python3 -m http.server -d demo          # then open http://localhost:8000
```

The whole system, with Postgres, SeaweedFS and a witness:

```sh
docker compose up --build               # http://127.0.0.1:8080
docker compose exec custody custody-server dev-token --user sam --role supervisor
scripts/smoke.sh                        # upload, export and verify from the command line
```

Paste the token into the page. The compose setup accepts tokens of a built-in test issuer; a deployment sets `CUSTODY_OIDC_ISSUER` and `CUSTODY_OIDC_JWKS`.

```sh
cargo run -p custody-cli -- verify BUNDLE --key LOG_KEY [--witness WITNESS_KEY ...] [--quorum K] [--seen CHECKPOINT]
```

The witness in `docker compose` shares the machine with the service, which shows how it works and protects nothing. A real one runs elsewhere, under someone else, and prints its key when it starts:

```sh
cargo run -p custody-witness -- --log data/log.pub                    # listens on 127.0.0.1:8090
custody-server serve --witness "http://127.0.0.1:8090 $(cat witness-data/witness.pub)"   # repeat; --witness-quorum K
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
| Export while the witnesses do not answer | Nothing is handed out ([witness.rs](crates/custody-server/tests/witness.rs)) |
| Start a new log with the real key, or rewrite the old one and sign it again | The witness refuses it: `verify --witness` fails `checkpoint.witnessed` ([witness.rs](crates/custody-server/tests/witness.rs)). Without a witness or a checkpoint kept by someone else, **not detected** |

## How often a face is missed

A face counts as left visible when less than 80 % of its annotated box would be pixelated. On 500 images with 830 faces from [Open Images](https://storage.googleapis.com/openimages/web/index.html), before and after people are looked for too:

| Face height | Faces | Faces alone | Faces and heads |
|---|---|---|---|
| under 32 px | 38 | 44.7 % | **18.4 %** |
| 32 to 95 px | 230 | 7.0 % | **4.3 %** |
| 96 px and over | 562 | 11.0 % | **5.3 %** |
| all | 830 | 11.4 % | **5.7 %** |
| share of the picture hidden that is no annotated face | | 6.1 % | **10.8 %** |

The price is in the last line (a head turned away counts there too). The model size, the thresholds and the shape of a head were chosen on 500 **other** images, out of 2,308 combinations, as the fewest faces left within 5 % more of the picture: [all the operating points](bench/faces/results.md), [every face](bench/faces/faces.csv), [the script](bench/faces/measure.py) and [the workflow](.github/workflows/bench.yml) that ran it on a GitHub runner (images CC BY 2.0, annotations CC BY 4.0, neither stored here). One face in eighteen is still missed, and these are still photographs, not body-camera footage: **the output is a draft for a person to correct, not a redaction**.

In the demo footage, where the renderer knows where everyone's eyes are, all four people are hidden in 120 of 120 frames; with faces alone the small one crossing behind, in profile, is hidden in 113 (`cargo test -p custody-video --test footage -- --nocapture`). It is slow: the two detectors took a median of 2 s per image on one core of that runner, more with each person, and a video is searched 10 times a second.

## What it cannot do

- The detectors miss faces and mark things that are not there. A person has to watch and listen to the video before a copy leaves.
- Name tags, number plates and screens are left as they are. Nothing recognises speech: a person picks the stretches. Only the first sound track is kept, and a copy with stretches taken out stores sound as FLAC, which some players lack.
- A signed log shows what was recorded, not that the camera recorded the truth. Nothing here signs inside the camera.
- A witness helps only if someone else runs it. It is shown the log every 10 seconds and at every export; lines no witness has seen yet can still be rewritten unnoticed. A witness that loses its state can be told anything again.
- Two instances share one Postgres and one key directory; there is no load balancer here. Keys are files.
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
| `crates/custody-video` | ffmpeg and its jail, face and person detection, tracks, pixelation, sound |
| `crates/custody-server` | HTTP service |
| `crates/custody-witness` | the outside witness that cosigns checkpoints |
| `web`, `demo` | web application and static demo, no build step |

## Licence

[Apache-2.0](LICENSE). The face model is [MIT](crates/custody-video/model/LICENSE), the person model [Apache-2.0](crates/custody-video/model/YOLOX-LICENSE); the demo footage is [computer-generated](demo/footage/SOURCE.md), with avatars under MIT.
