#!/usr/bin/env python3
"""How well can sound be taken out by choosing words? Runs in .github/workflows/speech.yml.

    measure.py timing     # how far the model's word times are from where the words are
    measure.py muting wav2vec|whisper   # can this other model still hear a word after it was taken out
    measure.py names      # how many spoken names and dates the suggestions find (Earnings-21)
    measure.py synthetic  # the same for phone numbers, birth dates, addresses (made-up, spoken by a voice model)

WHISPER is whisper-cli, MODELS the folder with its models, SPEECH the built example program
of custody-video, which runs the product's own transcription, suggestions and muting.
"""

import difflib
import json
import os
import random
import re
import subprocess
import sys
import tarfile
import urllib.request
import wave
import zipfile
from pathlib import Path

WORK = Path(os.environ.get("WORK", "target/speech")).resolve()
SEED = 20261226
OPENSLR = "https://www.openslr.org/resources/12/"  # LibriSpeech, CC BY 4.0
ALIGNMENTS = "https://zenodo.org/records/2619474/files/librispeech_alignments.zip"  # CC BY 4.0
EARNINGS = "https://raw.githubusercontent.com/revdotcom/speech-datasets/c05ab6fd8b4b627d123c922a22a39e993dd37635/earnings21/"  # CC BY-SA 4.0
CALLS = ["4387332", "4366522", "4366893", "4367535"]  # the four shortest of its eval10
PIPER = "https://github.com/rhasspy/piper/releases/download/2023.11.14-2/piper_linux_x86_64.tar.gz"  # MIT
VOICE = "https://huggingface.co/rhasspy/piper-voices/resolve/v1.0.0/en/en_US/ljspeech/medium/en_US-ljspeech-medium.onnx"  # LJSpeech, public domain


def run(*args, **kwargs):
    return subprocess.run([str(a) for a in args], check=True, **kwargs)


def fetch(url, name):
    path = WORK / name
    if not path.exists():
        print("download", url, flush=True)
        urllib.request.urlretrieve(url, path.with_suffix(".part"))
        path.with_suffix(".part").rename(path)
    return path


def bare(word):
    return re.sub(r"[^a-z0-9']", "", word.lower()).strip("'")


def align(reference, hypothesis):
    """Pairs (i, j) of words that are the same, in order."""
    matcher = difflib.SequenceMatcher(a=[bare(w) for w in reference], b=[bare(w) for w in hypothesis], autojunk=False)
    return [(block.a + k, block.b + k) for block in matcher.get_matching_blocks() for k in range(block.size)]


def quantile(values, q):
    values = sorted(values)
    return values[min(len(values) - 1, int(q * len(values)))]


# ---- LibriSpeech ----

def librispeech(split, count):
    """`count` utterances with the words of their forced alignment: (name, flac, [(word, from, to)])."""
    archive = fetch(OPENSLR + f"{split}.tar.gz", f"{split}.tar.gz")
    if not (WORK / "LibriSpeech" / split).exists():
        with tarfile.open(archive) as tar:
            tar.extractall(WORK, filter="data")
    zipped = fetch(ALIGNMENTS, "alignments.zip")
    with zipfile.ZipFile(zipped) as z:
        names = {Path(n).stem: n for n in z.namelist() if n.startswith(f"{split}/") and n.endswith(".TextGrid")}
        flacs = sorted((WORK / "LibriSpeech" / split).rglob("*.flac"))
        random.Random(SEED).shuffle(flacs)
        chosen = []
        for flac in flacs:
            if flac.stem not in names:
                continue
            words = textgrid_words(z.read(names[flac.stem]).decode())
            if len(words) >= 3:
                chosen.append((flac.stem, flac, words))
            if len(chosen) == count:
                break
    return chosen


def textgrid_words(text):
    tier = text.split('name = "words"', 1)[1].split("item [", 1)[0]
    found = re.findall(r'xmin = ([\d.]+)\s+xmax = ([\d.]+)\s+text = "([^"]*)"', tier)
    return [(w, float(a), float(b)) for a, b, w in found if w and w not in ("<unk>", "sil", "sp")]


def seconds_of(path):
    out = run("ffprobe", "-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0", path, capture_output=True, text=True)
    return float(out.stdout)


