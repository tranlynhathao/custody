#!/usr/bin/env python3
"""How many more faces are left visible when the picture looks like a body camera's?

The 1,000 Open Images pictures of `bench/faces`, degraded on purpose, searched as the service
searches them. Images are CC BY 2.0 and annotations CC BY 4.0; neither is stored in the
repository.
    python3 bench/conditions/measure.py run --condition NAME --data DIR   # one condition
    python3 bench/conditions/measure.py report --data DIR                 # all of them together
"""
import argparse, csv, hashlib, io, json, math, os, subprocess, sys
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
sys.path.insert(0, str(HERE.parent / "faces"))
from measure import BOXES, IMAGE, SAMPLE, faces_by_image, fetch  # noqa: E402

# What person.rs and redact.rs do with what the detectors report.
FACE, PERSON, TALL, WIDE, RATIO, MARGIN = 0.3, 0.2, 0.24, 0.9, 0.8, 0.15
# Frames darker than this on average are brightened before the search.
DARK, AIM, MOST = 60.0, 100.0, 8.0

# Each kind of damage at three strengths. Motion blur is a length in percent of the picture's
# width, darkness the share of the light left and the grain added (in levels of 256), compression
# the quality factor of H.264 (higher is worse), tilt the angle in degrees.
CONDITIONS = {
    "clean": None,
    "blur-0.5": ("blur", 0.005), "blur-1": ("blur", 0.01), "blur-2": ("blur", 0.02),
    "dark-30": ("dark", 0.30, 3.0), "dark-10": ("dark", 0.10, 4.0), "dark-5": ("dark", 0.05, 5.0),
    "h264-33": ("h264", 33), "h264-40": ("h264", 40), "h264-47": ("h264", 47),
    "tilt-10": ("tilt", 10), "tilt-25": ("tilt", 25), "tilt-45": ("tilt", 45),
}
# The same damage with the frame brightened first, as a remedy to compare.
CONDITIONS |= {f"{name}+brightened": CONDITIONS[name] for name in ("dark-30", "dark-10", "dark-5")}


def damage(picture, key, condition):
    """The degraded picture, as a PIL image. The same for a given picture and condition."""
    import numpy as np
    from PIL import Image

    if condition is None:
        return picture
    kind = condition[0]
    if kind == "blur":
        length = max(2, round(picture.width * condition[1]))
        pixels = np.asarray(picture, np.float32)
        total = np.zeros_like(pixels)
        # Along a line at 30 degrees, as when a walking wearer turns.
        for i in range(length):
            dx, dy = round((i - length / 2) * 0.866), round((i - length / 2) * 0.5)
            total += np.roll(pixels, (dy, dx), (0, 1))
        return Image.fromarray((total / length + 0.5).astype(np.uint8))
    if kind == "dark":
        light, grain = condition[1], condition[2]
        noise = np.random.default_rng(int(hashlib.sha256(key.encode()).hexdigest()[:8], 16))
        pixels = np.asarray(picture, np.float32) * light + noise.normal(0, grain, (picture.height, picture.width, 3))
        return Image.fromarray(np.clip(pixels + 0.5, 0, 255).astype(np.uint8))
    if kind == "h264":
        even = picture.crop((0, 0, picture.width & ~1, picture.height & ~1))
        encode = ["ffmpeg", "-loglevel", "error", "-f", "rawvideo", "-pix_fmt", "rgb24", "-s",
                  f"{even.width}x{even.height}", "-i", "-", "-frames:v", "1", "-c:v", "libx264",
                  "-crf", str(condition[1]), "-pix_fmt", "yuv420p", "-f", "h264", "-"]
        stream = subprocess.run(encode, input=even.tobytes(), stdout=subprocess.PIPE, check=True).stdout
        decode = ["ffmpeg", "-loglevel", "error", "-f", "h264", "-i", "-", "-f", "rawvideo", "-pix_fmt", "rgb24", "-"]
        raw = subprocess.run(decode, input=stream, stdout=subprocess.PIPE, check=True).stdout
        whole = picture.copy()
        whole.paste(Image.frombytes("RGB", even.size, raw))
        return whole
    return picture.rotate(condition[1], resample=Image.BILINEAR)


