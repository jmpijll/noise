# Release notices

After building the Windows client, run the following command using the same Rust toolchain. It reads the locked Cargo graph, the downloaded crate sources and the toolchain's standard library notices.

```powershell
python scripts/release-notices.py
```

Include `target/THIRD-PARTY-NOTICES.txt` with the Windows executables. The matching ZIP preserves upstream filenames and directories for easier browsing. The default covers all Noise features, including native NVIDIA video, Windows capture, Windows audio and Opus. A build with a narrower feature set can pass the same comma-separated list through `--features`. The output index records the target, feature set, compiler version, lockfile hash, package versions and declared licenses.

The generator keeps upstream copyright, attribution, and license texts. Seven crates omit their parent project's license text from the crates.io package. These copies come from the revisions recorded in those packages:

| Packaged code | License copy | Source |
| --- | --- | --- |
| `asn1-rs-impl` 0.2.0 | [MIT text](asn1-rs-MIT.txt) | [asn1-rs revision a20e5f7](https://github.com/rusticata/asn1-rs/blob/a20e5f7319c896737ad0f2557037817b91ad854f/LICENSE-MIT) |
| `is` 0.12.1 | [MIT text](str0m-MIT.txt) | [str0m revision 6b996d9](https://github.com/algesten/str0m/blob/6b996d994df0f333c943e77fba2cc35ee484cabe/LICENSE-MIT.txt) |
| `str0m-proto` 0.8.0 and `str0m-rust-crypto` 0.7.0 | [MIT text](str0m-MIT.txt) | [str0m revision 5f2183c](https://github.com/algesten/str0m/blob/5f2183ce7c67117cd1960dfeb11bed11fc188b66/LICENSE-MIT.txt) |
| `webview2-com` 0.39.1 and `webview2-com-sys` 0.39.1 | [MIT text](webview2-rs-MIT.txt) | webview2-rs revision edc2caf |
| `webview2-com-macros` 0.8.1 | [MIT text](webview2-rs-MIT.txt) | webview2-rs revision dffa41a |

## Graphics and test media

- The Noise icon and wordmark are stored as vectors in [assets](../../assets). The web client and Windows build use those assets. The web app's home-screen icons in [assets/pwa](../../assets/pwa) are rendered from the same icon by [scripts/pwa-icons.mjs](../../scripts/pwa-icons.mjs).
- The client interface uses the Figtree and JetBrains Mono fonts under the SIL Open Font License 1.1. [Figtree license](../../assets/fonts/figtree/OFL.txt) · [JetBrains Mono license](../../assets/fonts/jetbrains-mono/OFL.txt)
- The client interface uses Lucide icons. The supplied notice includes the Feather-derived icons and their attribution. [Lucide and Feather notices](../mockups/images/lucide-LICENSE.txt)
- Local chat clip compression uses [Mediabunny 1.66.7](../../src/browser/vendor/README.md) under the [Mozilla Public License 2.0](../../src/browser/vendor/mediabunny.LICENSE).
- Strong voice noise suppression bundles the FastEnhancer Tiny model and WebAssembly runtime under the MIT license. [FastEnhancer notices](../../assets/voice-ns/LICENSE.txt)
- The three PNG design mockups and the two illustrated game views in the interactive mockup were generated with OpenAI. They depict example conversations and games. [Design mockups](../mockups/index.html)
- The small IVF files in the tree are synthetic codec fixtures. The rendition probe uses a single generated black frame. The native decoder tests use generated frames with known dimensions, luma levels and colour tags to verify decode, resize and HDR behavior. [Rendition probe](../../src/rendition/ffmpeg.rs) · [Decoder checks](../../src/native_video/decoder.rs)
- The CUDA PTX files are generated shader and kernel code. The repository includes their corresponding CUDA sources alongside them. [Native video code](../../src/native_video) · [Synthetic HDR compositor](../../src/bin/codec/share_live/hdr_scene)