def matroska(source, target):
    """The sound unchanged, beside a small black picture: the service reads videos."""
    if not target.exists():
        target.parent.mkdir(parents=True, exist_ok=True)
        run("ffmpeg", "-v", "error", "-f", "lavfi", "-t", f"{seconds_of(source) + 1:.2f}", "-i", "color=black:s=64x64:r=2",
            "-i", source, "-map", "0:v", "-map", "1:a", "-c:v", "libx264", "-preset", "ultrafast", "-c:a", "copy", target)
    return target


def product(files, out, model="ggml-base.en.bin"):
    """What the product writes out for each file, by the file's name."""
    missing = [f for f in files if not (out / f"{f.stem}.json").exists()]
    for start in range(0, len(missing), 50):
        run(os.environ["SPEECH"], "write", os.environ["WHISPER"], Path(os.environ["MODELS"]) / model, out, *missing[start:start + 50])
    return {f.stem: json.loads((out / f"{f.stem}.json").read_text()) for f in files}


def wav(source, target):
    run("ffmpeg", "-v", "error", "-y", "-i", source, "-map", "0:a:0", "-ar", "16000", "-ac", "1", target)
    return target


# ---- timing ----

def whisper_json(wave_file, out, *flags, model="ggml-base.en.bin"):
    run(os.environ["WHISPER"], "-m", Path(os.environ["MODELS"]) / model, "-f", wave_file, "-of", out,
        "-l", "en", "-np", "-ng", "-t", str(os.cpu_count()), *flags, stdout=subprocess.DEVNULL)
    return json.loads(Path(f"{out}.json").read_bytes().decode(errors="replace"))


def by_dtw(said):
    words = []
    for segment in said["transcription"]:
        last = segment["offsets"]["from"] / 1000
        open_word = False
        for token in segment.get("tokens", []):
            if token["text"].startswith("[_"):
                continue
            at = token.get("t_dtw", -1) / 100
            at = at if at >= 0 else token["offsets"]["to"] / 1000
            if open_word and not token["text"].startswith(" "):
                words[-1]["text"] += token["text"]
                words[-1]["to"] = max(words[-1]["to"], at)
            else:
                words.append({"text": token["text"].strip(), "from": last, "to": at})
            open_word, last = True, at
    return [w for w in words if bare(w["text"])]


def by_segment(said):
    return [{"text": s["text"].strip(), "from": s["offsets"]["from"] / 1000, "to": s["offsets"]["to"] / 1000}
            for s in said["transcription"] if bare(s["text"])]


def timing():
    utterances = librispeech("dev-clean", 300)
    files = [matroska(flac, WORK / "dev" / f"{name}.mka") for name, flac, _ in utterances]
    written = product(files, WORK / "dev-said")
    methods = {"token times (the product)": lambda n: written[n]["words"]}
    dtw, segment = {}, {}
    for name, flac, _ in utterances:
        sound = wav(flac, WORK / "dev" / f"{name}.wav")
        dtw[name] = by_dtw(whisper_json(sound, WORK / "dev" / f"{name}.dtw", "-ojf", "-dtw", "base.en"))
        segment[name] = by_segment(whisper_json(sound, WORK / "dev" / f"{name}.ml1", "-ml", "1", "-sow", "-oj"))
    methods["attention times (DTW)"] = dtw.__getitem__
    methods["one word per segment (-ml 1)"] = segment.__getitem__

    pads = [0, 0.05, 0.1, 0.15, 0.2, 0.25, 0.3, 0.4, 0.5, 0.75]
    total = sum(len(words) for _, _, words in utterances)
    print(f"\n## Word times, dev-clean, {len(utterances)} utterances, {total} words, base.en\n")
    print("| method | words heard right | start late, 50/95/99 % (s) | end early, 50/95/99 % (s) |")
    print("|---|---|---|---|")
    coverage = []
    for label, words_of in methods.items():
        late, early = [], []
        for name, _, truth in utterances:
            said = words_of(name)
            for i, j in align([w for w, _, _ in truth], [w["text"] for w in said]):
                late.append(said[j]["from"] - truth[i][1])
                early.append(truth[i][2] - said[j]["to"])
        row = lambda xs: " / ".join(f"{quantile(xs, q):.2f}" for q in (0.5, 0.95, 0.99))
        print(f"| {label} | {len(late) / total:.1%} | {row(late)} | {row(early)} |")
        coverage.append((label, [sum(a <= p and b <= p for a, b in zip(late, early)) / len(late) for p in pads]))
    print("\nShare of the words wholly inside their stretch, by the margin added on both sides:\n")
    print("| method | " + " | ".join(f"{p} s" for p in pads) + " |")
    print("|---|" + "---|" * len(pads))
    for label, shares in coverage:
        print(f"| {label} | " + " | ".join(f"{s:.1%}" for s in shares) + " |")


