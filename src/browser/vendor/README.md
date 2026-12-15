# Mediabunny

Noise uses the unmodified browser ESM bundle from [mediabunny 1.66.7](https://www.npmjs.com/package/mediabunny/v/1.66.7) for local conversion of chat clips. The [source for this version](https://github.com/Vanilagy/mediabunny/tree/58f25e184a75d9a83406c5d2e5c20d385aee325f) and [MPL 2.0 license](mediabunny.LICENSE) are available separately. No CDN is used at runtime.

To reproduce the files, run `npm pack --ignore-scripts mediabunny@1.66.7` in a temporary directory, extract the package and copy `dist/bundles/mediabunny.min.mjs` and `LICENSE` (as `mediabunny.LICENSE`). The SHA-256 of the bundle is `d531d133181dd8e93b36dff812f6a308a543b2833f1cd3a820b9e4015fe2f1ab`.
