`park.mp4` is computer-generated. There is no real person in it: the four people are avatars from [Microsoft Rocketbox](https://github.com/microsoft/Microsoft-Rocketbox) (commit `0943055`), released under the [MIT licence](ROCKETBOX-LICENSE), and the park is built from plain shapes by `scripts/footage/render.py`. `scripts/footage/make.sh` rebuilds it.

The demo bundles hold this footage with a synthetic voice over it (espeak-ng, added by `scripts/make-sample.sh`); the address it gives is made up.

`faces.json` records, for every frame, where the renderer put each face: the two coordinates are fractions of the picture from its top left corner, the third number is the distance from the camera in metres. The face detector is tested against it.
