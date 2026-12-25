Open Images V7 validation. A screen or plate counts as left visible when less than 80 % of its annotated box would be pixelated; areas have a 15 % margin. Screens are YOLOX-s's television, laptop and telephone. Plates are searched on each vehicle YOLOX-s finds, by LPD-YuNet and by the text detector of PP-OCRv3, which also hides other writing on vehicles. A rule is chosen on one set of images, the fewest left visible while hiding at most 11 % of a picture that is no annotated thing, and measured on another.

## Screens

Chosen on 115 images: **score 0.02**. On the other 115:

| | Things | Left visible | under 32 px | 32 to 95 px | 96 px and over | Hidden that is no annotated thing |
|---|---|---|---|---|---|---|
| measured | 167 | 3.6 % | - | 0.0 % | 3.8 % | 11.6 % |

Every rule, on the choosing images:

| | Things | Left visible | under 32 px | 32 to 95 px | 96 px and over | Hidden that is no annotated thing |
|---|---|---|---|---|---|---|
| score 0.02 | 166 | 7.2 % | 0.0 % | 50.0 % | 5.1 % | 9.6 % |
| score 0.05 | 166 | 7.8 % | 0.0 % | 50.0 % | 5.7 % | 7.7 % |
| score 0.1 | 166 | 10.2 % | 0.0 % | 75.0 % | 7.0 % | 5.7 % |
| score 0.2 | 166 | 13.9 % | 0.0 % | 75.0 % | 10.8 % | 4.2 % |
| score 0.3 | 166 | 18.1 % | 0.0 % | 75.0 % | 15.3 % | 3.0 % |
| score 0.5 | 166 | 24.1 % | 0.0 % | 75.0 % | 21.7 % | 2.0 % |

## Plates

Chosen on 359 images: **plate 0.5, writing 0.7**. On the other 359:

| | Things | Left visible | under 32 px | 32 to 95 px | 96 px and over | Hidden that is no annotated thing |
|---|---|---|---|---|---|---|
| measured | 492 | 21.1 % | 24.1 % | 18.1 % | 26.9 % | 10.7 % |

Every rule, on the choosing images:

| | Things | Left visible | under 32 px | 32 to 95 px | 96 px and over | Hidden that is no annotated thing |
|---|---|---|---|---|---|---|
| plate -, writing 0.3 | 484 | 36.2 % | 53.5 % | 27.1 % | 32.7 % | 1.7 % |
| plate -, writing 0.5 | 484 | 36.2 % | 53.5 % | 27.1 % | 32.7 % | 1.7 % |
| plate -, writing 0.7 | 484 | 36.2 % | 53.5 % | 27.1 % | 32.7 % | 1.7 % |
| plate 0.05, writing - | 484 | 12.4 % | 3.9 % | 15.2 % | 23.1 % | 31.4 % |
| plate 0.05, writing 0.3 | 484 | 7.4 % | 3.9 % | 8.7 % | 11.5 % | 32.4 % |
| plate 0.05, writing 0.5 | 484 | 7.4 % | 3.9 % | 8.7 % | 11.5 % | 32.4 % |
| plate 0.05, writing 0.7 | 484 | 7.4 % | 3.9 % | 8.7 % | 11.5 % | 32.3 % |
| plate 0.2, writing - | 484 | 22.9 % | 11.6 % | 25.6 % | 42.3 % | 15.1 % |
| plate 0.2, writing 0.3 | 484 | 15.3 % | 10.3 % | 17.0 % | 21.2 % | 16.3 % |
| plate 0.2, writing 0.5 | 484 | 15.3 % | 10.3 % | 17.0 % | 21.2 % | 16.3 % |
| plate 0.2, writing 0.7 | 484 | 15.3 % | 10.3 % | 17.0 % | 21.2 % | 16.3 % |
| plate 0.5, writing - | 484 | 34.7 % | 23.9 % | 38.3 % | 48.1 % | 9.0 % |
| plate 0.5, writing 0.3 | 484 | 19.8 % | 18.1 % | 20.2 % | 23.1 % | 10.4 % |
| plate 0.5, writing 0.5 | 484 | 19.8 % | 18.1 % | 20.2 % | 23.1 % | 10.4 % |
| plate 0.5, writing 0.7 | 484 | 19.8 % | 18.1 % | 20.2 % | 23.1 % | 10.4 % |
| plate 0.8, writing - | 484 | 53.7 % | 47.1 % | 56.7 % | 57.7 % | 4.0 % |
| plate 0.8, writing 0.3 | 484 | 26.9 % | 32.3 % | 23.8 % | 26.9 % | 5.5 % |
| plate 0.8, writing 0.5 | 484 | 26.9 % | 32.3 % | 23.8 % | 26.9 % | 5.5 % |
| plate 0.8, writing 0.7 | 484 | 26.9 % | 32.3 % | 23.8 % | 26.9 % | 5.5 % |
