Edit the `.drawio` files with [draw.io](https://www.drawio.com); icons are [Lucide](https://lucide.dev) (ISC). Rebuild the images with:

```sh
for s in "" -dark; do drawio -x -f svg --svg-theme light --border 0 -o docs/diagrams/architecture$s.svg docs/diagrams/architecture$s.drawio; done
```
