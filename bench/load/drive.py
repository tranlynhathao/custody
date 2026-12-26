#!/usr/bin/env python3
"""The service under a large case, a long log and fifty uploads at once. Linux, run by
.github/workflows/load.yml:

    drive.py ITEMS LINES UPLOADERS MB_EACH

BIN is the folder of the release programs (and examples/seed), DATABASE_URL a Postgres,
WORK an empty folder with room for UPLOADERS * MB_EACH megabytes.
"""

import base64
import http.client
import json
import os
import subprocess
import sys
import tarfile
import threading
import time
from pathlib import Path

BIN = Path(os.environ["BIN"]).resolve()
WORK = Path(os.environ["WORK"]).resolve()
DATA, STORE = WORK / "data", WORK / "store"
DATABASE = os.environ["DATABASE_URL"]
PORT = 8080
PIECE = 8 << 20


def token(user, *roles):
    args = [BIN / "custody-server", "dev-token", "--data", DATA, "--user", user]
    for role in roles:
        args += ["--role", role]
    return subprocess.run(args, check=True, capture_output=True, text=True).stdout.strip()


def request(method, path, who, body=None, headers=None, expect=200):
    """(status, headers, body) over its own connection."""
    connection = http.client.HTTPConnection("127.0.0.1", PORT, timeout=900)
    headers = {"Authorization": f"Bearer {who}", **(headers or {})}
    connection.request(method, path, body=body, headers=headers)
    response = connection.getresponse()
    data = response.read()
    connection.close()
    if response.status != expect:
        raise RuntimeError(f"{method} {path}: {response.status} {data[:200]!r}")
    return response.status, response.headers, data


class Server:
    """The service, its start timed and its memory watched."""

    def __init__(self):
        started = time.monotonic()
        self.log = open(WORK / "server.log", "ab")
        self.process = subprocess.Popen(
            [BIN / "custody-server", "serve", "--database-url", DATABASE, "--data", DATA, "--store", STORE,
             "--listen", f"127.0.0.1:{PORT}", "--max-upload", str(4 << 30)],
            stdout=self.log, stderr=self.log)
        while True:
            if self.process.poll() is not None:
                raise RuntimeError((WORK / "server.log").read_text()[-2000:])
            try:
                connection = http.client.HTTPConnection("127.0.0.1", PORT, timeout=1)
                connection.request("GET", "/health")
                if connection.getresponse().status == 200:
                    break
            except OSError:
                time.sleep(0.02)
        self.started_in = time.monotonic() - started

    def peak_mb(self):
        for line in Path(f"/proc/{self.process.pid}/status").read_text().splitlines():
            if line.startswith("VmHWM"):
                return int(line.split()[1]) / 1024

    def stop(self):
        self.process.terminate()
        self.process.wait()


def timed(work):
    started = time.monotonic()
    result = work()
    return time.monotonic() - started, result


def quantile(values, q):
    values = sorted(values)
    return values[min(len(values) - 1, int(q * len(values)))]


def verify(folder):
    """Seconds and peak megabytes of `custody verify`."""
    out = subprocess.run(["/usr/bin/time", "-f", "%e %M", BIN / "custody", "verify", folder, "--json"],
                         capture_output=True, text=True)
    seconds, kilobytes = out.stderr.strip().splitlines()[-1].split()
    report = json.loads(out.stdout)
    failed = [f for f in report["findings"] if f["status"] == "fail"]
    if failed:
        raise RuntimeError(f"{folder}: {failed[:3]}")
    return float(seconds), int(kilobytes) / 1024


def upload(who, case, n, size):
    """One file through tus in pieces, as the web page sends it. Returns seconds."""
    started = time.monotonic()
    meta = ",".join(f"{k} {base64.b64encode(v.encode()).decode()}"
                    for k, v in [("case", case), ("filename", f"big-{n}.bin"), ("filetype", "application/octet-stream")])
    tus = {"Tus-Resumable": "1.0.0"}
    _, headers, _ = request("POST", "/uploads", who, headers={**tus, "Upload-Length": str(size), "Upload-Metadata": meta}, expect=201)
    location = headers["Location"]
    piece = os.urandom(PIECE)
    offset = 0
    while offset < size:
        body = piece[: min(PIECE, size - offset)]
        request("PATCH", location, who, body=body, expect=204,
                headers={**tus, "Upload-Offset": str(offset), "Content-Type": "application/offset+octet-stream"})
        offset += len(body)
    return time.monotonic() - started


