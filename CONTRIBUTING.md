# Contributing to Noise

Start with the experience you want to improve. Can someone join a call, hear their friends over a game and find their messages again after a restart?

## Pick a change

- [Report a bug or propose a feature](https://github.com/jmpijll/noise/issues/new/choose). Search open issues first. For a substantial change, agree on the problem and scope with the maintainer before writing code.
- Use [private reporting](SECURITY.md) for security issues. Use made-up people, messages and servers in public examples.
- Target `main` with one focused pull request from your fork. Fixes go into **2.0.x**. Backwards-compatible features start at **2.1.0**, with later minor releases following the same pattern. Discuss breaking changes, data formats and migrations separately.
- By contributing you agree to license your work under [GPL-3.0-only](LICENSE). Document the origin and license of any new third-party files in the [release notices](docs/release-notices/README.md).

## Run locally

Install Rust 1.94 or newer, Node 24 and Chrome or Edge. On Windows, native builds also need the Visual Studio C++ tools and CMake. Use Docker for the container checks.

```sh
cargo build --locked --bin noise-server
node scripts/dev-ui.mjs
```

Open the local address it prints. The demo uses disposable accounts. Keep session links out of reports. The web client lives in `src/browser/` and uses JavaScript modules and CSS directly.

For the host, start with `cargo test --locked`. On Windows run `./desktop/build.ps1 -Configuration release -Test`, then `./scripts/test-rc-client.ps1 -Binary target/release/noise-server.exe -Suite Journeys`. See [testing](docs/testing.md) for individual scenarios, the full suite and the [host guide](docs/backend.md) for networking and storage.

## Design is part of review

Read the [design system](docs/design-system/README.md) first. Work that follows its named rules needs no design decision. [Who decides](docs/design-system/README.md#who-decides) draws the line. Use the existing component and [role tokens](src/browser/tokens.css). The [interactive library](docs/design-system/index.html) opens directly in a browser. The same rules apply to the Windows shell, mobile layout, accessibility states and text in controls.

1. For a visible change, include **two distinct links** to matching before and after frames with synthetic data. Keep dimensions, scale, theme and scroll position fixed. Include a phone and Windows caption view when affected. You can generate samples with `node scripts/ui-shots.mjs --no-mockup --only chat,chat-phone --out target/review`.
2. Cite the rule or decision you followed, such as `confirm` or W104. For a new pattern or a change to a rule, show at least three labelled options with trade-offs and get a maintainer decision. Record it in [decisions.md](docs/design-system/decisions.md) with the next free ID. Keep the alternatives in the library and add a regression check.
3. Exercise Dark, Paper, Contrast, long labels, keyboard focus, touch, 150% scaling and reduced motion where relevant. Run the [design checks](docs/design-system/README.md#verification) against both the library and the real feature. Say which checks used a physical device, emulation or inspection.
4. Use **unchanged** only for work with no user-visible change. Explain why when touching client files. A maintainer checks that classification and the actual visuals. Passing automation alone cannot approve a design.

## Submit and review

For Mac work, follow the [Apple Silicon build and device checks](desktop/macos/README.md). Use a matching server revision. Distinguish real capture and permission checks from tests with synthetic media.

Complete the pull request template. Give one reproducible user journey, the checks you ran, and outstanding risks. Include a regression test for bug fixes. For performance claims give comparable before and after results. For data or protocol changes include upgrade and recovery steps.

The contribution check reads PR metadata and changed paths using the base branch policy. The main test workflow covers Windows, macOS, Linux and concurrent usage. Resolve failures and obtain maintainer review before merge. The maintainer reviews dependency changes, permission changes and updates to CI or release tooling directly. External contributions never need deployment credentials.

## Releasing

Tag releases with a leading `v`. Every release needs [notes and artwork](AGENTS.md). Follow the [promotion procedure](docs/playtest.md#stable-latest-promotion-gate) and review the exact image digest and tagged checks before approval. A stable release and an upgrade of a particular private server are separate operations.
