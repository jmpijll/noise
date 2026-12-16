# Noise interface design

[Open the component library](index.html) directly in a browser. It loads the [client stylesheets](../../src/browser/index.html) in app order, with local fonts and synthetic examples. Change theme, use arrow keys to select a voice mode, try the example mic button or open the dialog and press Escape. Nothing connects to a server, requests a microphone or saves a preference.

This is the working specification for shared web, installed web and Windows WebView2 surfaces. [Design tokens](../../src/browser/tokens.css) define the values. When a deliberate decision changes, update the token, its examples and the applicable check together.

## Decision record

Keep the compact desktop layout. A conversation, voice state and active share should stay visible together. Align related controls by their centres. Use a stronger action colour to show which choice continues the task. Limit repeated messages about system state.

| Join voice example | Button height | Between actions | Panel inset | Use |
| --- | ---: | ---: | ---: | --- |
| A · Standard | 28 px | 8 px | 16 px | Current desktop choice. Keeps more room for tiles and chat. |
| B · Roomy | 32 px | 12 px | 20 px | Library trial only. Gives controls more separation at the cost of vertical space. |
| Phone | ≥44 px | 8 px | 16 px | Place the remember option on its own row. Wrap actions when needed. |

A demo density only changes the examples. The user's message density and type size remain independent preferences.

## Geometry

Use a 4 px rhythm for new layouts. Prefer 4, 8, 12, 16, 20, 24 and 32 px. Keep existing optical offsets, 1 px separators, the 6 px icon gap and compact sizes where they have a purpose. Token suffixes are scale indices. Read the value before using one.

| Role | Token | Default and rule |
| --- | --- | --- |
| Icon to label | `--control-gap` | 6 px inside a control |
| Sibling actions | `--action-gap` | 8 px between hit boxes |
| Text button | `--control-pad-x`, `--control-radius` | 12 px per side and 8 px corners |
| Panel | `--panel-pad`, `--r-2xl` | 16 px inset and 12 px corners |
| Main conversation | `--chat-gutter` | 16 px to header content, avatar column, typing indicator and outer composer |
| Action heights | `--ctl-h-xs`, `--ctl-h-sm`, `--ctl-h`, `--ctl-h-md`, `--ctl-h-lg` | 24 for code utilities, 26 for chips, 28 for actions, 32 for main toolbar controls, 36 for the share footer |
| Touch target | `--tap` | At least 44 × 44 px of usable space. Centre the glyph inside it. |
| Top of workspace | `--subbar-h`, `--caption-reserve` | Match both 52 px headers. Leave the Windows caption buttons and drag area usable. |

- Reuse the server rail, channel sidebar, central content and optional roster. Preserve sidebar resizing. Search results and settings cards share the panel inset. A chat-only notice spans the conversation column and leaves the roster alone.
- Use `body[data-layout]` from [shell.js](../../src/browser/shell.js). Wide starts at 1400 px, regular at 1100, compact at 820 and narrow at 700. Below 700 use phone. A coarse pointer and screen short side below 500 also keep phone controls in landscape. A local form may stack sooner or later than the shell changes.
- On phones keep the 14 px feed inset and 10 px call pill and composer inset. The voice chat drawer also uses a 14 px feed inset. Respect the visible viewport, keyboard and safe areas. Apply each inset once. Retain the reader's place when rotating, including the bottom anchor when already reading the latest message.
- In a settings row align the 34 px field and adjacent 28 px action on one centre line. Keep label and explanation together. Stack the control group when space runs out. Allow wrapping around long names and translated copy. Avoid clipping the only path to a task.

## Type, colour and feedback

Use Figtree (`--ui`) for UI and conversations, JetBrains Mono (`--mono`) for code and keys. Use the existing message type variables, which honour user sizing. Common defaults are 15 px for chat, 14 px semibold for row titles, 13–13.5 px for body controls, 12.5 px semibold for buttons and 12 px for supporting text. Use 18–22 px for page headings. Reuse the SVG sprite and `.i` sizes. Centre glyphs on controls. Align icons beside multiline notices to the first line. Give icon-only actions a name and decorative SVGs `aria-hidden`.

Use `--bg0` through `--bg5` for depth, `--line*` for separators, `--fg` for labels, `--fg2` and `--fg3` for supporting text and `--txt` for messages. Reserve `--fg4` for decoration and disabled UI. Pair `--amber` with `--amber-ink` for the primary action, even in a blue theme. Pair `--live` with `--live-ink` for live or urgent filled states. Give errors and successes a text label alongside `--red` or `--green`. Check text at 4.5:1 and focus or meaningful glyphs at 3:1 against the actual adjacent surface.

