# custody

[![ci](https://github.com/tranlynhathao/custody/actions/workflows/ci.yml/badge.svg)](https://github.com/tranlynhathao/custody/actions/workflows/ci.yml)

A chain of custody for video evidence. A court should be able to check that a file is the one that was recorded, that every copy, every hidden face and every silenced word can be traced, and that nobody, the operator of the system included, changed the history unseen.

![An item in the web application: a video with the areas to hide drawn on it, the sound curve with a stretch picked to be taken out, and the timeline of the areas](docs/images/item.png)

The people in the footage are computer-generated; no real person appears in this repository's videos or pictures.

## What it does

- **Log.** Files are hashed as a Merkle tree over 1 MiB chunks. Every action, reads included, is an entry in an append-only log as in [RFC 6962](https://www.rfc-editor.org/rfc/rfc6962) / [RFC 9162](https://www.rfc-editor.org/rfc/rfc9162); checkpoints are [C2SP signed notes](https://c2sp.org/tlog-checkpoint) (Ed25519).
- **Witnesses.** Services with keys of their own cosign a checkpoint only if the log grew from the last one they saw ([C2SP `tlog-witness`](https://c2sp.org/tlog-witness)): whoever holds the log key can sign a rewritten history, but cannot get these signatures for it. An export waits for them (all, or k of n) and hands out nothing without.
- **Offline verification.** `custody verify` checks an exported bundle with no server: signature, inclusion, history, export, files. A second verifier in JavaScript fails the same checks on the same altered bundles.
- **Service.** Resumable uploads ([tus 1.0](https://tus.io/protocols/resumable-upload)), OIDC sign-in, roles per case in [one place](crates/custody-server/src/policy.rs), Postgres, an S3-compatible store whose chunks are checked before they are sent.
- **Redaction.** [YuNet](https://github.com/opencv/opencv_zoo/tree/main/models/face_detection_yunet) (MIT) looks for faces and [YOLOX-s](https://github.com/Megvii-BaseDetection/YOLOX) (Apache-2.0) for people; the head of every person found is hidden, face seen or not. A person corrects the areas, picks stretches of sound to silence or beep (every sample replaced), and the copy is a new item the log ties to the original.
- **Untrusted files.** ffmpeg runs limited and, on Linux, jailed: Landlock and seccomp leave it its input, its output and the system libraries, with no sockets ([tests](crates/custody-video/tests/jail.rs)).
- **Two instances** can share a database: one writes to the log at a time, and if it is killed, mid-write included, the other carries on with the same log ([tests](crates/custody-server/tests/instances.rs)).
- **Keeping.** Retention by kind of case, legal hold, and deletion that removes the content and leaves a signed entry saying what is gone, when and why.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/diagrams/architecture-dark.svg">
  <img alt="Officers and investigators use the HTTP API with tokens from an identity provider. The API queues video jobs and records every action in the log writer, which commits to Postgres and saves its last checkpoint outside the database. Each new checkpoint also goes to witnesses on other hosts, which cosign it only if the log grew. Files are kept as chunks in an S3 store. An exported bundle is checked without the server by custody verify, for a court, an auditor or the defence." src="docs/diagrams/architecture.svg">
</picture>

## Try it

The demo needs no service: a real exported bundle (a recording, and a copy with heads hidden and an address beeped out), checked in your browser. Alter anything and the branch of the hash tree it sits on turns red. One button rebuilds the whole log with its real private key: every line then adds up, and only the missing signature of the witness gives it away.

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

The price is the last line (a head turned away counts there). Model, thresholds and head shape were chosen on 500 **other** images among 2,308 combinations, allowing 5 % more of the picture: [all operating points](bench/faces/results.md), [every face](bench/faces/faces.csv), [script](bench/faces/measure.py) and [workflow](.github/workflows/bench.yml); images CC BY 2.0, annotations CC BY 4.0, neither stored here. Damaged as a body camera's pictures are ([table](bench/conditions/results.md)), the 5.7 % becomes 11.1 % with motion blur of 2 % of the width, 12.3 % under heavy H.264 compression, 15.5 % tilted by 45°, and 36.6 % with a tenth of the light, which the service brings to 9.6 % by lightening dark frames and searching them with lower scores. These are still photographs, not body-camera footage, and one face in eighteen is still missed: **the output is a draft for a person to correct, not a redaction**.

In the demo footage, where the renderer knows where everyone's eyes are, all four people are hidden in 120 of 120 frames; with faces alone, the small one crossing behind in profile is hidden in 113 ([footage.rs](crates/custody-video/tests/footage.rs)). Searching these 8 s takes 55 s on a 4-core GitHub runner, against 250 s one frame after another: frames are searched side by side, and a picture that has not changed only every third time. A shaking camera changes every picture: 117 s, and the small one is then hidden in 110 of 114 frames.

## What it cannot do

- The detectors miss faces and mark things that are not there. A person has to watch and listen to the video before a copy leaves.
- Name tags, number plates and screens are left as they are. Nothing recognises speech: a person picks the stretches. Only the first sound track is kept, and a copy with stretches taken out stores sound as FLAC, which some players lack.
- A signed log shows what was recorded, not that the camera recorded the truth. Nothing here signs inside the camera.
- A witness helps only if someone else runs it. It is shown the log every 10 seconds and at each export; newer lines can still be rewritten unnoticed. A witness that loses its state can be told anything again.
- Two instances share one Postgres and one key directory; there is no load balancer here. Keys are files.
- No TLS of its own; put it behind a proxy that has it.
- The ffmpeg jail is Linux only (Landlock, kernel 5.13 or later; without it video jobs fail). It refuses a list of system calls and allows the rest, and it does not stop a kernel bug.
- Not reviewed by anyone outside, and not a certified evidence system.

## Neighbours

[Trillian](https://github.com/google/trillian) and [Rekor](https://docs.sigstore.dev/logging/overview/) are witnessed transparency logs built to run at scale; [Axon Evidence](https://www.axon.com/products/axon-evidence) and similar are the commercial systems agencies use. custody replaces neither: it shows what checking a chain of custody without trusting the operator can look like.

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
