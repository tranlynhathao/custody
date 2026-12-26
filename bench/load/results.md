# The service under load

One GitHub `ubuntu-latest` runner holds everything: the service (release build), Postgres and the files. [drive.py](drive.py) makes a case of 10,000 items and a log of 1,000,000 lines directly in the database ([seed.rs](../../crates/custody-server/examples/seed.rs)), then measures through the API; [large-case.mjs](../../e2e/large-case.mjs) opens the case page in Chromium. Workflow: [load.yml](../../.github/workflows/load.yml), pushed to branch `load-test`.

```sh
DATABASE_URL=postgres://... BIN=target/release WORK=/a/large/disk python3 bench/load/drive.py 10000 1000000 50 200
```

## Measured

Commit `ba6ee8d`, run 51902495314, attempts 1 to 3 (ranges are over the attempts).

| What | Measured |
|---|---|
| Start with 1,000,000 lines in the log | 2.6 to 2.9 s, 0.5 GB of memory at most |
| Open the case of 10,000 items (API) | 33 to 38 ms, 3.0 MB answered |
| Open one item, nothing else going on, median | 5.4 to 6.5 ms |
| Export 100 items; verify the export | 0.4 to 0.5 s; 0.1 s |
| Download the whole log | 2.0 to 2.1 s, 320 MB, the service at up to 1.2 GB |
| `custody verify` on the whole log | 4.2 to 4.4 s, 1.3 GB of memory |
| 50 uploads of 200 MB at once | all finished in 53 to 57 s (184 to 198 MB/s), nothing refused |
| Open an item during those uploads, median; worst of about 56 | 0.8 to 0.9 s; 2.0 to 3.1 s |
| `/health` during those uploads, median; worst | 1 ms; 7 ms |
| Start again after the uploads | 3.0 to 4.3 s |

The slowest thing left is **reading an item while others upload**. `/health` answers in milliseconds throughout, so the process itself is not blocked. A likely cause, not separated out by these runs, is that every read and every finishing upload takes the log's lock in turn while the disk is writing 10 GB.

## What changed

**The case page** was the worst. It drew every item and asked for every thumbnail, and each thumbnail read is a line in the log. It now draws 100 items at a time and asks only for thumbnails on screen.

| Opening a case of 10,000 items in Chromium | Before (runs 51901409425, 51902500809) | After |
|---|---|---|
| First items shown after | 3.9 to 4.1 s | 0.2 s |
| Thumbnails asked for | 10,000 | 12 |
| Lines the visit added to the log | 893 to 1,845 by the time the log was quiet | 13 |

## Tried and not kept

Committing upload progress without waiting for the disk (`e2b674d`, run 51904391501, three attempts) made the median read during uploads faster (0.1 to 0.5 s) but the worst one slower (3.8 to 5.5 s) and the restart after them slower (6 to 10 s). It was taken out.

Not tried: the whole log is built in memory before it is sent, and `verify` reads all of it into memory.
