Chosen on 500 images, measured on 500 others. A face counts as left visible when less than 80 % of its annotated box is pixelated; areas have a 15 % margin.
The two right columns are the average share of the whole picture. Heads turned away are not annotated as faces, so hiding one counts in them.

| Rule | all (830) | under 32 px (38) | 32 to 95 px (230) | 96 px and over (562) | Hidden that is no annotated face | Hidden in all |
|---|---|---|---|---|---|---|
| Faces only, as before | 11.4 % | 44.7 % | 7.0 % | 11.0 % | 6.1 % | 22.0 % |
| Faces and heads, YOLOX-nano, best within +5% | 7.0 % | 44.7 % | 5.2 % | 5.2 % | 10.4 % | 27.6 % |
| Faces and heads, YOLOX-tiny, best within +5% | 6.6 % | 36.8 % | 4.8 % | 5.3 % | 10.9 % | 28.0 % |
| Faces and heads, YOLOX-s, best within +5% | 5.7 % | 18.4 % | 4.3 % | 5.3 % | 10.8 % | 28.0 % |
| Best within +2% | 9.9 % | 42.1 % | 5.7 % | 9.4 % | 7.1 % | 23.3 % |
| Best within +10% | 4.3 % | 26.3 % | 2.2 % | 3.7 % | 15.9 % | 33.6 % |
| Best within +20% | 4.1 % | 18.4 % | 1.7 % | 4.1 % | 18.7 % | 36.6 % |
| **Chosen** | 5.7 % | 18.4 % | 4.3 % | 5.3 % | 10.8 % | 28.0 % |

Chosen rule: `{"model": "s", "person": 0.2, "only_without_face": false, "closer": true, "face": 0.3, "tall": 0.24, "wide": 0.9, "ratio": 0.8}`.
Rules tried: 2308. The budget of a rule is how much more of the picture it may hide than faces alone do on the choosing set (5.4 %). Median time per image on the machine that ran the detectors (one core each): faces 1096 ms, nano 122 ms, tiny 246 ms, s 934 ms.
