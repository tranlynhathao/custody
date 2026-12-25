The 500 test images of `bench/faces`, searched with the service's two detectors and its usual scores, after damaging each on purpose (see `measure.py` for what each name means). A face counts as left visible when less than 80 % of its annotated box would be pixelated. Faces that a tilt moves mostly out of the picture are not counted. What is done to dark frames below is what the service does (`redact.rs`).

| Condition | Faces | Left visible | Left visible, under 32 px | Hidden that is no annotated face |
|---|---|---|---|---|
| clean | 830 | 5.7 % | 18.4 % | 10.8 % |
| blur-0.5 | 830 | 6.3 % | 34.2 % | 11.2 % |
| blur-1 | 830 | 7.8 % | 52.6 % | 13.6 % |
| blur-2 | 830 | 11.1 % | 68.4 % | 20.1 % |
| dark-30 | 830 | 11.0 % | 42.1 % | 8.2 % |
| dark-10 | 830 | 36.6 % | 76.3 % | 6.0 % |
| dark-5 | 830 | 78.3 % | 89.5 % | 2.3 % |
| h264-33 | 830 | 8.3 % | 44.7 % | 10.7 % |
| h264-40 | 830 | 12.3 % | 65.8 % | 10.2 % |
| h264-47 | 830 | 27.0 % | 78.9 % | 6.1 % |
| tilt-10 | 819 | 7.3 % | 34.3 % | 11.4 % |
| tilt-25 | 798 | 9.9 % | 37.1 % | 12.8 % |
| tilt-45 | 774 | 15.5 % | 66.7 % | 15.7 % |

## Dark frames

A frame darker than 60 of 255 on average is multiplied up to 100, at most 8 times, before the search. The remedy and the pair of scores were chosen on 500 other images, darkened the same three ways: the fewest faces left visible on average, while hiding at most 2 points more of the picture than the usual search hides of an undamaged one. Chosen: smoothed, face 0.25, person 0.1.

| Condition | Faces | Left visible | Left visible, under 32 px | Hidden that is no annotated face |
|---|---|---|---|---|
| dark-30, as it is | 830 | 11.0 % | 42.1 % | 8.2 % |
| dark-30, brightened | 830 | 8.0 % | 39.5 % | 10.3 % |
| dark-30, smoothed | 830 | 7.1 % | 44.7 % | 11.4 % |
| dark-30, smoothed, face 0.25 person 0.1 | 830 | 5.5 % | 31.6 % | 13.9 % |
| dark-10, as it is | 830 | 36.6 % | 76.3 % | 6.0 % |
| dark-10, brightened | 830 | 21.8 % | 44.7 % | 8.0 % |
| dark-10, smoothed | 830 | 12.2 % | 47.4 % | 10.4 % |
| dark-10, smoothed, face 0.25 person 0.1 | 830 | 9.6 % | 39.5 % | 14.0 % |
| dark-5, as it is | 830 | 78.3 % | 89.5 % | 2.3 % |
| dark-5, brightened | 830 | 64.0 % | 84.2 % | 5.1 % |
| dark-5, smoothed | 830 | 37.5 % | 73.7 % | 8.0 % |
| dark-5, smoothed, face 0.25 person 0.1 | 830 | 31.6 % | 71.1 % | 10.3 % |

On the choosing images, averaged over the three levels:

| Remedy | Face score | Person score | Left visible | Hidden that is no annotated face |
|---|---|---|---|---|
| brightened | 0.3 | 0.2 | 28.0 % | 8.2 % |
| brightened | 0.25 | 0.2 | 25.7 % | 9.8 % |
| brightened | 0.2 | 0.2 | 23.0 % | 12.3 % |
| brightened | 0.3 | 0.1 | 27.2 % | 8.6 % |
| brightened | 0.25 | 0.1 | 25.0 % | 10.1 % |
| brightened | 0.2 | 0.1 | 22.3 % | 12.6 % |
| brightened | 0.15 | 0.1 | 17.1 % | 18.4 % |
| smoothed | 0.3 | 0.2 | 16.4 % | 10.3 % |
| smoothed | 0.25 | 0.2 | 14.2 % | 12.4 % |
| smoothed | 0.2 | 0.2 | 11.6 % | 16.2 % |
| smoothed | 0.3 | 0.1 | 15.6 % | 10.6 % |
| smoothed | 0.25 | 0.1 | 13.5 % | 12.7 % |
| smoothed | 0.2 | 0.1 | 11.0 % | 16.4 % |
| smoothed | 0.15 | 0.1 | 8.2 % | 23.7 % |