# ---- can it still be heard ----

def hear_wav2vec(files):
    import torch
    from transformers import Wav2Vec2ForCTC, Wav2Vec2Processor

    name = "facebook/wav2vec2-large-960h-lv60-self"  # Apache-2.0
    processor = Wav2Vec2Processor.from_pretrained(name)
    model = Wav2Vec2ForCTC.from_pretrained(name).eval()
    heard = []
    for path in files:
        with wave.open(str(path)) as w:
            samples = torch.frombuffer(bytearray(w.readframes(w.getnframes())), dtype=torch.int16).float() / 32768
        values = processor(samples.numpy(), sampling_rate=16000, return_tensors="pt").input_values
        with torch.no_grad():
            best = model(values).logits.argmax(-1)
        heard.append(processor.batch_decode(best)[0].split())
    return heard


def hear_whisper(files):
    out = []
    for path in files:
        said = whisper_json(path, path.with_suffix(".small"), "-oj", model="ggml-small.en.bin")
        out.append(" ".join(s["text"] for s in said["transcription"]).split())
    return out


COMMON = set("that with have this from they were which their there would about could other into than then them these some what when your said been more very like only over such upon little just also must".split())


def muting():
    listener, hear, count = {
        "wav2vec": ("wav2vec2 large", hear_wav2vec, 400),
        "whisper": ("whisper small.en", hear_whisper, 120),
    }[sys.argv[2]]
    utterances = librispeech("test-clean", 400)
    files = [matroska(flac, WORK / "test" / f"{name}.mkv") for name, flac, _ in utterances]
    written = product(files, WORK / "test-said")
    rng = random.Random(SEED)
    chosen, jobs = [], []
    matched_words = total_words = 0
    for (name, flac, truth), source in zip(utterances, files):
        said, pad = written[name]["words"], written[name]["pad"]
        pairs = align([w for w, _, _ in truth], [w["text"] for w in said])
        matched_words += len(pairs)
        total_words += len(truth)
        # A reviewer can only choose a word that the transcript shows.
        targets = [(i, j) for i, j in pairs if len(bare(truth[i][0])) >= 4 and bare(truth[i][0]) not in COMMON]
        if not targets:
            continue
        i, j = rng.choice(targets)
        spans = {
            "not muted": None,
            "the word's own times, no margin": (said[j]["from"], said[j]["to"]),
            f"the product: {pad[0]} s before, {pad[1]} s after": (max(0, said[j]["from"] - pad[0]), said[j]["to"] + pad[1]),
            "the true boundaries of the word": (truth[i][1], truth[i][2]),
        }
        outputs = {}
        for k, (label, span) in enumerate(spans.items()):
            if span is None:
                outputs[label] = (source, None)
                continue
            target = WORK / "muted" / f"{name}-{k}.mp4"
            jobs.append({"input": str(source), "output": str(target), "spans": [list(span)]})
            outputs[label] = (target, span)
        chosen.append((name, truth, i, outputs))
    (WORK / "muted").mkdir(exist_ok=True)
    (WORK / "jobs.json").write_text(json.dumps(jobs))
    run(os.environ["SPEECH"], "mute", WORK / "jobs.json")

    print(f"\n## After muting, test-clean, {len(chosen)} utterances, one chosen word each\n")
    print(f"The transcript (base.en) shows {matched_words / total_words:.1%} of the words as they were said; only those can be chosen from it.\n")
    labels = list(chosen[0][3])
    chosen = chosen[:count]
    print(f"\n### {listener}, {len(chosen)} words\n")
    print("| what was taken out | the word is still heard | other words lost with it, per word |")
    print("|---|---|---|")
    for label in labels:
        sounds = [wav(outputs[label][0], WORK / "muted" / f"{name}-{labels.index(label)}.wav") for name, _, _, outputs in chosen]
        still = lost = 0
        for words, (name, truth, i, outputs) in zip(hear(sounds), chosen):
            still += any(a == i for a, _ in align([w for w, _, _ in truth], words))
            span = outputs[label][1]
            if span:
                lost += sum(k != i and span[0] <= (a + b) / 2 < span[1] for k, (_, a, b) in enumerate(truth))
        print(f"| {label} | {still}/{len(chosen)} = {still / len(chosen):.1%} | {lost / len(chosen):.2f} |", flush=True)


