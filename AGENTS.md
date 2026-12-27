# Noise interface changes

Read [the design system](docs/design-system/README.md) before changing the interface. Start at its "Where to look" table, follow the named rules, and search [the decisions](docs/design-system/decisions.md) for the exact measurements of a surface. Reuse the shared roles in `src/browser/tokens.css` and the existing component styles.

Build whatever the rules already answer without asking, and name the rules you followed. This includes the same pattern on another platform. Stop and ask only for what "Who decides" calls new, or when two decisions name the same case. Collect those questions and ask them together. Never invent a pattern, change a recorded decision or add an exception on your own. After a decision, add it to `decisions.md`, run `node scripts/design-rules.mjs --write` and put any new reusable pattern in [the interactive examples](docs/design-system/index.html).

Show the user a visual comparison with synthetic data when proposing or changing a visible design. Use matching frames for before and after, label trials clearly and give the trade-off for each choice. Keep unselected alternatives in the examples. Include phone and Windows caption states when affected. Run the relevant checks in the spec and report what was verified on real devices, in emulation or by inspection.

# Agent review

Have a different model review each implementation before handing it back. Include Gemini and Claude when available and choose the model and effort to fit the task. Use smaller models for focused checks and reserve deeper reasoning for complex work. Verify findings against the code, test the fixes and report any remaining gaps.

# Noise releases

Every release, including a patch, hotfix or prerelease, includes a new bento-grid PNG with all user-facing changes and improvements. Keep it free of private names, screenshots, invite links and host data.

1. Review the changes since the prior release. Prepare release notes and the six-card copy in `docs/releases/<tag>.md` and `docs/releases/<tag>.json`. Use a tag including the leading v. Adjust the renderer to suit a smaller release rather than inventing changes.
2. Run `node scripts/release-card.mjs <tag>` with Chromium or Edge installed. Inspect the PNG for clipping, legibility, contrast and accurate claims.
3. Include the PNG in the tagged tree. Embed the tagged image in the release notes and attach the PNG alongside the binaries. Verify that the published image and downloads open. Keep release links and the image tag in Compose aligned with the release. Update both Windows fallback links in `src/browser/index.html`, `WINDOWS_SETUP_RELEASE` in `src/browser/settings.mjs`, `MAC_RELEASE` in `src/browser/mac-settings.mjs` and the matching Windows assertion in `scripts/test-rc10-ui.mjs`.
4. Treat the public playtest and production as separate rollouts. Notify the operator before deploying to production.
