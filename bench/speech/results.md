# Taking out sound by chosen words

The service writes out what is said with whisper.cpp v1.9.6 and `base.en`, a person picks words, and the stretch under them is silenced in the copy. [measure.py](measure.py) asks how far off the word times are, whether **another** model still hears a muted word, and what the suggestions miss. It runs the product's own code on GitHub runners ([speech.yml](../../.github/workflows/speech.yml), pushed to branch `speech-bench`).

Those runs built whisper.cpp for the runner's own processor; it is now built for any x86-64 with AVX2, which can change a word here and there.

```sh
scripts/whisper.sh whisper base.en small.en
cargo build --release -p custody-video --example speech
python3 bench/speech/measure.py timing|muting whisper|muting wav2vec|names|synthetic   # WHISPER, MODELS, SPEECH point at the above
```

Data: [LibriSpeech](https://www.openslr.org/12) (CC BY 4.0) with [word alignments](https://zenodo.org/records/2619474) (CC BY 4.0), and four calls of [Earnings-21](https://github.com/revdotcom/speech-datasets/tree/main/earnings21) (CC BY-SA 4.0). Neither is body-camera sound: **read out books and telephone calls with investors are far cleaner than a street**, so expect worse.

## After muting, can the word still be heard?

test-clean, one word of four letters or more in each utterance, chosen from what the transcript shows. Run 51906159229.

base.en wrote out 95.8 % of the words as said; only those can be chosen.

| What was taken out | Still heard by wav2vec2 large (399 words) | Still heard by Whisper small.en (120 words) | Other words lost per chosen word |
|---|---|---|---|
| nothing | 98.7 % | 98.3 % | 0 |
| the word's own times | 38.8 % | 35.0 % | 0.5 |
| **0.3 s before and 0.4 s after (the product)** | **1.0 %** (4) | **1.7 %** (2) | 2.5 |
| the word's true boundaries, for comparison | 16.0 % | 10.0 % | 0 |

wav2vec2 is a different kind of model from the one that wrote the transcript.

The margin is what makes muting work, and it has a price: **about two and a half other words go with each chosen word**. A person can shorten the stretch in the editor, at the risk the table shows. Even the true boundaries of a word leave some guessable from the words around it.

## How far off are the word times?

dev-clean, 300 utterances, 6,161 words; 95.4 % written out as said. Run 51896751575. The margins of 0.3 s before and 0.4 s after were chosen here, not on test-clean.

| Times from | Start late, 95 / 99 % | End early, 95 / 99 % | Words wholly inside with 0.3 s on both sides |
|---|---|---|---|
| tokens | 0.27 / 0.48 s | 0.41 / 0.58 s | 85.0 % |
| attention (DTW) | 0.21 / 0.41 s | 0.41 / 0.58 s | 86.5 % |
| **one word in each segment (used)** | 0.26 / 0.47 s | 0.34 / 0.52 s | 89.3 % |

## What do the suggestions miss?

Suggestions are rules, not a model. On real speech, four Earnings-21 calls (run 51906159229):

| Spoken | In the calls | Suggested whole | In part | Missed | Written out wrongly |
|---|---|---|---|---|---|
| a person's name | 134 | 53 % | 11 % | 4 % | 31 % |
| a date naming a month | 56 | 48 % | 25 % | 25 % | 2 % |
| a date without a month | 345 | 0 % | 1 % | 94 % | 5 % |

Of 808 words suggested as names, 43 % are inside something the references mark as a name, place, organisation, date or amount. A name the model wrote out wrongly cannot be found by reading; it has to be heard. Most dates without a month are of the "last quarter" kind.

Phone numbers, birth dates and addresses are hardly in that data, so they were also tried on 240 sentences spoken by a voice model ([piper](https://github.com/rhasspy/piper), LJSpeech voice): **synthetic speech, easier than real**. The rules were not tuned on these.

| Detail, 40 sentences each | Suggested whole | In part | Missed |
|---|---|---|---|
| phone number | 100 % | 0 % | 0 % |
| date of birth | 100 % | 0 % | 0 % |
| address | 78 % | 10 % | 12 % |
| name after "my name is" | 98 % | 2 % | 0 % |
| name inside a sentence | 70 % | 28 % | 2 % |

Of 40 sentences with no detail, none got a suggestion. Run 51911613837.

Not covered: files with sound and no picture, languages other than English, two people talking at once, and noise.