# ---- suggestions on real speech ----

def names():
    calls = []
    for call in CALLS:
        sound = matroska(fetch(EARNINGS + f"media/{call}.mp3", f"{call}.mp3"), WORK / "calls" / f"{call}.mka")
        nlp = fetch(EARNINGS + f"transcripts/nlp_references/{call}.nlp", f"{call}.nlp").read_text()
        tags = json.loads(fetch(EARNINGS + f"transcripts/wer_tags/{call}.wer_tag.json", f"{call}.tags.json").read_text())
        rows = [line.split("|") for line in nlp.splitlines()[1:]]
        tokens = [r[0] for r in rows]
        entities = {}
        for at, row in enumerate(rows):
            for tag in re.findall(r"'(\d+)'", row[-1]):
                entities.setdefault(tag, (tags[tag]["entity_type"], []))[1].append(at)
        calls.append((call, sound, tokens, entities))
    written = product([c[1] for c in calls], WORK / "calls-said")

    kinds = ["PERSON", "DATE naming a month", "DATE without a month"]
    score = {k: {"all": 0, "whole": 0, "part": 0, "none": 0, "not written": 0} for k in kinds}
    proper = {"PERSON", "ORG", "GPE", "LOC", "NORP", "PRODUCT", "EVENT", "FAC", "WORK_OF_ART", "LAW", "LANGUAGE", "DATE", "MONEY", "TIME"}
    name_words = name_right = words = 0
    for call, _, tokens, entities in calls:
        said = written[call]["words"]
        words += len(said)
        match = dict(align(tokens, [w["text"] for w in said]))
        suggested = {j for s in written[call]["suggestions"] for j in range(s["first"], s["last"] + 1)}
        named = {j for s in written[call]["suggestions"] if s["why"] == "name" for j in range(s["first"], s["last"] + 1)}
        right = {match[i] for kind, at in entities.values() if kind in proper for i in at if i in match}
        name_words += len(named)
        name_right += len(named & right)
        for kind, at in entities.values():
            if kind == "DATE":
                month = any(bare(tokens[i]).title() in MONTH for i in at)
                kind = "DATE naming a month" if month else "DATE without a month"
            if kind not in score:
                continue
            here = [match[i] for i in at if i in match]
            row = score[kind]
            row["all"] += 1
            if not here:
                row["not written"] += 1
            elif len(here) == len(at) and all(j in suggested for j in here):
                row["whole"] += 1
            elif any(j in suggested for j in here):
                row["part"] += 1
            else:
                row["none"] += 1
    print(f"\n## Suggestions on real speech: Earnings-21, calls {', '.join(CALLS)}, {words} words written out\n")
    print("| spoken | in the calls | suggested whole | in part | missed | not written out right, so not suggestible as said |")
    print("|---|---|---|---|---|---|")
    for kind, row in score.items():
        share = lambda n: f"{n} ({n / row['all']:.0%})"
        print(f"| {kind.lower()} | {row['all']} | {share(row['whole'])} | {share(row['part'])} | {share(row['none'])} | {share(row['not written'])} |")
    print(f"\nOf {name_words} words suggested as names, {name_right / max(1, name_words):.0%} are inside something the references mark as a name, place, organisation, date or amount.")


# ---- suggestions on made-up details ----

FIRST = "Dana Marcus Priya Kevin Aisha Tomas Grace Hector Mei Owen Fatima Jamal Ingrid Ravi Lucia Sean Nadia Pavel Keisha Amir".split()
LAST = "Okafor Reyes Nguyen Kowalski Haddad Lindqvist Mbeki Carter Alvarez Petrov Brennan Sato Delgado Iyer Novak Fraser Ortiz Kamara Weiss Tanaka".split()
STREET = ["Maple Street", "Oak Avenue", "Cedar Road", "Elm Drive", "Willow Lane", "River Boulevard", "King Court", "Mill Way", "Park Place", "Hill Circle"]
MONTH = "January February March April May June July August September October November December".split()
ONES = "zero one two three four five six seven eight nine".split()
DAYS = "first second third fourth fifth sixth seventh eighth ninth tenth eleventh twelfth thirteenth fourteenth fifteenth sixteenth seventeenth eighteenth nineteenth twentieth".split()
TENS = "twenty thirty forty fifty sixty seventy eighty ninety".split()


