# Noise on Apple Silicon

Use a Mac with an M1 or newer Apple chip and macOS 14 or later. Open the [public playtest ZIP](https://github.com/jmpijll/noise/releases/download/v2.4.0-rc.1/Noise-macOS-arm64.zip), drag Noise to Applications and open it. Paste the HTTPS address of your server or a private invite. The Mac app gets its web client from the server you join. Use a matching 2.4.0-rc.1 server for the Mac controls and the paused picture.

## Build and run

Install Xcode with the macOS SDK, the native arm64 Rust toolchain (Rust 1.94 or later) and CMake. Distribution builds also need Python 3 and the Rust notices supplied by `rustup component add rust-docs`. In a native terminal at the repository root, run

```sh
cargo test --locked --features opus-audio --bin noise-mac-publish
bash desktop/macos/build.sh
```

The script runs the Swift tests and creates a new directory under `desktop/macos/dist`. Open the printed `Noise.app` path and enter your server’s HTTPS address or an invite. HTTP works only on loopback. A local build has an ad hoc signature and a `-local.zip` suffix. Keep it for development.

To prepare a distribution archive, set `NOISE_MAC_IDENTITY` to a Developer ID Application identity and `NOISE_NOTARY_PROFILE` to an existing notarytool Keychain profile. Only a notarized build produces `Noise-macOS-arm64.zip`. Serve that archive via the server download manifest for the Mac browser suggestion. The updater looks for the matching official GitHub release asset and verifies the app’s identity and signing team. Install is an explicit action while all calls and shares are idle.

## What to expect

- The menu bar shows the state of your mic and lets you switch saved servers. Unread counts appear on the title bar buttons and the Dock icon. Closing the window keeps the call running. Quit ends the call and share.
- Use `Cmd +`, `Cmd -` and `Cmd 0` (or the View menu) to zoom between 80% and 200%; trackpad pinch zoom stays off. `Cmd ,` opens Settings. Text fields keep the macOS system text menu (including spelling and Writing Tools), while the browser page menu stays hidden elsewhere.
- Registered sessions use Keychain up to the original seven-day deadline. You can sign in for the current launch if Keychain is unavailable.
- Open a saved server from the launcher or paste an address or invite. Escape returns to the current server. Use the row menu to remove a server. Expand Noise ID for backup and restore.
- With a supporting page, choosing a source starts the share. Older pages keep the private Go live review. Window sound includes other tabs and windows of that app by default. A whole display starts silent. This WebKit host withholds All Mac audio because playback may run in another process and could include the call.
- Minimising or locking pauses the picture and stream sound. Restore the window and choose Resume. Closing the source ends the share. Keep Presenter Overlay off. Noise pauses when macOS reports it, but a frame could arrive before that signal.

## Video codecs

The Mac chooses a codec after source selection. Auto starts with H.264 through 1080p and above 60 fps. For 1440p and 4K at up to 60 fps it tries hardware HEVC. An existing H.264 preference stays in effect. An HEVC preference still requires a successful hardware probe and a complete set of hardware decoder reports from the other people in voice. An empty room, a missing report or an older host falls back to H.264.

The relay fixes the codec for the life of the publication. Viewers outside voice and late arrivals are absent from the estimate. If a viewer cannot play a stream, stop and start again with that viewer in voice. If the HEVC encoder fails during a stream, start a new share and choose a source again. Noise uses H.264 for the rest of the app session.

Watching AV1 requires WebKit receiver support. Noise also checks VideoToolbox before reporting hardware capability. The live decoder is chosen by WebKit. The Mac publisher never encodes AV1.

See the [M4 measurements and reproduction steps](../../docs/benchmarks/macos-codecs.md).

## Device checks before distribution

Use synthetic content and a second viewer on a matching server. Check a real M1 at the deployment floor and a newer Mac. Verify microphone permission, live switching, Bluetooth playback, shortcut scope, Keychain relaunch, banners and close versus quit. Compare app audio with a separate call, minimise and restore, change source and cancel, close the window, lock, sleep and rejoin muted. Confirm no frozen picture or audio on the viewer and no automatic restart. Exercise the signed update and rollback on a disposable install.

See [the selected designs and alternatives](../../docs/design-system/quickfire/mac.html), [host bridge](BRIDGE.md), [capture API](CAPTURE-API.md) and [publisher protocol](PUBLISH-API.md).