def main():
    items, lines, uploaders, mb_each = (int(a) for a in sys.argv[1:5])
    WORK.mkdir(parents=True, exist_ok=True)
    rows = []

    def measured(what, value):
        rows.append((what, value))
        print(f"{what}: {value}", flush=True)

    server = Server()
    server.stop()
    seconds, _ = timed(lambda: subprocess.run([BIN / "examples" / "seed", DATABASE, DATA, STORE, str(items), str(lines)], check=True))
    measured("seeding (not the service's own speed)", f"{seconds:.0f} s")

    server = Server()
    measured(f"start with {lines:,} lines in the log", f"{server.started_in:.1f} s, {server.peak_mb():.0f} MB at most")
    olga = token("olga")
    auditor = token("ada", "auditor")

    times, body = [], b""
    for _ in range(5):
        seconds, (_, _, body) = timed(lambda: request("GET", "/api/cases/big", olga))
        times.append(seconds)
    measured(f"open the case of {items:,} items", f"{quantile(times, 0.5) * 1000:.0f} ms, {len(body) / 1e6:.2f} MB answered, {len(json.loads(body)['items'])} items in it")

    ids = [f"{n:032x}" for n in range(0, items, max(1, items // 200))]
    times = [timed(lambda i=i: request("GET", f"/api/items/{i}", olga))[0] for i in ids]
    measured("open an item (one read recorded), median / 99 %", f"{quantile(times, 0.5) * 1000:.1f} / {quantile(times, 0.99) * 1000:.1f} ms")

    chosen = ids[:100]
    seconds, (_, _, made) = timed(lambda: request("POST", "/api/cases/big/exports", olga, expect=200,
                                                  body=json.dumps({"items": chosen, "recipient": "court"}),
                                                  headers={"Content-Type": "application/json"}))
    measured("export 100 items", f"{seconds:.1f} s")
    export = json.loads(made)
    seconds, (_, _, archive) = timed(lambda: request("GET", f"/api/exports/{export['export_id']}/bundle.tar", olga))
    measured("download the export", f"{seconds:.1f} s, {len(archive) / 1e6:.1f} MB")
    (WORK / "export.tar").write_bytes(archive)
    with tarfile.open(WORK / "export.tar") as tar:
        tar.extractall(WORK / "export", filter="data")
    seconds, peak = verify(WORK / "export")
    measured("verify the export", f"{seconds:.1f} s, {peak:.0f} MB")

    seconds, (_, _, log) = timed(lambda: request("GET", "/api/log/bundle", auditor))
    measured("download the whole log", f"{seconds:.1f} s, {len(log) / 1e6:.0f} MB, server at most {server.peak_mb():.0f} MB")
    (WORK / "log").mkdir(exist_ok=True)
    (WORK / "log" / "bundle.json").write_bytes(log)
    del log
    seconds, peak = verify(WORK / "log")
    measured("verify the whole log", f"{seconds:.1f} s, {peak:.0f} MB")

    # Fifty at once, while someone else keeps working.
    size = mb_each << 20
    took, errors, probes = [], [], []
    done = threading.Event()

    def one(n):
        try:
            took.append(upload(olga, "big", n, size))
        except Exception as e:  # noqa: BLE001 - every refusal is counted
            errors.append(str(e))

    # One request that touches nothing tells a busy process from a busy database.
    idle = []

    def probe():
        while not done.is_set():
            try:
                idle.append(timed(lambda: request("GET", "/health", olga))[0])
                probes.append(timed(lambda: request("GET", f"/api/items/{ids[len(probes) % len(ids)]}", olga))[0])
            except Exception as e:  # noqa: BLE001
                errors.append(f"while uploading: {e}")
            time.sleep(0.05)

    watcher = threading.Thread(target=probe)
    watcher.start()
    threads = [threading.Thread(target=one, args=(n,)) for n in range(uploaders)]
    seconds, _ = timed(lambda: [t.start() for t in threads] and [t.join() for t in threads])
    done.set()
    watcher.join()
    measured(f"{uploaders} uploads of {mb_each} MB at once",
             f"{len(took)} finished, {seconds:.0f} s, {len(took) * size / 1e6 / seconds:.0f} MB/s together, slowest {max(took, default=0):.0f} s")
    for what, times in [("/health", idle), ("open an item", probes)]:
        if times:
            measured(f"{what} during the uploads, median / 99 % / worst ({len(times)} times)",
                     f"{quantile(times, 0.5) * 1000:.0f} / {quantile(times, 0.99) * 1000:.0f} / {max(times) * 1000:.0f} ms")
    measured("requests refused or failed during the uploads", f"{len(errors)}" + (f", first: {errors[0][:200]}" if errors else ""))
    measured("server memory at most", f"{server.peak_mb():.0f} MB")
    server.stop()

    server = Server()
    measured("start again after the uploads", f"{server.started_in:.1f} s")
    server.stop()

    print("\n| what | measured |\n|---|---|")
    table = "\n".join(f"| {what} | {value} |" for what, value in rows)
    print(table)
    (WORK / "load.md").write_text(f"| what | measured |\n|---|---|\n{table}\n")


if __name__ == "__main__":
    main()