def two(n):
    if n < 10:
        return "oh " + ONES[n]
    teens = "ten eleven twelve thirteen fourteen fifteen sixteen seventeen eighteen nineteen".split()
    return teens[n - 10] if n < 20 else TENS[n // 10 - 2] + ("" if n % 10 == 0 else " " + ONES[n % 10])


def made_up(rng):
    """(kind, before, the detail, after)"""
    digits = lambda n: " ".join(rng.choice(ONES) for _ in range(n))
    for _ in range(40):
        yield "phone number", "Please call me back on", f"{digits(3)}, {digits(4)}", "when you get this."
        yield "date of birth", "My date of birth is", f"{rng.choice(MONTH)} {rng.choice(DAYS)}, nineteen {two(rng.randrange(40, 100))}", "if you need it."
        yield "address", "The man now lives at", f"{two(rng.randrange(10, 100))} {rng.choice(STREET)}", "near the school."
        yield "name after my name is", "Hello, my name is", f"{rng.choice(FIRST)} {rng.choice(LAST)}", "and I saw it happen."
        yield "name inside a sentence", "I was talking with", f"{rng.choice(FIRST)} {rng.choice(LAST)}", "before the car arrived."
        yield "nothing", "We waited by the door for a while", "", "and then we all went home."


def synthetic():
    if not (WORK / "piper").exists():
        with tarfile.open(fetch(PIPER, "piper.tar.gz")) as tar:
            tar.extractall(WORK, filter="data")
    voice = fetch(VOICE, "voice.onnx")
    fetch(VOICE + ".json", "voice.onnx.json")
    sentences = list(made_up(random.Random(SEED)))
    files = []
    (WORK / "made").mkdir(exist_ok=True)
    for n, (_, before, detail, after) in enumerate(sentences):
        sound = WORK / "made" / f"{n:03}.wav"
        if not sound.exists():
            text = " ".join(p for p in (before, detail, after) if p)
            run(WORK / "piper" / "piper", "--model", voice, "--output_file", sound, input=text, text=True, capture_output=True)
        files.append(matroska(sound, WORK / "made" / f"{n:03}.mka"))
    written = product(files, WORK / "made-said")
    score = {}
    for n, (kind, before, detail, after) in enumerate(sentences):
        said, suggestions = written[f"{n:03}"]["words"], written[f"{n:03}"]["suggestions"]
        row = score.setdefault(kind, {"all": 0, "whole": 0, "part": 0, "none": 0, "not written": 0})
        row["all"] += 1
        suggested = {j for s in suggestions for j in range(s["first"], s["last"] + 1)}
        if kind == "nothing":
            row["part" if suggested else "none"] += 1
            continue
        # The detail is what the model wrote between the words before it and those after.
        carrier = before.split() + after.split()
        pairs = align(carrier, [w["text"] for w in said])
        split = len(before.split())
        start = max((j for i, j in pairs if i < split), default=-1) + 1
        end = min((j for i, j in pairs if i >= split and j >= start), default=len(said))
        here = range(start, end)
        if not here:
            row["not written"] += 1
        elif all(j in suggested for j in here):
            row["whole"] += 1
        elif any(j in suggested for j in here):
            row["part"] += 1
        else:
            row["none"] += 1
            print("missed:", kind, "|", " ".join(said[j]["text"] for j in here), file=sys.stderr)
    print("\n## Suggestions on made-up details, spoken by a voice model (piper, LJSpeech voice): not real speech\n")
    print("| detail | sentences | suggested whole | in part | missed | not written out |")
    print("|---|---|---|---|---|---|")
    for kind, row in score.items():
        if kind != "nothing":
            share = lambda k: f"{row[k]} ({row[k] / row['all']:.0%})"
            print(f"| {kind} | {row['all']} | {share('whole')} | {share('part')} | {share('none')} | {share('not written')} |")
    row = score["nothing"]
    print(f"\nOf {row['all']} sentences with no such detail, {row['part']} got a suggestion.")


if __name__ == "__main__":
    WORK.mkdir(parents=True, exist_ok=True)
    {"timing": timing, "muting": muting, "names": names, "synthetic": synthetic}[sys.argv[1]]()