| Situation | Pattern |
| --- | --- |
| One obvious next step | One filled primary per group. Put secondary or Cancel first and confirm last. Use specific verbs. Give destructive actions explicit copy and focus the safe choice. |
| A local setting or failure | Show the result beside the field. Keep edits on failure, name the problem, give a recovery action. Disable duplicate submissions while waiting. |
| Status without a decision | Use a short inline status or toast. Announce politely. Reserve an assertive announcement for a time-sensitive failure. |
| Voice active on another device | Offer a deliberate transfer in chat. Keep chat usable, show the call state and remove the offer on leave. |
| Global decision such as a Windows update | Centre a labelled modal with a dimmed, blurred backdrop. Keep text readable without blur. Offer Skip and an explicit action. Respect the idle check. |
| Additional actions | Anchor a menu to its trigger, flip or constrain to available space, support Escape and return focus. Expose a touch equivalent for hover actions. |

Preserve keyboard focus through rerenders. Use native buttons, selects and dialogs where possible. Maintain a visible 2 px focus outline. Keep Tab inside an open modal and return focus to the opener. Keep shortcut hints behind the user's preference. Show loading, empty, selected, disabled, failed and retry states where relevant. Use the 130 ms fast and 150 ms surface motion tokens with the shared easing. Honour reduced motion. Avoid animating dimensions that shift the conversation.

## Visual review for every change

1. Reproduce the issue with synthetic content. Capture the same component, dimensions, scale, scroll position and theme before and after. Keep private conversations, server details and credentials out of examples.
2. Show the comparison in the conversation. Mark the changed edge or centre line when the difference is small. For a choice, give each option a stable letter, its relevant measurements and a short trade-off. Identify the current default and the trial. Keep the rest of the scene constant.
3. Check Dark, Paper and Contrast, the smallest supported view and the Windows caption area when relevant. Try keyboard focus, a long label, wrapping, touch and 150% scaling. Check the real feature as well as the example.
4. Record the selected default here. Add a live example and a regression assertion for a new pattern. Keep alternatives local to the example. Describe device and coverage limits.

## First audit · 16 December 2026

| Surface | Evidence and change | Next check |
| --- | --- | --- |
| Desktop chat | The 1240 × 800 capture showed 18 px at the header and avatar column against 16 px at the composer. The main gutter now uses 16 px throughout. The live client test checks four insets at 150% scale. | Keep narrow drawers and phone insets distinct. |
| Voice & audio | The 1440 × 900 capture showed Test mic 3 px high. The running app now checks both device rows within half a CSS pixel and an 8 px gap. | Long device labels and hardware-only output choices. |
| Join voice | The stage capture showed 11 px button padding and 7 px corners by stylesheet inspection. Shared actions now use 12 and 8 px. The library exercises all three choices. | Review remaining tile tools and device check states. |
| Streaming and playback | Code review aligned viewer actions, banner groups and share footer spacing. The desktop sheet tests use a mock Windows bridge. | Review source picker gutters, overlay exceptions and native panels on Windows. |
| Settings and server tools | Restored the two sound disclosures, centred role tools, aligned health icons and standardised card insets. Both sound disclosures were opened and closed in the running client. | Visually inspect admin-only pages with long role names and wrapped recovery text. |
| Phone | The 390 × 844 capture preserved the call pill above the composer. Touch tests covered nine states across five sizes. A landscape example also checks audio controls. | Repeat safe area and keyboard checks on device for viewport changes. |

The initial captures used an RC13 test build and a disposable demo. The [CSS inventory](css-baseline.json) counts literal values in selected declarations per file. The first audit found 120 spacing literals in voice and 99 in streaming. Replacing exact scale matches left six in voice and one in streaming. Treat these as review candidates. A coordinate for a video overlay can be intentional. The inventory excludes the token definitions, counts selected colour formats and does not detect a same-count substitution or validate a rendered layout. Lower the limits when migrating existing literals. Document deliberate exceptions with their component and visual reason.

## Verification

Run from the checkout root. The library uses the app styles in production order with sample markup. Browser checks use throwaway profiles. Set `NOISE_DESIGN_SHOTS` to an output directory for Dark and Paper example captures.

```powershell
node --test scripts/test-design-system.mjs
node scripts/check-theme-contrast.mjs
node scripts/browser/design-system.mjs
cargo build --offline --locked --bin noise-server -j 2
$bin = (Resolve-Path target/debug/noise-server.exe).Path
$env:NOISE_TEST_BROWSER_SOFTWARE = '1'
node scripts/test-rc10-ui.mjs $bin
node scripts/browser/mobile.mjs --binary $bin --only targets
node scripts/browser/voice-transfer.mjs --binary $bin
node --test scripts/test-desktop-sheet.mjs
node scripts/ui-shots.mjs --no-mockup --binary $bin --out results/design-review --only join,settings
```

For chat, run the last command separately for `--only chat-1240` and `--only chat-phone`. A shared call can leave a temporary transfer notice in the next scene. The unit and browser suites in [test-rc-client.ps1](../../scripts/test-rc-client.ps1) include the design inventory and example checks.
