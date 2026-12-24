500 images, 830 faces. Machine: arm64, Darwin 25.6.0.

Left visible = less than 80 % of the annotated box pixelated (margin 15 %).
Times are wall clock on a busy machine: they compare the two searches and are not a benchmark.

| Search | Threshold | all | under 32 px | 32 to 95 px | 96 px and over | Areas per image | ms per image |
|---|---|---|---|---|---|---|---|
| whole | 0.3 | 13.4 % of 830 | 68.4 % of 38 | 13.5 % of 230 | 9.6 % of 562 | 2.5 | 311 |
| whole | 0.5 | 17.2 % of 830 | 71.1 % of 38 | 21.3 % of 230 | 11.9 % of 562 | 1.8 | 311 |
| whole | 0.7 | 22.2 % of 830 | 78.9 % of 38 | 28.7 % of 230 | 15.7 % of 562 | 1.5 | 311 |
| tiled | 0.3 | 11.3 % of 830 | 47.4 % of 38 | 6.5 % of 230 | 10.9 % of 562 | 3.7 | 1669 |
| tiled | 0.5 | 15.4 % of 830 | 57.9 % of 38 | 14.3 % of 230 | 13.0 % of 562 | 2.5 | 1669 |
| tiled | 0.7 | 20.4 % of 830 | 65.8 % of 38 | 20.4 % of 230 | 17.3 % of 562 | 1.9 | 1669 |
