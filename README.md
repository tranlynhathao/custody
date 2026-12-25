# custody

[![ci](https://github.com/tranlynhathao/custody/actions/workflows/ci.yml/badge.svg)](https://github.com/tranlynhathao/custody/actions/workflows/ci.yml)

A chain of custody for video evidence. From the second it is filmed to the copy handed to a court, anyone can check that nothing was changed unseen, not even by whoever runs the system.

![An item in the web application: a video with the areas to hide drawn on it, the sound curve with a stretch picked to be taken out, and the timeline of the areas](docs/images/item.png)

No real person appears in this repository's videos or pictures: the people are computer-generated.

## What it does

- **Signs while filming.** `custody-record`, a stand-in for a body camera, signs each second with a key of its own, chains it to the one before and sends it on, later if the network is gone. A recording cut off by a power failure stays proven up to its last signed second.
- **Keeps a log.** Every action, reads included, goes into an append-only log as in [RFC 6962](https://www.rfc-editor.org/rfc/rfc6962) / [RFC 9162](https://www.rfc-editor.org/rfc/rfc9162), with [signed checkpoints](https://c2sp.org/tlog-checkpoint). Witnesses with keys of their own ([`tlog-witness`](https://c2sp.org/tlog-witness)) cosign only a log that grew: whoever holds the log key cannot rewrite history without them.
- **Checks offline.** `custody verify` checks an exported bundle with no server: signatures, inclusion, history, camera, files. A second verifier in JavaScript fails the same checks on the same altered bundles.
- **Hides.** Faces and the heads of people ([YuNet](https://github.com/opencv/opencv_zoo/tree/main/models/face_detection_yunet), [YOLOX-s](https://github.com/Megvii-BaseDetection/YOLOX)); on request screens, and number plates and other writing on vehicles. A person corrects the areas, switches a kind off, and picks stretches of sound to silence or beep. The copy is a new item tied to the original.
- **Serves.** Resumable uploads ([tus](https://tus.io/protocols/resumable-upload)), OIDC sign-in, roles per case in [one place](crates/custody-server/src/policy.rs), Postgres, an S3 store whose chunks are checked before they are sent, retention, legal hold and deletion that leaves a signed entry. Two instances can share a database ([tests](crates/custody-server/tests/instances.rs)). ffmpeg runs jailed ([tests](crates/custody-video/tests/jail.rs)).

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/diagrams/architecture-dark.svg">
  <img alt="A body camera sends each second, signed, to the HTTP API, which officers and investigators also use with tokens from an identity provider. The API queues video jobs and records every action in the log writer, which commits to Postgres and saves its last checkpoint outside the database. Each new checkpoint also goes to witnesses on other hosts, which cosign it only if the log grew. Files are kept as chunks in an S3 store. An exported bundle is checked without the server by custody verify, for a court, an auditor or the defence." src="docs/diagrams/architecture.svg">
</picture>

## Try it

The demo needs no service. It checks two real exports in your browser: a recording with its redacted copy, and footage signed second by second as it was filmed. Alter either and see which line, or which second, gives it away.

```sh
python3 -m http.server -d demo          # then open http://localhost:8000
```

The whole system, with Postgres, SeaweedFS and a witness:

```sh
docker compose up --build               # http://127.0.0.1:8080
docker compose exec custody custody-server dev-token --user sam --role supervisor
scripts/smoke.sh                        # upload, export and verify from the command line
```

Paste the token into the page. The compose setup accepts tokens of a built-in test issuer; a deployment sets `CUSTODY_OIDC_ISSUER` and `CUSTODY_OIDC_JWKS`. Its witness shares the machine and so protects nothing; a real one runs elsewhere (`custody-witness --log LOG_KEY`), given to the service with `--witness "URL KEY"`.

A camera, and checking what comes out:

```sh
custody-record keygen --name camera.example/unit-7 --key camera.key    # prints the key to give the service: --camera KEY
custody-record record --server http://127.0.0.1:8080 --token TOKEN --key camera.key --case CASE --spool spool
custody verify BUNDLE --key LOG_KEY --camera CAMERA_KEY [--witness WITNESS_KEY] [--seen CHECKPOINT]
```

## Tampering, tried

The attacker in these tests runs the system and can write to the database and the file store ([attacks.rs](crates/custody-server/tests/attacks.rs), [camera.rs](crates/custody-server/tests/camera.rs), [witness.rs](crates/custody-server/tests/witness.rs)).

| Attempt | Outcome |
|---|---|
| Change, drop, move or fake a second of signed footage | `recording.chain` or `recording.footage` fails |
| Edit a log row | `verify` fails; the service refuses to restart |
| Swap a file in the store, even with its chunk list | Not served; a bundle holding it fails `content.match` |
| Cut the end of the log | Restart refused; with the saved checkpoint removed too, only a checkpoint held elsewhere shows it |
| Show two people different logs | A witness cosigns one only; without one, found when they compare checkpoints |
| Lift a hold in the database, then delete | `history.hold` |
| Add an account to a case in the database | The file is served; the read is logged and `verify` reports `history.access` |
| Ask for another case's file | Answered as if it did not exist, and recorded |
| Rewrite the log and sign it again with the real key | A witness refuses it. Without a witness or a checkpoint kept by someone else, **not detected** |

## What the detectors miss

A face counts as left visible when less than 80 % of its annotated box would be pixelated. On 500 images with 830 faces from [Open Images](https://storage.googleapis.com/openimages/web/index.html):

| Face height | Faces | Faces alone | Faces and heads |
|---|---|---|---|
| under 32 px | 38 | 44.7 % | **18.4 %** |
| 32 to 95 px | 230 | 7.0 % | **4.3 %** |
| 96 px and over | 562 | 11.0 % | **5.3 %** |
| all | 830 | 11.4 % | **5.7 %** |
| picture hidden that is no annotated face | | 6.1 % | **10.8 %** |

Everything was chosen on 500 **other** images ([operating points](bench/faces/results.md), [script](bench/faces/measure.py)). Pictures damaged as a body camera's are do worse ([table](bench/conditions/results.md)): the 5.7 % becomes 11.1 % with motion blur of 2 % of the width, 12.3 % under heavy H.264 compression, 15.5 % tilted by 45°, and 36.6 % with a tenth of the light, which lightening dark frames brings back to 9.6 %.

Screens and number plates are looked for only when asked, and either can be switched off again before a copy is made. On pictures their rules were not chosen on, 21.1 % of 492 number plates and 3.6 % of 167 screens are left visible, at the price of another 11 % of the picture in each case ([table](bench/things/results.md)). The plate rule also hides other writing on vehicles.

In the demo footage all four people are hidden in 120 of 120 frames ([footage.rs](crates/custody-video/tests/footage.rs)). Searching its 8 s takes 55 s on a 4-core GitHub runner, against 250 s one frame after another: frames are searched side by side, and a still picture only every third time. That costs something without the head search: the small person far behind would be hidden in 100 frames by faces alone, 13 fewer than before. A shaking camera changes every picture: 117 s, and the small person far behind is then hidden in 110 of 114 frames.

These are not body-camera recordings of real people: **the output is a draft for a person to correct, not a redaction**.

## What it cannot do

- A person has to watch and listen before a copy leaves. Name tags and documents are left as they are, nothing recognises speech, and only the first sound track is kept (as FLAC where stretches are taken out).
- The camera's key is a file, not in a chip, and its clock is its own. Until a recording is finished, the service could drop its newest seconds unseen; only the camera's copy would show it.
- A witness helps only if someone else runs it, and lines newer than its last visit (10 s) can still be rewritten.
- Two instances share one Postgres and one key directory. No TLS of its own.
- The ffmpeg jail is Linux only (Landlock, kernel 5.13 or later); it does not stop a kernel bug.
- Not reviewed by anyone outside, and not a certified evidence system. [Trillian](https://github.com/google/trillian) and [Rekor](https://docs.sigstore.dev/logging/overview/) are transparency logs built for scale; [Axon Evidence](https://www.axon.com/products/axon-evidence) is what agencies buy.

## Development

```sh
cargo test                              # service tests are listed as ignored without Postgres
CUSTODY_TEST_DATABASE_URL=postgres://user@127.0.0.1/postgres cargo test -- --include-ignored   # needs ffmpeg
node demo/test.mjs target/debug/custody # the two verifiers agree
(cd e2e && npm ci && E2E_DATABASE_URL=postgres://user@127.0.0.1/empty_database node web.mjs ../target/debug/custody-server)
cargo +nightly fuzz run verify          # needs cargo-fuzz
```

| Path | Holds |
|---|---|
| `crates/custody-core` | hashing, Merkle tree, checkpoints, camera links, verification; no I/O |
| `crates/custody-cli`, `-server`, `-witness`, `-record` | `custody verify`, the service, the witness, the camera stand-in |
| `crates/custody-video` | ffmpeg and its jail, the detectors, tracks, pixelation, sound |
| `web`, `demo` | web application and static demo, no build step |

## Licence

[Apache-2.0](LICENSE). The models keep their own: [face](crates/custody-video/model/LICENSE) (MIT), [person](crates/custody-video/model/YOLOX-LICENSE), [plate](crates/custody-video/model/LPD-LICENSE) and [writing](crates/custody-video/model/PPOCR-LICENSE) (Apache-2.0). The demo footage is [computer-generated](demo/footage/SOURCE.md).
