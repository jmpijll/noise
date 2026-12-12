# Noise releases

Every release, including a patch, hotfix or prerelease, includes a new bento-grid PNG with all user-facing changes and improvements. Keep it free of private names, screenshots, invite links and host data.

1. Review the changes since the prior release. Prepare release notes and the six-card copy in `docs/releases/<tag>.md` and `docs/releases/<tag>.json`. Use a tag including the leading v. Adjust the renderer to suit a smaller release rather than inventing changes.
2. Run `node scripts/release-card.mjs <tag>` with Chromium or Edge installed. Inspect the PNG for clipping, legibility, contrast and accurate claims.
3. Include the PNG in the tagged tree. Embed the tagged image in the release notes and attach the PNG alongside the binaries. Verify that the published image and downloads open. Keep release links and the image tag in Compose aligned with the release. Update both Windows fallback links in `src/browser/index.html`, `WINDOWS_SETUP_RELEASE` in `src/browser/settings.mjs` and the matching assertion in `scripts/test-rc10-ui.mjs`.
4. Treat the public playtest and production as separate rollouts. Notify the operator before deploying to production.
