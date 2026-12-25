#!/usr/bin/env python3
"""How often is a screen or a number plate left readable, and how much else is hidden?
Open Images V7 validation.

Images are CC BY 2.0 and annotations CC BY 4.0; neither is stored in the repository.
    python3 bench/things/measure.py run --data DIR      # detect (downloads, needs cargo)
    python3 bench/things/measure.py report --data DIR   # choose a rule and measure it (numpy)

As for faces, a rule is chosen on one set of images and reported on another.
"""
import argparse, csv, hashlib, json, os, platform, subprocess, sys
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
sys.path.insert(0, str(HERE.parent / "faces"))
from measure import BOXES, IMAGE, fetch  # noqa: E402

KINDS = {
    # Television, computer monitor, laptop, mobile phone, tablet computer.
    "screens": ("/m/07c52", "/m/02522", "/m/01c648", "/m/050k8", "/m/0bh9flk"),
    # Vehicle registration plate.
    "plates": ("/m/01jfm_",),
}
SAMPLE = 500


def boxes_by_image(table, labels):
    """Images whose things of these labels are all single real ones: no groups, no drawings."""
    images, skip = {}, set()
    with open(table, newline="") as f:
        for r in csv.DictReader(f):
            if r["LabelName"] not in labels:
                continue
            if r["IsGroupOf"] == "1" or r["IsDepiction"] == "1":
                skip.add(r["ImageID"])
                continue
            x0, x1, y0, y1 = (float(r[k]) for k in ("XMin", "XMax", "YMin", "YMax"))
            images.setdefault(r["ImageID"], []).append((x0, y0, x1 - x0, y1 - y0))
    return {k: v for k, v in images.items() if k not in skip}


def run(data):
    images = data / "images"
    images.mkdir(parents=True, exist_ok=True)
    table = fetch(BOXES, data / "validation-boxes.csv")
    truth, sets = {}, {}
    for kind, labels in KINDS.items():
        truth[kind] = boxes_by_image(table, labels)
        ordered = sorted(truth[kind], key=lambda k: hashlib.sha256(k.encode()).hexdigest())
        half = min(SAMPLE, len(ordered) // 2)
        sets[kind] = {"test": ordered[:half], "tune": ordered[half : 2 * half]}
        print(f"{kind}: {len(ordered)} images with them, {half} to choose on and {half} to measure on", flush=True)
    chosen = sorted({k for s in sets.values() for keys in s.values() for k in keys})
    with ThreadPoolExecutor(16) as pool:
        list(pool.map(lambda k: fetch(IMAGE.format(k), images / f"{k}.jpg"), chosen))
    subprocess.run(["cargo", "build", "--release", "--locked", "-p", "custody-video", "--example", "detect_things"],
                   cwd=ROOT, check=True)
    target = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target"))
    binary = target / "release/examples/detect_things"
    workers = max(1, (os.cpu_count() or 2))

    def part(i):
        paths = "".join(f"{images / f'{k}.jpg'}\n" for k in chosen[i::workers])
        return subprocess.run([binary], input=paths, stdout=subprocess.PIPE, text=True, check=True).stdout

    with ThreadPoolExecutor(workers) as pool:
        lines = "".join(pool.map(part, range(workers))).splitlines()
    found = {Path(r["path"]).stem: r for r in map(json.loads, lines)}
    with open(data / "detections.jsonl", "w") as f:
        for kind, halves in sets.items():
            for name, keys in halves.items():
                for k in keys:
                    record = found[k] | {"path": k, "kind": kind, "set": name, "truth": truth[kind][k]}
                    f.write(json.dumps(record, separators=(",", ":")) + "\n")
    print(f"{len(found)} images on {platform.machine()} {platform.system()}, {workers} at a time")


def main():
    p = argparse.ArgumentParser()
    p.add_argument("step", choices=["run"])
    p.add_argument("--data", type=Path, required=True)
    args = p.parse_args()
    run(args.data)


if __name__ == "__main__":
    main()