def brighten(picture):
    """As redact::brightened: a dark frame is multiplied up before the detectors see it."""
    import numpy as np
    from PIL import Image

    pixels = np.asarray(picture, np.float32)
    mean = float(pixels.mean())
    if mean >= DARK:
        return picture
    return Image.fromarray(np.clip(pixels * min(MOST, AIM / max(mean, 1.0)) + 0.5, 0, 255).astype(np.uint8))


def images_and_truth(data):
    images = data / "images"
    images.mkdir(parents=True, exist_ok=True)
    truth = faces_by_image(fetch(BOXES, data / "validation-boxes.csv"))
    ordered = sorted(truth, key=lambda k: hashlib.sha256(k.encode()).hexdigest())
    return images, truth, ordered[:SAMPLE]


def run(data, name):
    from PIL import Image

    images, truth, chosen = images_and_truth(data)
    with ThreadPoolExecutor(16) as pool:
        list(pool.map(lambda k: fetch(IMAGE.format(k), images / f"{k}.jpg"), chosen))
    damaged = data / "damaged"
    damaged.mkdir(exist_ok=True)

    def make(k):
        picture = Image.open(images / f"{k}.jpg").convert("RGB")
        picture = damage(picture, k, CONDITIONS[name])
        if name.endswith("+brightened"):
            picture = brighten(picture)
        picture.save(damaged / f"{k}.png", compress_level=1)

    with ThreadPoolExecutor(os.cpu_count() or 2) as pool:
        list(pool.map(make, chosen))
    subprocess.run(["cargo", "build", "--release", "--locked", "-p", "custody-video", "--example", "detect_images"],
                   cwd=ROOT, check=True)
    target = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target"))
    binary = target / "release/examples/detect_images"
    model = f"s:640:{ROOT / 'crates/custody-video/model/yolox_s.onnx'}"
    workers = max(1, os.cpu_count() or 2)

    def part(i):
        paths = "".join(f"{damaged / f'{k}.png'}\n" for k in chosen[i::workers])
        return subprocess.run([binary, model], input=paths, stdout=subprocess.PIPE, text=True, check=True).stdout

    with ThreadPoolExecutor(workers) as pool:
        lines = "".join(pool.map(part, range(workers))).splitlines()
    with open(data / f"{name}.jsonl", "w") as f:
        for r in map(json.loads, lines):
            k = Path(r["path"]).stem
            keep = {x: r[x] for x in ("width", "height", "faces", "s", "s_closer")}
            f.write(json.dumps(keep | {"path": k, "truth": truth[k]}, separators=(",", ":")) + "\n")
    print(f"{name}: {len(lines)} images")


def areas(record):
    """What would be pixelated, as fractions of the picture."""
    faces = [f for f in record["faces"] + record["s_closer"] if f[4] >= FACE]
    boxes = [f[:4] for f in faces]
    for x, y, w, h, score in record["s"]:
        if score < PERSON:
            continue
        aspect = record["width"] / record["height"]
        tall = min(h * TALL, w * aspect * WIDE)
        wide = min(w, tall * RATIO / aspect)
        boxes.append((x + (w - wide) / 2, y, wide, tall))
    return [(x - w * MARGIN, y - h * MARGIN, w * (1 + 2 * MARGIN), h * (1 + 2 * MARGIN)) for x, y, w, h in boxes]


