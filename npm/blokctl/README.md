# blokctl

The command of [BLOK 3](https://github.com/well-prado/blok): workflows and nodes in 13 languages on one Rust engine.

```sh
npx blokctl@next init my-app
cd my-app
npx blokctl@next studio
```

`blokctl studio` starts the app and opens its Studio in your browser. Ctrl-C stops both.

This package holds the released binary for macOS, Linux (glibc) and Windows, one package for each
(`@blokjs/blokctl-<platform>`), and npm installs only yours. Nothing is downloaded or run at install. Versions 0.x to 2.x are
the older TypeScript BLOK.

To install it without npm:

```sh
curl -fsSL https://raw.githubusercontent.com/well-prado/blok/main/install.sh | sh
```
