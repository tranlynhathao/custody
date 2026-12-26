# custody

[![ci](https://github.com/tranlynhathao/custody/actions/workflows/ci.yml/badge.svg)](https://github.com/tranlynhathao/custody/actions/workflows/ci.yml)

A chain of custody for police body-camera video. From the second it is filmed to the copy handed to a court, an auditor or the defence can check that nothing was changed unseen, not even by whoever runs the system.

![An item in the web application: a video with the areas to hide drawn on it, the sound curve with a stretch picked to be taken out, and the timeline of the areas](docs/images/item.png)

No real person appears in this repository's videos or pictures: the people are computer-generated.

## What it does

- **Signs while filming.** `custody-record`, a stand-in for a body camera, signs each second, chains it to the one before and sends it on, later if the network is gone. Its key can stay inside a TPM 2.0 chip, whose clock shows one turned back, and a witness hears each new second.
- **Keeps a log.** Every action, reads included, goes into an append-only log as in [RFC 6962](https://www.rfc-editor.org/rfc/rfc6962) / [RFC 9162](https://www.rfc-editor.org/rfc/rfc9162), with [signed checkpoints](https://c2sp.org/tlog-checkpoint). Witnesses with their own keys ([`tlog-witness`](https://c2sp.org/tlog-witness)) cosign only a log that grew.
- **Checks offline.** `custody verify` checks an exported bundle with no server, and a second verifier in JavaScript fails the same checks on the same altered bundles.
- **Hides.** Faces and heads ([YuNet](https://github.com/opencv/opencv_zoo/tree/main/models/face_detection_yunet), [YOLOX-s](https://github.com/Megvii-BaseDetection/YOLOX)), on request screens and number plates. What is said is written out on the same machine ([whisper.cpp](https://github.com/ggml-org/whisper.cpp)), with phone numbers, dates, addresses and names suggested; a word pressed is silenced. A person reviews all of it, and the copy is a new item tied to the original.
- **Serves.** Resumable uploads ([tus](https://tus.io/protocols/resumable-upload)), OIDC sign-in, roles per case in [one place](crates/custody-server/src/policy.rs), Postgres, S3, retention, legal hold and signed deletion. ffmpeg and whisper run jailed.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/diagrams/architecture-dark.svg">
  <img alt="A body camera sends each signed second to the HTTP API and its newest second to witnesses. The API queues video jobs and logs every action to Postgres; witnesses cosign each checkpoint only if the log grew. Exported bundles are checked by custody verify without the server." src="docs/diagrams/architecture.svg">
</picture>

## Try it

The demo needs no service: your browser checks two real exports and shows which line, or second, gives an alteration away.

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

A camera, and checking what comes out (`keygen` makes a key file instead of a TPM key):

```sh
custody-record enrol --server URL --token TOKEN --name camera.example/unit-7 --key camera.key --witness URL   # key in the TPM
custody-record record --server URL --token TOKEN --key camera.key --case CASE --spool spool --witness URL
curl URL_OF_WITNESS/recordings/ID > heard.link
custody verify BUNDLE --key LOG_KEY --camera CAMERA_KEY --witness WITNESS_KEY --tpm-ca MAKER.pem --heard heard.link
```

## Tampering, tried

The attacker in these tests runs the system and can write to the database and the file store ([attacks.rs](crates/custody-server/tests/attacks.rs), [camera.rs](crates/custody-server/tests/camera.rs), [witness.rs](crates/custody-server/tests/witness.rs)).

| Attempt | Outcome |
|---|---|
| Change, drop, move or fake a second of signed footage | `recording.chain` or `recording.footage` fails |
| Turn the camera's clock back | `recording.clock` fails (TPM cameras) |
| Hide the newest seconds of an unfinished recording | `recording.heard` fails with what a witness heard; without one, **not detected** ([test](crates/custody-server/tests/camera.rs)) |
| Edit a log row | `verify` fails; the service refuses to restart |
| Swap a file in the store, even with its chunk list | Not served; a bundle holding it fails `content.match` |
| Cut the end of the log | Restart refused; with the saved checkpoint removed too, only a checkpoint held elsewhere shows it |
| Show two people different logs | A witness cosigns one only; without one, found when they compare checkpoints |
| Lift a hold in the database, then delete | `history.hold` |
| Add an account to a case in the database | The file is served; the read is logged and `verify` reports `history.access` |
| Ask for another case's file | Answered as if it did not exist, and recorded |
| Rewrite the log and sign it again with the real key | A witness refuses it. Without a witness or a checkpoint kept by someone else, **not detected** |

## What the detectors miss

A face counts as left visible when under 80 % of its box would be pixelated. On 500 [Open Images](https://storage.googleapis.com/openimages/web/index.html) pictures with 830 faces:

| Face height | Faces | Faces alone | Faces and heads |
|---|---|---|---|
| under 32 px | 38 | 44.7 % | **18.4 %** |
| 32 to 95 px | 230 | 7.0 % | **4.3 %** |
| 96 px and over | 562 | 11.0 % | **5.3 %** |
| all | 830 | 11.4 % | **5.7 %** |
| picture hidden that is no annotated face | | 6.1 % | **10.8 %** |

Settings were chosen on 500 **other** images ([operating points](bench/faces/results.md)). Damage does harm: the 5.7 % becomes 11.1 % with motion blur, 15.5 % tilted 45°, and 36.6 % with a tenth of the light (9.6 % once lightened) ([table](bench/conditions/results.md)). Asked to hide screens and number plates, 3.6 % of 167 screens and 21.1 % of 492 plates stay visible ([table](bench/things/results.md)).

These are not body-camera recordings of real people: **the output is a draft for a person to correct, not a redaction**.

## What muting leaves audible

Times of words from a speech model are off by up to half a second, so muting exactly a chosen word leaves it audible to another model 39 % of the time. The product takes 0.3 s more before and 0.4 s after: then **4 of 399 words (1.0 %) are still heard**, and about two and a half neighbouring words go with each one. Suggestions miss things: on four recorded calls, 53 % of people's names were suggested whole and 31 % had been written out wrongly. That was read-out books and telephone calls, not street sound ([method and numbers](bench/speech/results.md)).

## Under load

On one GitHub runner, with 10,000 items in a case and 1,000,000 lines in the log ([method and numbers](bench/load/results.md)): the service starts in under 3 s, `verify` checks the whole log in about 4 s, and 50 uploads of 200 MB at once all finish in under a minute. The case page showed all 10,000 items at once and took 4 s and thousands of logged reads; it now shows 100 in 0.2 s. While uploads finish, opening an item can still take 3 s.

## What it cannot do

- A person has to watch and listen before a copy leaves. Name tags and documents are left as they are, speech is English only, and only the first sound track is kept (as FLAC where stretches are taken out).
- The TPM in the tests and demo is swtpm, a software one: it shows the checks, not that a key is safe from someone holding the camera. A clock set forward, or back by less than the time the camera was off, is not caught.
- A witness helps only if someone else runs it, and lines newer than its last visit (10 s) can still be rewritten.
- Two instances share one Postgres and one key directory. No TLS of its own.
- The ffmpeg jail is Linux only (Landlock); it does not stop a kernel bug.
- Not reviewed by anyone outside, and not a certified evidence system. [Trillian](https://github.com/google/trillian) and [Rekor](https://docs.sigstore.dev/logging/overview/) are transparency logs built for scale; [Axon Evidence](https://www.axon.com/products/axon-evidence) is what agencies buy.

## Development

```sh
cargo test                              # service tests are listed as ignored without Postgres
CUSTODY_TEST_DATABASE_URL=postgres://user@127.0.0.1/postgres cargo test -- --include-ignored   # needs ffmpeg
node demo/test.mjs target/debug/custody # the two verifiers agree
```

[CI](.github/workflows/ci.yml) also drives the web application in a browser and fuzzes the verifier. Code is in `crates` (`custody-core` is hashing, the tree and verification, with no I/O), with `web` and `demo` needing no build step.

## Licence

[Apache-2.0](LICENSE). The models keep their own: [face](crates/custody-video/model/LICENSE) (MIT), [person](crates/custody-video/model/YOLOX-LICENSE), [plate](crates/custody-video/model/LPD-LICENSE) and [writing](crates/custody-video/model/PPOCR-LICENSE) (Apache-2.0). The demo footage is [computer-generated](demo/footage/SOURCE.md).