def measure(records, tilt):
    """The share of faces less than 80 % covered, by height, and how much else is hidden."""
    import numpy as np

    grid = 320
    cells = (np.arange(grid) + 0.5) / grid
    steps = (np.arange(20) + 0.5) / 20
    angle = math.radians(tilt)
    cos, sin = math.cos(angle), math.sin(angle)
    left, outside = [], 0.0
    for record in records:
        width, height = record["width"], record["height"]
        mask = np.zeros((grid, grid), bool)
        for x, y, w, h in areas(record):
            c0, r0 = max(0, round(x * grid)), max(0, round(y * grid))
            c1, r1 = min(grid, round((x + w) * grid)), min(grid, round((y + h) * grid))
            mask[r0:max(r1, r0 + 1), c0:max(c1, c0 + 1)] = True
        # Where each cell of the damaged picture was before it was turned about the middle.
        qx, qy = np.meshgrid(cells * width, cells * height)
        ex, ey = qx - width / 2, qy - height / 2
        px = (width / 2 + cos * ex - sin * ey) / width
        py = (height / 2 + sin * ex + cos * ey) / height
        real = np.zeros((grid, grid), bool)
        for x, y, w, h in record["truth"]:
            real |= ((px >= x - w * MARGIN) & (px <= x + w * (1 + MARGIN))
                     & (py >= y - h * MARGIN) & (py <= y + h * (1 + MARGIN)))
            # And where points of the face went.
            fx, fy = np.meshgrid((x + steps * w) * width - width / 2, (y + steps * h) * height - height / 2)
            tx = (width / 2 + cos * fx + sin * fy) / width
            ty = (height / 2 - sin * fx + cos * fy) / height
            inside = (tx >= 0) & (tx < 1) & (ty >= 0) & (ty < 1)
            if tilt == 0:
                # Exactly as bench/faces counts, so that the clean row is its row.
                c0, r0 = max(0, round(x * grid)), max(0, round(y * grid))
                c1, r1 = min(grid, round((x + w) * grid)), min(grid, round((y + h) * grid))
                covered = mask[r0:max(r1, r0 + 1), c0:max(c1, c0 + 1)].mean()
                left.append((round(h * height), covered < 0.8))
            elif inside.mean() >= 0.5:
                column = (tx[inside] * grid).astype(int)
                row = (ty[inside] * grid).astype(int)
                left.append((round(h * height), mask[row, column].mean() < 0.8))
        outside += (mask & ~real).mean()
    small = [missed for px, missed in left if px < 32]
    return sum(m for _, m in left) / len(left), len(left), sum(small) / len(small), outside / len(records)


def report(data):
    rows = ["| Condition | Faces | Left visible | Left visible, under 32 px | Hidden that is no annotated face |",
            "|---|---|---|---|---|"]
    for name, condition in CONDITIONS.items():
        path = next(data.rglob(f"{name}.jsonl"), None)
        if path is None:
            raise SystemExit(f"no results for {name}")
        records = [json.loads(line) for line in open(path)]
        tilt = condition[1] if condition and condition[0] == "tilt" else 0
        every, faces, small, outside = measure(records, tilt)
        rows.append(f"| {name} | {faces} | {100 * every:.1f} % | {100 * small:.1f} % | {100 * outside:.1f} % |")
    out = [
        f"The {SAMPLE} test images of `bench/faces`, searched as the service searches them, after damaging each on purpose "
        "(see `measure.py` for what each name means). A face counts as left visible when less than 80 % of its annotated "
        "box would be pixelated. Faces that a tilt moves mostly out of the picture are not counted.",
        "",
        *rows,
    ]
    (HERE / "results.md").write_text("\n".join(out) + "\n")
    print("\n".join(out))


def main():
    p = argparse.ArgumentParser()
    p.add_argument("step", choices=["run", "report", "names"])
    p.add_argument("--condition", choices=list(CONDITIONS))
    p.add_argument("--data", type=Path)
    args = p.parse_args()
    if args.step == "names":
        print(json.dumps(list(CONDITIONS)))
    elif args.step == "run":
        run(args.data, args.condition)
    else:
        report(args.data)


if __name__ == "__main__":
    main()
