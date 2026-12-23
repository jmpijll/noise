# Noise interface design

[Open the component library](index.html) directly in a browser. It loads the [client stylesheets](../../src/browser/index.html) in app order, with local fonts and synthetic examples. Change theme, use arrow keys to select a voice mode, try the example mic button or open the dialog and press Escape. Nothing connects to a server, requests a microphone or saves a preference.

This is the working specification for shared web, installed web and Windows WebView2 surfaces. [Design tokens](../../src/browser/tokens.css) define the values. Follow the [design review requirements](../../CONTRIBUTING.md#design-is-part-of-review) for every visible change. When a deliberate decision changes, update the token, its examples and the applicable check together.

## Rules across the client

Use these rules when the same interaction appears in another panel, menu, shortcut, tray command or phone layout. The [examples](index.html#shared-rules) show the selected behaviours. Older comparison frames deliberately keep the alternatives.

| Situation | Shared behaviour and scope |
| --- | --- |
| Choosing an input layout | Use the shell layout for navigation and the primary pointer for desktop touch sizing. A narrow mouse window keeps mouse editing keys. A phone with a keyboard can reveal keyboard help without changing the layout (W16, W99, R19–20). |
| Fitting controls | Measure the available panel or picture after reserving the caption and splitter. Preserve names, actions and keyboard access. Drop hints before labels (W19, W47). Shorten paired controls together when they do the same job side by side (W82). Keep a full accessible name when the visible text shortens. |
| Touch targets | Use `--tap` for the hit box and the existing compact face for the drawing. Prefer `--action-gap`. Targets can meet in constrained toolbars (W21, W23, W39, W44, W70, W82), but never overlap. The W25–26 docked list rows stay 30 px high. The Jump target extends up 8 px and down 4 px to clear the scroller (W46). |
| Volume | Use a 20 px handle on a 4 px track with a 44 px input on desktop touch. This includes the matching Game audio and Sound volume Settings rows. Reserve the reading width and keep the track steady during a drag. Preserve each scale, the sensitivity meter's dB display, native forced colours and phone sizing (V10–15, W66–69, W74–75). |
| Live updates | Update text and state in place. Keep active drags, scroll and keyboard focus. Anchor controls when content grows. When a choice expires, recheck its identity and leave an explanation where a second tap could otherwise trigger another action. Never silently substitute a different person, room, broadcast or quality (W31–38, W59–64). |
| Confirmations and recovery | Focus the safe action first, including on irreversible operations and high-risk grants. Return focus to the opener or a safe surviving control. Prefer Undo for reversible actions such as unpin, key reset and theme deletion (R17, W96, W98, W103–104). Preserve pending edits on failure. |
| Text entry | Return sends a new message or thread reply. Touch editing of a sent message uses Return for a new line and a separate Save button. Preserve composition and multiline entry. Keep replies, attachments and failed deliveries tied to their original destination and account (R12–20, W102). |
| Mic activation | Use the same permission and mute checks for buttons, commands, shortcuts and system controls. Recheck after a permission prompt. A blocked request cannot start capture later. Headphones identify your own Listen only row. The neutral crossed mic is the action to turn on your mic (V20–29, W54). |
| Visibility and access | Hiding a hint, reading or title must leave the underlying command or full information reachable. An unsupported capability can be hidden. A missing reading is a pending state, never a measured value or a confirmed mute (W22–24, W42, W53, W78–80, W107). |

### Overlapping decisions

- **Workspace.** W01 gives each docked pane its own header. W07, W10 and W14 describe text chat and Search. W90 describes chat beside a voice stage. V35–37 cover mic recovery without shared video. W92–94 cover active playback. The narrow composer uses the same + menu in V36 and W94.
- **Sidebar and Members.** W48 centres the larger server icon on the icon axis. W51 extends W50 to every docked width. Use one status symbol per voice row, with moderator mute first, then local deafen, local Listen only and confirmed mute. W58 leaves the mute off the Members activity line for a streamer. W52 and W59 retain it in the sidebar and profile.
- **Participation.** Streaming alone is supported (W55–56). A simultaneous call and broadcast share a channel (W57). Keep the existing activity if the requested channel conflicts, and explain how to switch. An account can broadcast into one room at a time across devices. A viewer can watch across channels, including after a move or a disconnect from voice. A stream-only row never increases a voice count or grants a voice action.
- **Watching.** The W30 limit badge opens W31. Before replacing, cancellation preserves both originals. After replacement starts, a connection failure permits one recovery attempt (W32), while deliberate cancellation leaves the slot free (W33). W37 adds a newly available lower resolution. W38 revalidates the chosen version on activation.
- **Playback layouts.** W69–80 cover a single focused picture. W81–84 define equal pictures and W85 carries the focused controls to the lead. W87 refines W86's first segment by count. W88 moves your preview to the strip only when watching two others. W89 opens Sharing from your quality reading, while a viewer's reading opens Stats.
- **Account state.** An expired invite permits another route to sign-in. A key mismatch stays blocked (W100–101). Only the same authenticated account resumes a locked workspace (W102). Hide staged attachments, stale presence and audio controls until then. Optional browser remembering uses a host-enforced, non-sliding 7-day expiry for registered browser sign-in and reauth, off by default and absent for guests and Windows (W108). When a session ends during voice or screen sharing, stop capture immediately and tell the member what stopped in both the lock banner and reauth dialog without restarting it on sign-in (W109). Closing to the tray leaves a call running under W106. Explicit Quit and sign-out remain separate actions.

## Decision record

The [2.1 Voice & audio trials](quickfire/foundations.html) label selected options separately from the 2.0 baseline and open questions. Selections guide implementation. They do not change the installed app.

**Which version do I build?** Follow the entries marked **Selected** or **Clarified**, including the scope and exceptions in [Overlapping decisions](#overlapping-decisions). A later clarification takes precedence for the case it covers. Other options in the library are comparison trials. Keep them available for review.

**Which version shipped?** Check the [2.2.1 client](https://github.com/jmpijll/noise/tree/v2.2.1/src/browser) and [Windows shell](https://github.com/jmpijll/noise/tree/v2.2.1/src/desktop) for the release baseline. A selection records design intent. If a shipped surface differs, reproduce it, cite the decision in the PR and show matching before and after frames. Agree any change to the decision with the maintainer first.

Keep the compact desktop layout. A conversation, voice state and active share should stay visible together. Align related controls by their centres. Use a stronger action colour to show which choice continues the task. Limit repeated messages about system state.

| Join voice example | Button height | Between actions | Panel inset | Use |
| --- | ---: | ---: | ---: | --- |
| A · Standard | 28 px | 8 px | 16 px | Current desktop choice. Keeps more room for tiles and chat. |
| B · Roomy | 32 px | 12 px | 20 px | Library trial only. Gives controls more separation at the cost of vertical space. |
| Phone | ≥44 px | 8 px | 16 px | Place the remember option on its own row. Wrap actions when needed. |

A demo density only changes the examples. The user's message density and type size remain independent preferences.

### Desktop workspace decisions

**W01 · Option C · Selected 17 December 2026.** The separate pane headings replace the shared toolbar from RC15.

When the member list is docked, give it its own Members heading and count. Align the server, channel and Members headers on the same `--subbar-h` row. Centre the titles and controls vertically and continue the pane dividers through that row. Keep the message search trigger in the chat toolbar so its scope is clear. The channel topic may shorten sooner.

When changing a pane heading, verify the minimum and maximum member widths, long labels and counts, the Windows `--caption-reserve` and drag region, and transitions to search results, threads, voice and a hidden roster. Keep the single-column phone header and drawer independent. Revisit this decision if a related layout loses a required action or clips content.

**W02 · Option A · Selected 17 December 2026.** At the top of the docked member list, centre the first group label vertically with the channel jump field. In the default desktop layout both centres sit 26 px below the header divider, at y = 78 px. This keeps the first member visible without adding a spacer.

Let group labels scroll with their members. The jump field stays in place. Channels, chat and members scroll independently. Check the first line at scroll position zero, then scroll by two member rows and verify that the label leaves the viewport while the jump field and chat stay put. Keep channel and member row heights independent.

**W03 · Option A · Selected 17 December 2026.** In the docked Members pane, align the heading, group labels and avatar boxes at `--panel-pad` (16 px) from the inside of the divider. This matches the chat gutter and keeps the available width for names. Use type size and weight to distinguish groups from people. Preserve the wider row highlight and focus area.

Check those three left edges to within 0.5 CSS px, measuring the avatar box rather than the visible pixels of the circle. Keep the 16 px inset when the heading uses an icon to clear Windows controls. Check the drawer separately.

**W04 · Option A · Selected 17 December 2026.** In the docked desktop channel sidebar, start the server title, jump icon, section chevrons and channel icons at `--panel-pad` (16 px) from the inside edge. Start section titles at 32 px and channel names and jump text at 40 px. The 8 px indent makes the group hierarchy visible while keeping existing channel rows in place.

Start the jump field, server button hit area and channel selection surface at 8 px. Account for the jump field's 1 px border in its padding. Keep the unread marker flush with the pane edge and the mention count clear of long names. Verify at 200, 264 and 380 px sidebar widths. Check server icons, direct messages, nested participants and drawers separately.

**W05 · Option B · Selected 17 December 2026.** In desktop channel chat, centre the typing dots beneath the avatar and align the first typing name with message authors. Use the same `--msg-avatar` width and `--msg-gap-x` as the feed. Keep the 16 px outer gutter and the full writing width, padding and controls of the composer.

Measure the author and typing name from the inside edge of chat. The expected positions are 58 px in Compact density, 70 px in the default density and 72 px in Comfy. Reserve the typing row when idle so the composer stays still. Check a multi-person typing line, an open reply and a long draft. Review phone and voice chat layouts separately.

**W06 · Option B · Selected 17 December 2026.** Mark the channel being viewed with the neutral selection fill and a tall theme-accent bar. Use the existing rail proportions (`--rail-pill-w` × `--rail-pill-on`, 4 × 28 px) centred at the sidebar edge. Keep the 4 × 8 px neutral tick and bold name for unread activity. Keep mention counts, muted labels and the keyboard focus outline distinct.

The current channel can still have unread activity when a drawer covers chat or a voice room's chat is closed. In that case, keep the short tick at the edge and move the accent bar inside the row (3 × 22 px in the desktop trial). Preserve both cues without shifting names or covering badges. In voice, the selection follows the room being viewed. Show the joined call separately.

**W07 · Option A · Selected 17 December 2026.** In desktop text chat at 820–1099 CSS px, keep the channel list docked. Keep Jump, unread counts and the voice dock within reach. Leave the Members button visible in the chat header and open the member list as a drawer. Escape closes it and restores focus to the button. The comparison used the existing compact channel width of 232 px.

Check that a draft and the reader's place survive opening the drawer and crossing the 820 and 1100 px boundaries. Preserve the user's wider layout preferences. Search results, threads, theatre and phone have separate constraints. Recheck these when reviewing those journeys.

**W08 · Option B · Selected 17 December 2026.** Keep message search one click away in desktop text chat. Show the Search label when space permits and keep the magnifying glass in the same toolbar when it gets tight. Use the width available to the chat header after reserving any Windows caption controls. The trial switches at 520 CSS px. Check both sides of that threshold when resizing either sidebar.

Keep one button with the accessible name “Search messages” in both states. Keep Ctrl F working, respect the shortcut hint preference and avoid a duplicate Search entry in More. Restore focus to the opener on Escape, or to the visible alternative if the layout changed. The phone keeps Search in More. Review the open field separately.

**W09 · Option C · Selected 17 December 2026.** Place the active query directly below the desktop results heading. Keep the count, sort and close controls in the 52 px header, clear of the Windows caption buttons. Inset the field by `--panel-pad` and align its centre with Jump at y = 78 px when channels are docked. Show active filters once, below the field. Keep the W08 trigger visible so it can return focus to the query.

Prioritise the width of the field over fitting another result above the fold. Check that the suggestion menu stays on screen, Escape dismisses suggestions before closing Search, and resizing preserves focus, caret, query and filters. Keep the phone sheet independent. Review which panes remain visible during compact desktop search separately.

**W10 · Option B · Selected 17 December 2026.** During compact desktop search, show channels, chat and results together from 997 CSS px. This fits the 64 px rail, 232 px sidebar, 1 px divider, 360 px chat and 340 px results pane. Grow results to 420 px before widening chat. At 820–996 px, keep chat and results side by side and open channels on demand. Closing Search restores the W07 channel list.

Use the same width rule for layout, drawer behaviour and focus. Align Jump, the context bar and the W09 search field at y = 78 px when present together. Escape should dismiss the channel drawer first and return focus to the query. Verify the draft, reader's place, filters and caret across 996–997 and 1099–1100 px. The trial corrected a double dismissal that still occurs in the shipped interface.

**W11 · Option C · Selected 17 December 2026.** In a docked desktop thread, put the full opening message first in the scrollable list. Follow it with the reply count and replies. Keep the 52 px Thread header and Close control visible. Give the opening message the same 16 px inset as the reply list. Scrolling to newer replies frees that space for reading.

Preserve the reader’s place when opening at the first unread reply or at the end. Verify that scrolling back reveals the original, including code, media and attachments. Check unavailable originals, long names, narrow panes and Windows caption clearance. Keep the compact drawer and phone sheet independent.

**W12 · Option B · Selected 17 December 2026.** In docked desktop threads, keep the reply tools beside the last line of the draft. Align both composer bottoms at `--sp-7` (14 px) above the window edge. Align the centres of both tool rows 37 px above that edge. The thread box starts at 46 px tall, with a 1 px border, 6 px vertical padding and a 32 px minimum inner row.

Let each draft grow upward independently. Check the bottom edges and tool centres within 0.5 CSS px with empty, wrapped and multiline drafts, a chat reply banner and a visible typing indicator. Preserve keyboard access and verify the extra Send control on touch devices. Review horizontal spacing separately. Keep the compact drawer and phone layouts independent.

**W13 · Option C · Selected 17 December 2026.** In a docked desktop thread, inset the reply box by `--sp-4` (8 px) on both sides. Align the draft and placeholder with reply names at `--panel-pad` (16 px) from the inside edge of the pane. Allow for the 1 px box border in the 7 px of left padding. Preserve W12’s bottom edge and tool positions.

Check text alignment within 0.5 CSS px with focus and a wrapped draft. At the 240 px minimum pane width verify the command list, the touch Send button and clearance from the resize handle. Preserve the separate drawer and phone layouts.

**W14 · Option B · Selected 17 December 2026.** With desktop Search open, grow the channel list gradually beyond the W10 compact layout. At 1099 px the channel list is 232 px wide. For each additional CSS pixel, give the list one pixel up to its saved width. A narrower saved width takes precedence on regular and wide layouts. Once the list reaches its preferred width, give extra space to chat.

With a saved width of 380 px, keep chat at 382 px and results at 420 px from 1099 through 1247 px. Check both directions across 1099–1100 px with the caret, query, filters, visible result and draft intact. Closing Search restores the preferred channel width. Keep preferred pane widths separate from temporary size limits so resizing alone never changes a preference.

**W15 · Option B · Selected 18 December 2026.** In a docked desktop thread, keep Emoji beside the draft. If showing all three tools would leave less than 150 px of writing space, group GIFs and Slash commands under More. Count Send whenever visible. Measure the reply box as the pane or primary pointer changes. Keep the slash target at least 24 px wide and preserve the W12, W13 and V38 alignment, including the 37 px tool centre.

Name the menu button “More reply tools”. Support Enter, Space, arrow keys and Escape. Return focus to the trigger on dismissal and let Escape close the menu before the thread. Preserve the draft, caret and keyboard access when controls move into or out of More. Keep typing / available. [Compare reply tools](index.html#reply-tools-trial).

**W16 · Option B · Selected 18 December 2026.** In a docked desktop thread with a coarse primary pointer, always show Send. Disable it for an empty or whitespace-only draft and while sending. Use the neutral colours of the empty chat Send button until the reply is ready. Count Send in W15’s width calculation even when the draft is empty. Focusing, typing and clearing a reply leave the tools in place.

Recheck the layout when the primary pointer changes. Keep the draft, caret and focus intact. Preserve Enter to send, the fine-pointer layout and the phone layout. [Compare Send visibility](index.html#reply-tools-send).

**W17 · Option C · Selected 18 December 2026.** On a touch device in a docked desktop thread, match chat’s 32 px Send button and centre it in a 44 × 44 px tap area. Keep the whole target inside the reply box and clear of neighbouring tools. Keep Send centred 37 px above the bottom of the window, including when a draft wraps. The empty box remains 46 px tall.

Leave 8 px between the end of the text and the first tool. Keep the draft’s leading edge at 16 px and the reply box inset at 8 px. Verify the tap area in enabled, disabled and forced-colour states. [Compare Send sizes](index.html#reply-tools-target).

**W18 · Option B · Selected 18 December 2026.** On a touch device in a docked desktop thread, give the reply tools 44 × 44 px tap areas with 8 px gaps. Give More menu items at least 44 px of height. If Emoji and More beside the draft would leave less than 96 px for text, put Emoji, More and Send in a row below the draft. Keep Emoji one tap away. At the default scale, stack below 280 px, show Emoji and More inline from 280 px, and show all three tools inline from 386 px under W15.

This is a narrow touch exception to W12. The stacked box starts at 86 px tall. Keep the 14 px bottom edge, the 37 px tool centres and W13’s text alignment. Preserve the reader’s place, draft, caret and keyboard focus across width and pointer changes. Keep fine-pointer, drawer and phone layouts independent. [Compare touch tools](index.html#reply-tools-spacing).

**W19 · Option C · Selected 18 December 2026.** On a touch device using desktop channel chat, give Attach, Emoji, GIF, Commands and Send tap areas of at least 44 × 44 px with at least 8 px between them. Keep the compact 26 px outlines around GIF and Commands and the 32 px Send button face. Preserve the centres of Attach and Send, the draft width and the 86 px starting height. Align the toolbar with the profile and thread controls 37 px above the bottom.

At 360 px of chat width, keep the full Commands label. Hide shortcut hints together when they do not fit. Preserve the user’s hint preference, draft, caret and focus across pointer changes. Keep phone and voice-room chat separate. [Compare channel chat tap areas](index.html#chat-tools-trial).

**W20 · Option B · Selected 18 December 2026.** On a touch device, match the inline GIF and slash command buttons in a docked desktop thread to the compact 26 px outlines in channel chat. Centre each outline inside the full 44 × 44 px tap area, leaving 9 px clear above and below. Retain the 8 px gaps, W15’s writing space and W18’s switch to More.

Keep the active fill inside the visible button, distinguish keyboard focus and draw a single outline in forced colours. Preserve the fine-pointer and phone layouts. [Compare thread button outlines](index.html#reply-tools-face).

**W21 · Option B · Selected 18 December 2026.** On a touch device with a docked desktop sidebar, keep the 32 px faces of Mute, Deafen and Settings inside adjacent 44 × 44 px tap areas. Reserve the trailing 4 px for the resize handle. Keep the name and status visible from 232 px, including the compact preset. Centre the avatar and controls 37 px above the bottom in V38’s 66 px strip.

This is the touch exception to V17’s spacing. The faces have 12 px between them and the tap areas meet without overlapping. Keep the 16 px avatar inset, keyboard focus and pressed states. Fine pointers and phone drawers keep their existing spacing. [Compare profile controls](index.html#profile-touch).

**W22 · Option A · Selected 18 December 2026.** Below 232 CSS px of docked desktop sidebar width, tap the avatar to open a small read-only popover above it with the full name and current status. At 232 px and above, keep the inline text and offer the same popover whenever the name or status is clipped. Wrap long names. Leave the channel list, call panel and V38 centre line in place. Keep the 32 px avatar inside a 44 × 44 px target and leave at least 8 px clear of Mute.

Keep hover available. Enter or Space opens the popover and focus stays on the avatar. Expose the expanded state and describe the button with the name and status once. Dismiss on Escape, a second tap, tapping outside or tabbing away. From 232 px, close it and show the two inline lines again. If the avatar had focus, move it to the first available profile control. [Compare narrow profile details](index.html#profile-details-trial).

**W23 · Option B · Selected 18 December 2026.** On a touch device in desktop text chat, keep the sidebar call actions in one row. Give each action at least 44 × 44 px of tap space around a 30 px high face. Keep the first and last faces 16 px from the inside edges. Keep Leave last, the existing order with and without Invite, and V20’s two-to-one split for Listen only.

Leave 8 px between targets when space permits. With four actions below 233 px, reduce the gaps between tap areas until they meet, then extend the outer targets into the padding as needed. Keep the faces visually separate and the targets clear of each other and the resize handle. Preserve V16’s panel height and V38’s bottom alignment. Fine pointers, phone drawers and the call screen keep their own controls. [Compare call buttons](index.html#call-touch).

**W24 · Option B · Selected 18 December 2026.** On a desktop touch screen, tap the signal bars to open Connection details when the delay is hidden. Tap the delay itself when shown. Keep the status and room name as a separate way back to the call, including in Listen only. Give both actions at least 44 × 44 px of tap space. While connecting or reconnecting, keep Return available and the bars inactive.

Keep the bars on the 16 px line. Move both lines of status text from 40 to 44 px only when the bars are a button, so a tap on the first letter returns to the call. Keep the full accessible description and use “Lounge · mic off” for the sample Listen only line. Preserve focus across 232 px, clear the W23 tap areas and keep the panel height. Fine pointers follow V19. [Compare status and details targets](index.html#status-touch).

**W25 · Option A · Selected 18 December 2026.** Keep 30 px channel rows and compact section headings in the docked desktop sidebar, including on touch screens. Keep W04’s horizontal alignment and W06’s selected and unread markers. Switching the primary pointer leaves the list density unchanged. The phone drawer keeps its own target sizes.

At 560 px high with a call open, eight full channels fit in the sample, compared with five at 44 px. Check the current channel, unread badges, keyboard focus and the room count beside Go live at the minimum sidebar width. People listed under voice rooms are a separate decision. [Compare channel heights](index.html#channel-rows).

**W26 · Option B · Selected 18 December 2026.** On a desktop touch screen, give each person beneath a voice room a 30 px row in the docked sidebar. Match the W25 channel height. Keep the 20 px avatar and 16 px LIVE badge centred. Extend the badge’s tap area to the full 30 px row height and out to the row’s trailing edge. Keep it separate from the avatar and name, adjacent rows and the sidebar splitter.

Check a long name beside both a muted microphone and LIVE at 200 px, with the full name available to assistive technology. Preserve the speaking ring, keyboard focus, and the same target when watching or stopping. Keep the existing mouse and phone layouts. [Compare voice participant rows](index.html#people-rows).

**W27 · Option B · Selected 18 December 2026.** In the docked desktop sidebar, tapping a person’s name or avatar always opens their profile, including when they are streaming. Tap the separate stream badge to watch directly. When already watching, the badge stops playback and the name still opens the profile. Keep Watch in the profile when available.

Keep the W26 touch geometry. Tab from the name to the badge, let Enter and Space activate the focused button, and return focus to the name after dismissing the profile. Check touch and mouse input on the same device, the member menu, hold to move and unavailable streams. Preserve existing mouse and phone behaviour. [Try tapping a live name](index.html#live-tap).

**W28 · Option A · Selected 18 December 2026.** On desktop touch screens, keep LIVE at rest on the badge for another person’s available stream. Keep WATCH on hover or keyboard focus. The accessible name identifies whose stream the button will play. Tapping the name or avatar still opens Profile under W27.

Preserve W26’s 48 × 16 px badge and 56 × 30 px tap area. Check the badge beside a muted microphone at the narrowest sidebar width. The appearance during playback is a separate decision. [Compare available stream badges](index.html#stream-badge).

**W29 · Option C · Selected 18 December 2026.** On desktop touch screens, add a 12 px eye beside LIVE on the solid badge for each stream you’re watching. Name the pressed button “Stop watching [name]’s stream”. Tapping it stops playback only for you. The person stays live and their badge returns to W28. Tapping the name or avatar still opens Profile.

Keep the 48 × 16 px face centred in the 56 × 30 px tap area. Check both watched streams together, a muted person with a long name at 200 px, keyboard focus and the eye in forced colours. [Compare watched streams](index.html#watched-badge).

**W30 · Options B + C · Selected 18 December 2026.** On desktop touch screens, when you’re watching two streams, show a circled minus beside LIVE inside a thin red outline on other people’s unwatched streams. Use the normal foreground colour for both the icon and the word. Keep the two watched badges solid with an eye, and your own share solid with LIVE alone.

Keep the 48 × 16 px face and the 56 × 30 px tap area. On focus or hover, keep the minus and LIVE, and explain the two-stream limit in the accessible name. When either stream stops, restore the available badge across rooms immediately. Check forced colours, long names and the 200 px sidebar. [Compare badges at the limit](index.html#limit-badge).

**W31 · Option C · Selected 18 December 2026.** On a desktop touch screen, tapping a W30 badge opens a chooser anchored to the badge. Ask “Watch Ari instead?” using the actual person’s name. Offer one Replace button for each stream you are watching, including streams in other rooms, and Cancel. Leave both streams alone until you choose. Give Cancel initial keyboard focus. Dismiss with Escape, an outside tap or a second tap on the badge.

Check that the requested stream and both watched streams are still current before stopping anything. Replace only the stream you choose. Keep the other playing and never exceed two. The broadcaster’s share continues for everyone else. Check long names and 44 px controls at 200 px, focus return and changes while the chooser is open. [Compare actions at the limit](index.html#limit-action).

**W32 · Option C · Selected 18 December 2026.** If the stream you chose to replace has stopped and the new stream fails to connect, automatically try once to restart the previous stream. Keep the other stream playing. Tell the viewer which stream failed and whether the previous one restarted. Playback can bring sound back without another tap.

Release the failed connection first. Restore only the same broadcast, while it is still available and the slot is still free. If it ended, restarted as a different broadcast or cannot reconnect, explain what happened and leave the slot free. Keep deliberate cancellation separate from connection failure. [Compare recovery after a failed switch](index.html#switch-failure).

**W33 · Option A · Selected 18 December 2026.** While a replacement stream is connecting, show Cancel. A deliberate cancellation stops the pending connection and leaves the slot free. Keep the other stream playing and move focus from the removed tile to the remaining one. Tell the viewer whose connection stopped and who is still playing.

Record cancellation before releasing the slot. Ignore late results from that attempt, including errors. W32’s automatic recovery applies only to a genuine failure. The viewer can choose the previous stream again from its LIVE badge if it is still available. [Compare cancelling a switch](index.html#switch-cancel).

**W34 · Option B · Selected 18 December 2026.** If the device discovers it cannot play the new video after stopping the previous stream, explain why, release the unplayable stream’s slot and automatically try the previous broadcast once under W32. Keep the other stream playing. Give the reason and the outcome together, for example “This device can’t play Ari’s stream. No AV1 decoder. You’re watching Mara again.”

Check support before stopping a stream whenever possible. If the device already knows it cannot play the new video, leave both streams playing. Respect W33 cancellation and ignore late results. Preserve focus outside the failed tile. If focus was inside, move it to the restored stream or the surviving one. A video that may stutter is a separate case. [Compare unsupported playback](index.html#decode-trial).

**W35 · Option B · Selected 18 December 2026.** If the new 4K stream may stutter and a playable lower resolution is ready, keep both original streams playing while the viewer chooses. In the W31 chooser, offer “Watch at 1080p”, “Watch in 4K” and “Cancel”. Label the lower version with its actual resolution. Give Cancel initial focus. Dismissing the chooser leaves both streams playing.

Recheck the chosen version and both current streams before switching. If the chosen version has disappeared, explain why and keep both streams playing. Never silently substitute another resolution. Once the switch starts, use W32–W34 for failure and cancellation. [Compare resolution choices](index.html#quality-trial).

**W36 · Option B · Selected 18 December 2026.** If the new 4K stream may stutter and no lower resolution is available, keep both original streams playing. Warn the viewer in the W31 chooser and offer “Watch in 4K” and “Cancel”. Give Cancel initial focus. Switch only after the viewer chooses 4K. Cancelling leaves both streams playing.

Use the warning for a playable stream. If the device cannot play it, follow W34. Stutter alone does not trigger W32 recovery. [Compare the 4K-only warning](index.html#only-4k).

**W37 · Option B · Selected 18 December 2026.** If a playable 1080p version becomes available while the W36 warning is open, automatically add “Watch at 1080p” above “Watch in 4K” and “Cancel”. Keep both original streams playing. Leave focus where it is and announce availability once.

Allow room for the expanded chooser when placing the warning. Keep its bottom edge fixed so neither existing button moves, even near the top of the window. Show the real resolution and recheck availability on selection under W35. Ignore late updates after dismissal. [Compare a new resolution arriving](index.html#late-quality).

**W38 · Option B · Selected 18 December 2026.** If the viewer chooses 1080p just as it becomes unavailable, keep both original streams playing. Replace the 1080p button with an explanation in the same space. Retain the stutter warning and keep “Watch in 4K” and “Cancel” in their original positions. A second tap where 1080p was must do nothing.

Announce the reason once and move keyboard focus to Cancel. Switch only on an explicit 4K choice after rechecking availability. If 4K is gone too, explain and offer Dismiss. Apply the same rule whether the lower resolution was present from the start or arrived during the warning. [Compare unavailable resolution choices](index.html#expired-quality).

**W39 · Option B · Selected 18 December 2026.** On desktop touch screens, give the channel header’s compact buttons adjacent 44 × 44 px tap areas. Keep the 30 px faces. When Search shows its label, retain its full width and give it a 44 px high tap area. Keep Search directly accessible.

Centre the controls in the 51 px area above the divider in the shared 52 px header. Keep the trailing face in place and the targets clear of the Windows caption buttons and pane splitters. Apply this to text channels with a coarse primary pointer. Fine pointers, phone, voice and active search headers keep their existing layouts. [Compare header tap areas](index.html#header-trial).

**W40 · Option B · Selected 18 December 2026.** In desktop text channels with a coarse primary pointer, show Threads, Pins and Notifications beside Members at 520 px of usable chat width. Keep Search one tap away as a magnifying glass through 559 px. Show the Search label from 560 px. Below 520 px keep the three tools in More. The compact layout keeps the folded actions.

Measure after reserving the Windows caption area where it shares the chat header. Start the labelled Search field at 120 px. Let it grow with the available width minus 442 px, up to 210 px at 652 px. Keep W39’s targets and shared centre line. Keep focus on Search when its label changes. Transfer focus between More and the visible tools as they fold or expand. W08 still applies to fine pointers. [Compare expansion order](index.html#header-expansion).

**W41 · Option B · Selected 18 December 2026.** In desktop text channels with a coarse primary pointer, wait until the W40 Search label is visible. Show the topic beside the channel name when at least 96 CSS px remain for topic text, or when the whole topic fits in less space. Count the divider, gaps and padding before measuring the text space. Use an ellipsis for longer topics. Hide the divider with the topic when neither condition holds.

Give the channel name and W39 controls priority. Keep the 52 px header and shared vertical centre across the server, chat, Members and Windows caption controls. Keep the full topic available to assistive technology. [Compare topic visibility](index.html#header-topic).

**W42 · Option C · Selected 18 December 2026.** On desktop touch screens, tap the channel name or its visible preview to read the full topic. Include the hash in the same button. Keep the existing appearance without an extra icon, even when W41 hides the preview. Keep the target at least 44 px square, size it to the content and leave the remaining header space free. A channel with no topic gets no extra control.

Show the full name and selectable, wrapping topic in a read-only popover. Preserve the channel heading. Give the button the channel name and describe it with the topic once. Expose its expanded state. Enter and Space open it with focus on the trigger. Escape, a second tap, an outside tap or tabbing away closes it. Keep the toolbar and header height fixed. [Compare ways to open the topic](index.html#header-access).

**W43 · Option B · Selected 18 December 2026.** In desktop text channels in the Windows app with a coarse primary pointer, leave at least 44 CSS px of clear header space immediately before the chat tools for dragging the window. Keep this space available when the topic is hidden. Count the existing 8 px gap toward the 44 px minimum. Exclude the native caption buttons and top resize edge.

Measure the W41 preview after reserving that space. Let a long channel name shorten when necessary. Keep the W42 name and preview tappable, the W39 tools on their shared centre line and the header 52 px tall. Leave the gap unmarked in the app. Web and fine-pointer layouts stay unchanged. [Compare Windows drag space](index.html#header-drag).

**W44 · Option B · Selected 18 December 2026.** On a docked desktop sidebar with a coarse primary pointer, let the server menu and Invite tap areas meet without overlapping. Centre the 32 px menu face and 30 px Invite face in 44 px tall buttons on the shared 52 px header line. Keep the menu target 8 px from the leading edge and its content at 16 px. Give Invite a 44 px square target extending 8 px towards the name and 6 px towards the divider. This preserves the full name space and leaves 4 px clear for resizing. When Invite is unavailable, extend the menu to that reserve.

Keep W43’s drag space before the chat tools. Leave fine pointers, drawers and phones unchanged. Check both sides of the seam, keyboard focus and the Windows resize edge. [Compare server controls](index.html#header-server-trial).

**W45 · Option C · Selected 18 December 2026.** Below 232 CSS px in a docked desktop sidebar with a coarse primary pointer, hide the repeated server icon in the header. Keep the icon in the rail and keep Invite beside the name whenever permitted. Restore the header icon at 232 px, including the compact preset. Use the same width boundary as the profile strip. Preserve W44’s tap areas and W43’s drag space.

Let the full name wrap in the server menu. Keep the accessible name intact as the icon changes. At 200 px with Invite, hiding the icon gives the name 106 px instead of 80 px. Check both sides of 232 px, with and without Invite and the optional icon. Leave fine pointers, drawers and phones unchanged. [Compare server names](index.html#header-name-fit).

**W46 · Option B · Selected 19 December 2026.** On a docked desktop sidebar with a coarse primary pointer, keep the 32 px Search or jump to field in a 44 px tall button. Extend the tap area 8 px above the face and 4 px below it. The field stays centred at y = 78 px with the first Members label or active search query. The target starts at y = 54 px and ends at the channel list’s clipping edge at y = 98 px. Keep the first unscrolled row at y = 104 px.

Use W04’s 8 px side insets, 16 px icon start and 40 px label start. Draw focus and pressed states on the field. Check taps on either side of the scrolling boundary, with shortcut hints on and off, and preserve focus when the primary pointer changes. Keep the fine-pointer field, drawers and phone controls unchanged. [Compare Jump tap areas](index.html#header-jump).

**W47 · Option B · Selected 19 December 2026.** In the docked desktop sidebar, keep “Search or jump to…” intact on touch and mouse. When shortcut hints are enabled, show the current shortcut only if the full label, gap and shortcut fit together. Hide the hint as a whole when space runs short and restore it as soon as it fits. Measure the actual text after a resize, shortcut change or font change. Keep the hint absent when disabled or unassigned.

Keep the shortcut active when its hint is hidden for space. Preserve the button’s accessible name, focus, W04 text start and W46 target. Expose the assigned keys through `aria-keyshortcuts` and hide the visual hint from assistive technology to avoid repetition. Check Ctrl K, a longer binding, an unassigned shortcut and pointer changes. [Compare Jump hints](index.html#header-hint-fit).

**W48 · Option B · Selected 19 December 2026.** In the docked desktop sidebar, centre the 20 px server icon on the same 24 px axis as the smaller Jump and channel icons. Start the server icon at 14 px, the exception to W04 and W44’s 16 px content inset. Keep the 6 px icon-to-label gap so the server name starts at 40 px, aligned with the Jump label and channel names. Without an icon, start the name at 16 px. This includes W45’s touch layout below 232 px.

Keep the button edges, the gap before the chevron and the shared header centre unchanged. Apply this to mouse and touch. Check long names and Invite permissions with and without a server image. Keep the drawers and phone layout separate. [Compare server icon alignment](index.html#header-mark-align).

**W49 · Option B · Selected 19 December 2026.** In the docked desktop sidebar, align the left edge of each participant’s 20 px avatar with the start of the voice room name at 40 px. Use a 32 px indent inside the channel surface, which starts at 8 px. Keep an 8 px gap after the avatar so the participant’s name starts at 68 px. Align any room subtitle with the room name.

Measure from the inside edge of the sidebar to the avatar box, excluding the speaking ring. Keep the 28 px mouse rows and W26’s 30 px touch rows, separate profile and LIVE targets, and centred mute and stream indicators. Check the narrowest sidebar with a long name, a muted microphone and a stream. The phone drawer keeps its own spacing. [Compare participant alignment](index.html#people-indent).

**W50 · Option C · Selected 19 December 2026.** Below 232 CSS px in the docked desktop sidebar, put the crossed microphone before the participant’s avatar. Centre the 14 px icon on the channel icon column, 24 px from the inside edge. Use that position for muted people with and without a stream, on both mouse and touch. Keep the icon vertically centred in the row.

The mic indicates status. It adds no action or tab stop. Keep the mute state in the profile button’s accessible name, W49’s 40 px avatar and 68 px name starts, and the separate LIVE target. At 200 px, a muted streamer has 49 px for their name. Check 231 and 232 px, keyboard focus and the watched and viewing-limit badges. [Compare narrow sidebar mute icons](index.html#people-mute).

**W51 · Option B · Selected 19 December 2026.** Keep the crossed microphone before the avatar at every docked desktop sidebar width. Extend W50’s 24 px centre line through the compact and default widths and up to 380 px. Use the same column for muted participants with and without a stream. Keep LIVE at the trailing edge.

Widening the sidebar must never shorten the name or move the mic across the row. At 232 px a muted streamer has 81 px for their name, and at 264 px they have 113 px. Check both row heights, focus during resize, a busy room and all three stream badge states. [Compare mute positions across widths](index.html#people-mute-wide).

**W52 · Option A · Selected 19 December 2026.** In the docked desktop voice list, show a moderator mute as a red crossed mic with a small shield over its lower right corner. Centre the 14 px mic on W51’s 24 px axis. Use a 9 px shield badge with 1 px padding. Let the badge extend 5 px to the right and 4 px below the mic, with its background matching the row at rest, on hover and during a press.

Keep the avatar, name and LIVE target in place. The shield costs no name space. Keep “Muted by a moderator” in the tooltip, the profile and the profile button’s accessible name. The mark is informational and adds no tab stop. Show it ahead of an ordinary mute when both apply. Check legibility at actual size, in forced colours and at 1.25× and 1.5×. [Compare moderator mute marks](index.html#people-moderator).

**W53 · Option B · Selected 19 December 2026.** In the docked desktop voice list, leave the space before another participant’s avatar blank when Noise has neither a mic track nor a mute report for them. A missing track alone cannot tell us whether they chose Listen only or muted themselves. Keep “Mic status unknown” in the profile and the profile button’s accessible name.

Keep the avatar and name at 40 and 68 px as the status changes. Show a confirmed mute on W51’s 24 px axis, with W52’s shield when a moderator muted the person. A blank space makes no claim that the mic is on. [Compare unknown mic states](index.html#people-no-mic).

**W54 · Option C · Selected 19 December 2026.** In Listen only, show neutral headphones before your own avatar in the docked desktop voice list. Centre the 14 px headphones in the row on W51’s 24 px axis. Keep the avatar, name and LIVE badge in place. Say “Listening only · Mic off” in your profile and tooltip and include the state in the profile button’s accessible name.

The headphones are informational. Keep V21’s crossed mic on the profile control that turns on the microphone. Show one mark at a time, giving W52’s moderator mute first priority and crossed headphones for deafen next. Return to plain headphones when those restrictions clear and you’re still listening only. Use this symbol only for your own known state. Keep W53 for unknown remote states. [Compare Listen only rows](index.html#people-listener).

**W55 · Option B · Selected 19 December 2026.** In the docked desktop sidebar, show a neutral 14 px monitor before the avatar of someone streaming in a room without joining its voice call. Centre it on W51’s 24 px axis. Keep the 40 px avatar and 68 px name starts and the separate LIVE button. List these people after the voice participants, without a new heading. The count includes only people in voice.

Use the monitor when the host supplies a separate voice list and the publisher of an original video track is absent from it. A missing microphone or a combined member list alone cannot establish this. Keep the monitor informational. Explain “Streaming without joining the call” in the tooltip and accessible name. Include the room in the profile and keep Watch available there. [Compare streaming outside voice](index.html#people-share-only).

**W56 · Option C · Selected 19 December 2026.** In the docked desktop Members pane, give people who stream without joining voice a separate “Streaming only” group after the voice rooms and before Online. Hide the group when empty. Count its members once and keep each room’s voice count consistent with W55. Show each person once in the Members total.

Use the existing 36 px group heading and 44 px member row. Keep avatars at 16 px and names and activity at 58 px. Show a 12 px monitor with “Streaming · Lounge” using the room’s actual name. Give the full activity in the profile and accessible name. The row opens the profile, where Watch remains available. [Compare Members groups](index.html#member-streams).

**W57 · Same-channel rule · Clarified 19 December 2026.** A person who is both in a voice call and broadcasting a stream must do both in the same channel. Show them once in that voice group. Keep W55 and W56 for someone streaming without a call. Watching another person’s stream is a separate activity.

**W58 · Option A · Selected 19 December 2026.** In docked desktop Members, keep “Streaming in Lounge” under the name of a person streaming in their voice channel, using the actual room name. Keep the 44 px row and show the mute only in the profile. Give the profile status in full for both visual and screen reader access. Say “Muted” for a confirmed mute and “Muted by a moderator” when applicable. A missing microphone alone does not establish a mute.

Keep W51 and W52’s sidebar marks, W56’s Streaming only group and the profile’s Watch action. [Compare mute details in Members](index.html#member-streams).

**W59 · Option B · Selected 19 December 2026.** In a desktop profile, let the full streaming activity and room name wrap beside the avatar. Show a confirmed mute on a separate line below the activity, aligned with the name. Use the secondary text colour and the same type size as the activity. Keep “Muted by a moderator” together whenever it fits. When no mute is confirmed, omit the mute text. Keep both lines available to screen readers.

[Compare desktop profile status layouts](index.html#profile-activity).

**W60 · Option B · Selected 19 December 2026.** When a streamer mutes or unmutes in an open desktop profile, hold the bottom edge still. Grow or shrink the card above the volume slider and actions so those controls stay under the pointer. Keep W59’s whole mute line visible. If the upper edge reaches the available window boundary, including the Windows caption, move the controls down only by the remaining distance needed.

Update the status in place. Preserve focus, the current volume and any slider drag. [Compare profile positions](index.html#profile-update).

**W61 · Option B · Selected 19 December 2026.** In another person’s desktop profile, keep Message on the left and first in the action row’s keyboard order. Show Watch on the right while a stream is available, before the moderation shield when present. Keep at least the standard 8 px gap. When Watch appears or disappears, keep Message and moderation in place and preserve W60’s vertical alignment.

Track focus by action. If Watch vanishes while focused, return focus to Message. [Compare profile actions](index.html#profile-actions).

**W62 · Option C · Selected 19 December 2026.** When you can invite someone to your voice call from their desktop profile, put an add-person button between Message and Watch in the W61 row. Give it the accessible name “Show voice invitation”. The first activation reveals a full-width button above the row, such as “Invite to Studio”. Wrap the full room name. Only a separate activation of that named button sends the invitation.

Expose the expanded state, focus the revealed button and ignore held Enter repeats. Escape or another press on the icon closes the invitation and returns focus to the icon without sending. Keep Message left, Watch right and the optional moderation shield last. [Compare invitation layouts](index.html#profile-invite).

**W63 · Option B · Selected 19 December 2026.** If a moderator moves you to another call while the W62 invitation is open, replace the named button with plain text in the same space, such as “Now in Workshop · No invite sent”. Keep that spot free of controls so a tap already in progress cannot send or change the volume. Keep the note until you reopen Invite or close the profile. Let a long room name wrap upward with the W61 action row in place.

Mark the invitation collapsed. If the old button had focus, return it to the add-person icon. Ignore repeated Enter presses. When you reopen Invite, show the new room and require a separate press to send. Recheck the connected room ID and the recipient’s eligibility before sending. [Compare call changes](index.html#profile-move).

**W64 · Option B · Selected 19 December 2026.** In desktop profiles, group the add-person icon with Message on the left. Leave the standard 8 px gap between the two controls. Keep Watch and the optional moderation shield on the right, with the flexible space between groups. The icon stays put when a stream starts or stops, including when neither right-hand control is present.

Keep keyboard order consistent with the visible controls. When streaming changes, preserve an open invitation or W63’s note. Keep focus on the icon or the named button if it was there. If Watch disappears while focused, return focus to Message. [Compare Invite and Watch positions](index.html#profile-watch).

**W65 · Option B · Selected 19 December 2026.** On desktop with a coarse primary pointer, keep the 28 px faces for Message, Invite, Watch and moderation. Centre each in a tap area at least 44 × 44 px. Leave at least 8 px between tap areas. Keep Invite beside Message on the left through changes to Watch and moderation. Use the 8 px above and below the row so the closed profile keeps its height and the buttons stay on the same centre line as in W64.

Give the revealed invitation and W63’s replacement note at least 44 px of height. Leave 8 px clear above the bottom targets. Grow the card upward when space permits. Draw keyboard focus on the compact face. Keep the mouse layout and phone rules unchanged. [Compare desktop profile tap areas](index.html#profile-taps).

**W66 · Option B · Selected 19 December 2026.** In another person’s desktop profile on a touch screen, keep the volume reading, Reset and mute in a 44 px row. Put the full-width slider in a second 44 px row, with 8 px between rows. Keep Reset and mute at least 44 × 44 px with an 8 px gap. Align the slider with the profile content edges and leave the W65 actions below it.

Keep the slider and mute in place as Reset disappears at 100% and returns at other values. Preserve the 0–200% range, 5% steps, mute and restore. When Reset hides after activation, return keyboard focus to the slider. Keep the compact mouse layout. [Compare volume layouts](index.html#profile-volume).

**W67 · Option B · Selected 19 December 2026.** On a desktop touch screen, use a 20 px round handle for the member profile volume slider. Centre it on the 4 px track inside W66’s full-width, 44 px tall input. Keep the 2 px ring inside the handle and the size steady during hover and drag. Preserve the 0–200% range and 5% steps. Use the native slider in forced colours and keep the 12 px handle for a mouse. [Compare handle sizes](index.html#profile-thumb).

**W68 · Option B · Selected 19 December 2026.** In Voice & audio on a desktop touch screen, keep the Voice, Microphone and Soundboard volume sliders beside their labels in the 240 px control column. Use W67’s 20 px round handle on a 4 px track inside a 44 px tall input. Keep the existing row height. Align the right edge of each percentage with the controls above and reserve four characters so the track stays still. Preserve V10’s placement and V11’s scales, the 12 px mouse handle, native forced colours and the phone layout. [Compare settings sliders](index.html#settings-volume-touch).

**W69 · Option B · Selected 19 December 2026.** On a desktop touch screen while watching one stream, keep the 28 px volume bar and use a 20 px round handle. Give the speaker a 44 × 44 px tap area and the slider a 44 px high input with 8 px between them. Keep the range at 0–100% in 1% steps. Centre the bar on the same line as the video actions when they sit side by side.

Use a 120 px slider when space allows. In the trial it grows from 90 px at a 510 px picture width to 120 px at 540 px. Below 510 px the volume button opens the bar above the controls, with at least 8 px between tap areas. For narrow pictures, apply [W74](index.html#stream-width-touch) to the expanded bar. Escape closes it and returns focus to the button. Preserve mouse, phone and two-stream layouts. [Compare stream volume bars](index.html#stream-volume-touch).

**W70 · Option A · Selected 19 December 2026.** In Focus on a desktop touch screen with one stream, keep the 32 × 28 px icon buttons at the bottom right and give each an adjacent 44 × 44 px tap area. Leave 12 px between the visible buttons. Give the labelled Stop watching button the same 44 px tap height and enough width for its text. Keep the controls centred 26 px above the picture edge, in line with W69’s volume bar, and the Fullscreen button face 12 px from the right edge.

When volume opens above the row, leave 8 px clear between the tap areas. Keep the existing action order. Preserve the mouse, phone, Grid and two-stream layouts. [Compare action spacing](index.html#stream-action-touch).

**W71 · Option B · Selected 19 December 2026.** On a desktop touch screen while watching one stream, shorten “Stop watching” to “Stop” when the picture gets narrow. Keep the × beside the text and show it alone only when the short label no longer fits. Keep the accessible name “Stop watching” throughout. This action stops playback only for the viewer. Keep W69’s slider, W70’s adjacent targets and keyboard focus in place as the label changes.

In the English example with audio and Pop out, the full label fits from 559 px and “Stop” from 313 px. Measure the available space and actual text for other fonts, languages and action sets. [Compare Stop labels](index.html#stream-stop-touch).

**W72 · Option B · Selected 19 December 2026.** In Focus with one stream on a desktop touch screen, keep the bottom row over the picture. When the available actions no longer fit, show Stop watching, More, Volume (with audio) and Fullscreen. Put Stats, Pop out (when available) and Theater under More, in that order. Keep the 44 px tap areas and the 26 px centre line. Escape closes More and returns focus to its button.

Allow 6 px clear at each end. Six icon targets need 276 px of picture width, five need 232 px and four need 188 px. Count the available actions before folding them. Keep W71’s accessible name on the ×. Preserve mouse, phone, Grid and two-stream layouts. [Compare short windows](index.html#stream-overflow-touch).

**W73 · Option A · Selected 19 December 2026.** In Focus with one stream on a desktop touch screen, keep the playback buttons in place when Volume opens. If the bar’s tap area would leave less than 8 px below the top labels, temporarily hide LIVE, the streamer’s name and the quality label together. Keep the stream’s accessible name available. Restore all three labels when Volume closes, including on Escape, and return keyboard focus to Volume on Escape.

In the example the labels end 40 px below the picture’s top edge and the open bar’s tap area reaches 100 px above its bottom edge. Hide the labels below 148 px of picture height and keep them at 148 px or taller. Preserve the 8 px gap above the playback buttons. [Compare volume layouts](index.html#stream-sound-touch).

**W74 · Option B · Selected 19 December 2026.** In Focus with one stream on a desktop touch screen, keep the expanded volume bar on the video. Align its right edge with Fullscreen, 12 px inside the picture, and leave at least 12 px clear on the left. When space runs out, hide the percentage first. Shorten the slider only after the remaining controls no longer fit. Keep the 20 px handle, the 44 px tap height, the 8 px gap to the speaker and the accessible value in 1% steps.

In the example, show the percentage from 246 px of picture width. Below that, keep the full 120 px slider down to 208 px, then shorten it by 1 px per pixel of lost width. At 188 px it measures 100 px. This refines W69’s expanded bar and preserves W72’s playback buttons and W73’s label behaviour. [Compare narrow volume bars](index.html#stream-width-touch).

While Volume is open, a resize keeps its value and focus. During a drag, hold the slider’s position, width and percentage layout until release or cancellation, then fit the bar to the new picture. Resizing alone must never change the volume.

**W75 · Option C · Selected 19 December 2026.** On a desktop touch screen with one stream in Focus, when W74 hides the percentage, briefly show the exact level in place of the speaker icon beside the slider. Keep the speaker’s mute action, accessible name and 44 px tap area unchanged. Keep the slider and playback buttons still. The slider announces the value once, so hide the temporary digits from assistive technology.

Show the number during a drag or keyboard adjustment. In the example the speaker icon returns about 800 ms after release or the last key change. Restore it immediately on blur, Escape or mute. When the regular percentage fits, keep the icon visible throughout. [Compare adjustment feedback](index.html#stream-level-touch).

**W76 · Option B · Selected 19 December 2026.** In Focus with one stream on a desktop touch screen, when the picture is too short to show several readings between the labels and playback buttons, hide LIVE, the streamer’s name and the quality label while Stats is open. Below 184 CSS px of picture height, use that space for a scrollable Stats panel inside the picture. Keep the stream’s accessible name, participant strip and playback buttons in place.

Inset the panel 12 px from the top and sides. Leave 8 px above the bottom tap areas. Scroll the readings independently and keep the scroll position on resize. Stats and Volume close each other. Restore the labels when Stats closes unless W73 hides them for Volume. Escape returns focus to the opener, including More when opened through its menu. [Compare Stats panels](index.html#stream-stats-touch).

**W77 · Option B · Selected 19 December 2026.** On desktop touch with one stream in Focus, when Stats is under More, replace More with a highlighted Stats button while the panel is open. Keep the same 44 px tap area and centre line. Expose Stats as pressed and connect it to the panel. Tap it once to close Stats and restore More in the same spot. Pop out and Theater are available again once Stats closes.

Keep focus in the scrollable readings on open. Escape returns focus to the restored opener. If the picture now fits the full row, use the direct Stats button in place of More. Opening Volume also restores More and moves focus to the slider. [Compare ways to close Stats](index.html#stream-close-touch).

**W78 · Option A · Selected 19 December 2026.** On desktop touch with one stream in Focus, tapping the video quality reading always opens Stats in one tap, including when the chart is already in the playback row. Keep Stats accessible through the row or More as well. Give the quality button a 44 px minimum tap height and width. Align its 28 px face with Fullscreen, 12 px inside the right edge, and centre it 26 px below the top edge.

Keep the full reading and “Open stats” in the button’s accessible name. Opening Stats moves focus to the readings. When W76 hides the top labels, use the highlighted chart to close Stats. Escape restores the labels before returning focus to the quality button if it opened Stats. [Compare quality shortcuts](index.html#stream-quality-touch).

**W79 · Option A · Selected 19 December 2026.** On desktop touch with one stream in Focus, drop the codec first when the quality reading crowds the streamer’s name. If the name still needs space, drop the frame rate and keep the resolution. Preserve a measured **0 fps** in text, even when it must replace the resolution. Keep LIVE, the name and the quality button on the same line. The button keeps W78’s tap area, full accessible reading and one-tap access to Stats.

Measure the available space against the actual text. The example keeps the full name or at least 44 px of longer names when possible. A reading can step from H264 · 1440p144 to 1440p144 to 1440p. Truncate a long name with an ellipsis and keep the full name accessible. [Compare name and quality fit](index.html#stream-fit-touch).

**W80 · Option A · Selected 19 December 2026.** On desktop touch with one stream in Focus, show a chart icon in the quality button while the video connects, even when the sender has announced a codec. Keep the 28 px face, right alignment and 44 px tap area from W78. Give it the accessible name “Open stats · No reading yet”. Omit the status dot until the decode state is known.

Opening Stats shows “Waiting for video” and labels any sender-provided codec as advertised. Replace the chart with the first available reading in place. For example, show 720p when the decoded size arrives and add the frame rate when measured. Preserve an open panel, keyboard focus and the button’s right edge. A measured 0 fps stays visible under W79. [Compare connecting states](index.html#stream-start-touch).

**W81 · Option B · Selected 19 December 2026.** On desktop touch with two equal streams, show Volume on the picture whose game audio you are listening to. Keep the sound switch on each picture that has game audio. Only one stream plays game audio at a time. Leave voice volume alone.

Place Volume immediately before Fullscreen. Open its slider above the playback row, keeping the buttons centred 26 px from the bottom and 8 px clear of the slider’s tap area. Escape closes the slider and returns focus to Volume. Switching sound closes the old slider and recalls the other streamer’s saved level. Muting leaves both streams silent. [Compare volume placement](index.html#duo-volume-touch).

**W82 · Option B · Selected 19 December 2026.** On desktop touch with two equal streams, shorten both sound switches together. Start with “Game audio on · Mute” and “Listen to game”. When either label runs out of room, use “Mute” and “Listen” on the same step. If either short label still cannot fit, use icons on both pictures. Apply the same rule side by side or stacked.

Measure the actual text against each picture’s controls, including Volume on the audible stream. If only one stream has game audio, fit that switch on its own. Preserve each 44 px tap area, the 26 px centre line, the accessible name and the pressed state. At the 232 px minimum in the browser, the icon tap areas may meet without overlapping. [Compare sound labels](index.html#duo-switch-touch).

**W83 · Option B · Selected 19 December 2026.** On desktop touch with two equal streams, use the sliders icon on the audible stream’s Volume button beside Fullscreen so it stays distinct from the speaker on the left sound switch when W82 shortens labels to icons. Keep the sliders icon across two-stream widths.

Preserve the 32 × 28 px face centred inside W81’s 44 px tap area on the 26 px centre line, its accessible opener label and expanded state, the slider above the row, and the mute speaker inside the bar. Keep single-stream and phone controls separate. [Compare Volume icons](index.html#duo-volume-icon).

**W84 · Option B · Selected 19 December 2026.** On desktop touch with two equal streams, return the quality reading to the top line beside LIVE and the streamer’s name (fitted by W79, retiring the 48 px drop on touch). Tapping the reading opens Stats in place on that picture and replaces the reading with a highlighted chart button in the same top-right 44 px tap area (`right: 6px; top: 4px`, 32 × 28 px face at 12 px inset) so one tap closes Stats. Enable the `S` shortcut in two streams as well.

Below 184 px of picture height (328 px wide at 16:9), hide LIVE and the streamer’s name while Stats is open and inset the scrollable panel 12 px from the top and left, 58 px from the right (8 px clear of the close button) and 56 px from the bottom (8 px clear of the playback row). From 184 px tall, keep LIVE, the name and the highlighted chart visible above a full-width panel (`top: 56px; bottom: 56px`). Both streams can hold Stats open at once, or Stats on one and Volume on the other; opening Volume closes Stats on that picture only. When Volume opens on a picture shorter than 156 px (278 px wide), hide the top row and quality button so top and bottom 44 px targets stay at least 8 px apart. Tapping or scrolling inside Stats or Volume never leads the stream; Escape closes only the active panel and returns focus to that stream’s quality button. Keep forced-colour borders on the status dot and pressed close button. [Compare quality actions](index.html#duo-stats-touch).

**W85 · Option B · Selected 19 December 2026.** On desktop touch in 3:1 Focus with two streams, the lead picture inherits W69–W80 by picture width and shows W81’s Listen switch without a slider whenever the smaller stream holds game audio. Keep visual and DOM order aligned with the lead first. On the smaller stream, tapping the picture swaps it into the lead while keeping game audio on the same stream; show only two 44 × 44 px targets centred 26 px from the bottom with an 8 px gap — Stop ×, then a Listen/Mute switch (with pressed state) when the stream has game audio. Stats, Pop out, Theater, Fullscreen and the level slider stay on the lead.

Below 96 px of picture height (such as `126 × 71` in an 820 × 560 stacked stage), hide LIVE and the name on the smaller picture while keeping the full accessible name on the tile so top labels never collide with the bottom targets. Stopping the smaller stream leaves single-stream Focus without switching sound; tapping Stop or Sound never swaps the lead. Keep forced-colour borders and pressed outlines on both targets. [Compare smaller-stream controls](index.html#focus-secondary-touch).

**W86 · Option B · Selected 19 December 2026.** On desktop touch, keep a one-tap two-segment layout switcher (`Grid | Focus`) in the voice stage header at every width instead of folding it into a `⋯` Layout menu below 1100 px. From 820 to 1099 px (`compact`), render the two segments icon-only at `44 × 44 px` each inside a `34 px` visual track; from 1100 px (`regular`), show icons and labels with `44 px` tap height. Keep every header button at least `44 × 44 px` inside the `52 px` header, `>= 8 px` apart between tool groups, and at least `8 px` clear of the `138 px` Windows caption reserve (`app-region: no-drag`). Tapping the lead picture in 3:1 Focus does nothing.

Returning to two equal streams must preserve game audio, open Stats and the previous lead on their streams, and must not change what a single surviving stream does: if one of the two streams stops later, the remaining stream stays in Focus rather than dropping into the participant grid. Keep forced-colour borders and active segment outlines. [Compare Focus return controls](index.html#focus-return-touch).

**W87 · Option B · Selected 19 December 2026.** On desktop touch, the left segment of the W86 B stage switcher follows the stream count: show `Grid` with the 2×2 icon (`aria-label="Participant grid"`) when one watched stream can switch to the participant grid, and `Equal` with a two-pane icon (two separate equal rounded rectangles with a clear gap, distinct from Theater’s `panel` sidebar, `aria-label="Equal streams"`) when two or more tiles are on stage. Keep `Focus`, segment position, and size fixed; reserve a `78 px` minimum segment width at 1100+ px so relabelling between `Grid` and `Equal` causes `0 px` header shift, and update the button in place so keyboard focus stays on the segment.

Hide the switcher completely when only one layout exists (`0` streams, or own preview only) so touch never shows a disabled or no-op segment. Leaving Focus ends Theater without restoring it on return. Starting and stopping your own share while watching must keep the surviving watched stream in Focus rather than dropping it into the participant grid. Mouse layout menus reuse the same `Grid` / `Equal` names. [Compare switcher labels](index.html#stage-switcher-label).

**W88 · Option B · Selected 19 December 2026.** When sharing your screen while watching two remote streams (desktop mouse and touch), move your own share preview into your existing `"You"` participant strip tile (`124–184 × 104 px`, LIVE badge, `"Preview paused"` overlay on blur) so the stage never exceeds two watched streams and W81–W87 apply unchanged at full picture size (`566 × 318` Equal, `850 × 478` Focus lead at 1240×800). Tapping or activating the strip self-view opens the Sharing menu (`>= 44 px` rows; Escape closes and returns focus to the self-view). Your own preview cannot lead when two remote streams are watched.

Keep watched streams in watch order with visual and DOM order matching (lead first in Focus). Starting your own share while two watched streams are in Focus keeps Focus and the current lead. When one of the two watched streams stops, return your own preview cleanly to the stage alongside the surviving watched stream. With zero or one watched stream, your own preview remains a stage tile as today. [Compare 3-tile own preview](index.html#three-tile-own-preview).

**W89 · Option C · Selected 19 December 2026.** When your own share preview is a stage tile (alone, Equal, smaller or lead), preserve W85/W86 picture-tap semantics (Equal leads, smaller swaps, alone/lead is a no-op) and apply the fitting rules to both touch and mouse pointers. Move the quality reading to a single `44 × 44 px` button top-right (W78 position, `28 px` face), fitted by W79 and collapsing to status dot + chart icon below `260 px` (W80), with the full reading and limit reason in its accessible name. One tap opens the Sharing menu with a sender-health block at the top (full reading, limit reason in words, target and grant) directly above Change source, Quality, Hide preview and Stop sharing (`>= 44 px` rows; Escape returns focus to the quality button).

Clamp the top-left title so the viewer count never overflows off-tile; hide LIVE, title and viewer count below `96 px` height (`126 × 71`) while keeping the `44 px` quality button. Keep the bottom-left constraint sentence from `510 px` wide (now clear with no bottom-right chip). Use a neutral status dot for non-fault states (`Waiting for viewers`, `Measuring upload…`) and set `pointer-events: none` on native preview iframes so picture taps reach the tile. Keep forced-colour borders on the dot and expanded quality button. [Compare own preview controls](index.html#own-preview-touch).

**W90 · Option B · Selected 19 December 2026.** On desktop (mouse and touch) from `820` to `1099 px`, dock room chat beside the voice stage at a fixed `280 px` (the existing splitter minimum) and re-fit the stage beside it so watching and chatting work together down to the `820 × 560` minimum window with zero occlusion of W69–W89 controls. At `700–819 px` (`narrow`), open room chat as a modal drawer with a scrim, outside-tap dismissal, inert stage controls, and an unread dot on the Chat toggle so the stage reserve and chat panel do not starve each other; from `1100 px` (`regular`) keep the existing `340 px` resizable dock.

Suppress composer auto-focus when opening chat via coarse-pointer tap so the software keyboard never pops up unasked. Pressing Escape closes chat and returns focus to the Chat toggle; playback, game audio, lead, open Stats, drafts, and scroll position survive toggling chat and crossing the `819/820` and `1099/1100` boundaries. Include `.chat-panel` in native Windows video cutout regions when displayed over native playback. [Compare room chat placement](index.html#room-chat-compact).

**W91 · Option C · Selected 19 December 2026.** In the Go live and Change source sheets, pin the header and footer so `Cancel` and footer `Go live` stay visible at `scrollTop = 0` from `820 × 560` to `1240 × 800`. Compact the settings into a `46 px` four-segment Quality row (`720p30`, `1080p60`, `1440p60`, `Custom`) and a single `44 px` row combining the Audio selector, `Show cursor`, and `HDR` with a single-line audio hint, targeting `<= 520 px` total height so default framed (`268 px` Windows picker iframe) and unframed sheets fit inside `820 × 560` with `0 px` scroll and an unobscured `>= 98%` picker frame (falling back to a single body scroll only when Custom or header notices expand).

Key touch sizing on `pointer: coarse` and `body[data-layout="phone"]` (fixing the `600 px` cutoff) so every host target (`Close`, tabs, quality segments, selects, checkbox labels, `Cancel`, `Go live`) is at least `44 px`. On `body[data-chrome="custom"]` below `1052 px` wide, offset the sheet header’s right edge so `Close` stays at least `8 px` clear of the `138 px` Windows caption reserve. Add forced-colour selection borders on source cards, tabs, and quality segments. In-frame native picker targets (`Go live`, tabs) remain a separate Windows app release item. [Compare Go live sheet layouts](index.html#golive-sheet-touch).

During a Windows share, reuse this sheet to change sound independently of the picture. Selecting Another app enables the native window picker. Keep Cancel and Apply in that frame. A trusted press on Apply after a valid selection authorizes the change. Moving focus, picking a window, or closing the sheet cannot change the captured audio. [Compare the two sound sources at 820 × 560](quickfire/alerts.html#app-sound).

**W92 · Option A · Selected 19 December 2026.** On a phone turned sideways while watching a stream in a call (`body[data-layout="phone"][data-call="on"][data-stream-fill="true"]`), keep the filled picture and add one `44 × 44 px` mic toggle (`.glass.ibtn.stream-mic`) as the first button of `.stream-actions` immediately before Volume (hidden when not in a call). Use `#i-mic` at rest and `#i-micoff` with `--on-media-red` over `--media-red-soft` + `--glass-strong` when muted (`>= 9.74:1` contrast, `aria-pressed="true"`, matching dock mute/deafen rules), leaving `>= 221 px` clear of Stop even with two streams at `568 × 320`. Fix the `600 px` cutoff in `streaming.css:178` so landscape decode-warning buttons also stay `>= 44 px` tall. [Compare phone landscape watching](index.html#phone-landscape-watch).

**W93 · Option A · Selected 20 December 2026.** On portrait phones watching two streams, hide the pager arrows and page indicator while Stats or Volume is open. Keep swipe navigation available. When the pager is visible, use a speaker on the dot for the audible stream. [Compare the phone pager](quickfire/mobile-updates.html#W93).

**W94 · Option A · Selected 20 December 2026.** On phones up to 700 CSS px tall while watching a stream in portrait, keep the picture, people strip and call controls in view. Give chat more room with a single composer row containing +, the message field and Send. Put attachments, emoji and GIFs under +. [Compare the 320 × 568 layouts](quickfire/short-phone.html).

**W95 · Option A · Selected 20 December 2026.** In phone search, place 44 px previous and next buttons around the result position. Keep Results available as an icon at 320 px. Replace Back with an × named “Close search”. [Compare Search, Threads, Pinned and updates](quickfire/mobile-updates.html#W95).

**W96 · Option B · Selected 20 December 2026.** Open Threads and Pinned in bottom sheets on phones. Closing a thread opened from the list returns to that list. Offer Undo after unpinning.

**W97 · Option A · Selected 20 December 2026.** In the update dialog, Later and Escape dismiss until the next launch. “Skip this version” persists for that version. Keep a quiet update dot in Settings. Use the same in-app installation flow from the launcher, Settings and the dialog. For host-only releases and versions without a supported verified installer, offer the manual download instead.

**W98 · Option A · Selected 20 December 2026.** Reset all keys and Delete theme take effect immediately. Give each a visible Undo action that restores the prior bindings or the deleted theme and its previous selection.

**W99 · Option A · Selected 20 December 2026.** On phones, keep Keybinds, shortcut hints and the shortcut sheet hidden until the first physical keypress. Typing with the on-screen keyboard should leave these tools hidden.

**W100 · Option A · Selected 20 December 2026.** Keep the expired invite notice and any known inviter and server details on the card. Offer “Use another invite link” and “Sign in to {server}”. A server key mismatch remains a separate blocked state.

**W101 · Option A · Selected 20 December 2026.** Show the host in the sign-in header on every route. When arriving from a verified invite, include the server mark, server name and matching key status. [Compare preferences and account access](quickfire/settings-entry.html).

**W102 · Option A · Selected 20 December 2026.** When a session expires, keep the workspace read-only behind an in-place sign-in dialog. Show the W101 server identity and the current username. Ask for the password only. On successful sign-in to the same account, restore the drafts and reading position. Offer “Use a different account” without carrying drafts into another account. Guests get “Join again with an invite”.

**W103 · Option A · Selected 20 December 2026.** Save each role edit automatically. Save the name on Enter or when the field loses focus. Preserve pending edits through refreshes and save failures. Before granting Administrator to a role or moderation permissions to `@everyone`, ask for confirmation. Cancelling leaves the grant unchanged.

**W104 · Option A · Selected 20 December 2026.** Focus Cancel when an irreversible confirmation opens. Enter on that initial focus cancels. Put the destructive action after Cancel in the tab order and require explicit activation. Keep Enter available for text entry in multiline fields. [Compare sessions, roles and deletion](quickfire/session-roles.html).

**W105 · Option A · Selected 20 December 2026.** Give server owners a separate, initially collapsed “Stream diagnostics” card below the Health chart. Stack transport readings and client reports in rows. Distinguish no recent streams from an active stream with no client reports. Explain that reporting is optional. When the host cannot supply diagnostics, say they are unavailable.

**W106 · Option B · Selected 20 December 2026.** When Close sends Noise to the Windows tray, keep the call connected. On the first such close, explain that Noise is still running and show the actual call and mic state. Keep the tray icon updated for live mic, muted, deafened, sharing and unread states. Preserve the existing exit preference and explicit Quit action.

**W107 · Option B · Selected 20 December 2026.** Replace Windows app downloads on phones with an “Install Noise” page. Offer the browser’s install action when available and show Share → Add to Home Screen instructions on iPhone. Hide unsupported notification controls until Noise can deliver those notifications. Web Push is outside this decision. [Compare Health, Windows and phone installation](quickfire/health-install.html).

**W108 · Option A · Selected 20 December 2026.** On web browser sign-in (`#login`) and in-place re-authentication (`#reauth`) for registered accounts, offer an unchecked `label.auth-remember` checkbox (“Remember this device for 7 days”) immediately after Password and before the primary “Sign in” button. Keep it off by default so shared browsers stay tab-scoped unless explicitly opted in. W120 sets the same seven-day server deadline for both choices. Remember controls whether the browser can restore the session after the tab closes. Omit the checkbox for guest invite sign-in and in the Windows desktop app, where native sign-in storage stays separate. A fresh unchecked sign-in clears the previous remembered browser session. Signing out clears the matching credential and leaves a different account’s remembered session alone.

Use the shared roles in `src/browser/client.css`: a 16 px (`--sp-8`) native checkbox with `--amber` accent, `--action-gap` (8 px) before its `--fg2` (`--fs-6`, weight 500) label, 2 px `--focus` outline on keyboard focus, and a `--tap` (44 px) minimum row height on phones and coarse pointers. Unselected alternatives stay in the library: Option B remembers every registered browser sign-in automatically for 7 days (shorter form, but persists sessions on shared computers without consent), and Option C uses a duration selector (adds choice and height to both `#login` and `#reauth` and extends beyond the 7-day cap). [Compare browser remembering and session lock](index.html#session-remember-lock).

**W109 · Option A · Selected 20 December 2026.** When a session ends and locks a workspace (W102), keep immediate local teardown of microphone capture, voice and screen sharing, and state what ended in both `#session-banner` (`#session-banner-text` inside `.superseded-banner`, `role="alert"`) and `#reauth-note` (`.auth-note`, linked via `aria-describedby`):

- Idle lock: “Your session ended. Saved public messages are read only.” (or “Your 7-day sign-in on this browser ended. Saved public messages are read only.” with matching reauth note when a remembered 7-day browser session expires).
- Voice call ended: “Your session ended and disconnected your voice call. Saved public messages are read only.” Reauth note: “Your voice call was disconnected. Signing in won’t rejoin or turn your microphone back on.” (or “Signing in won’t rejoin the call.” for Listen only).
- Screen share ended: “Your session ended and stopped your screen share. Saved public messages are read only.” Reauth note: “Your screen share was stopped. Signing in won’t restart capture.”
- Both ended: “Your session ended, disconnected your voice call, and stopped your screen share. Saved public messages are read only.” Reauth note: “Your voice call and screen share were stopped. Signing in won’t rejoin or restart capture.”

Keep “Sign in again” (`.chrome-btn.is-active`) beside the banner text, hide `#session-banner` while `#reauth` is open so reading position stays steady, and report after re-signing in that voice and/or screen sharing stay off until restarted. Reuse `--red-soft`, `--red-line`, `--fg`, `--action-gap`, `--panel-pad`, `--tap` on phones and `--caption-reserve` on Windows custom chrome so the banner clears caption buttons and wraps cleanly at 320 px. Unselected alternatives stay in the library: Option B keeps only the generic read-only message (shorter copy, but leaves active callers or broadcasters guessing why audio or video dropped), and Option C stacks a separate call-ended modal before `#reauth` (adds an extra dismissal step before sign-in). [Compare browser remembering and session lock](index.html#session-remember-lock).

**W110 · Option B · Selected 21 December 2026.** Give the workspace one continuous background. Pane edges, the composer and readable overlays use the shared surface roles. No pane restarts the gradient. Keep Dusk and Ocean still. Aurora and Afterglow move together, with animation suspended during video and under reduced motion. Keep solid themes and forced colours usable without a gradient.

**W111 · Option B · Selected 21 December 2026.** Use the theme accent for the Noise mark at the top of the rail. Keep the resting mark free of a tile. Centre its 44 px target in the 52 px header and align the divider with the sidebar on desktop and in the phone drawer. Keep “Direct messages” as the accessible name, with the unread count when present.

**W112 · Option A · Selected 21 December 2026.** The Noise mark opens an inbox in place of the channel list. Keep the current conversation and call controls in place until the user chooses a conversation. On phones use the existing navigation drawer. Keep DMs out of the server channel list. A server name or display name alone never establishes that two accounts are the same person. [Compare the workspace, rail and inbox](quickfire/workspace.html).

**W113 · Option A · Selected 21 December 2026.** Both people agree on one shared server for new direct messages. Show its name before confirmation. Keep earlier messages on each original server and a way to open that history. Never copy history, send to a fallback server, or treat a matching nickname as consent. Opening a conversation does not grant access to a different server.

**W114 · Option A · Selected 21 December 2026.** Create the portable Noise ID locally as part of identity setup. Linking an account is opt-in per server. Show the ID only to the account owner and their DM contacts there. Preview a shortened fingerprint with an action to copy the full ID. Explain that linked servers can correlate accounts. Keep the per-server nickname independent. Require a fresh confirmation if an ID changes.

**W115 · Option A · Selected 21 December 2026.** Offer a passphrase-protected backup file in the local Noise launcher. Restore requires the file and passphrase. Keep passphrases and private keys out of server pages. Make clear that this recovers the ID only. Account access and message history remain on each server. [Compare conversation, identity and recovery choices](quickfire/noise-id.html). [Read the identity design](../noise-id.md).

**W116 · Option A · Selected 21 December 2026.** Default to Clear for notification sounds. Keep Bell and Classic available in Settings → Notifications with explicit previews. Preserve volume, individual cue choices and mute settings. A voice invitation gets one alert. Its DM record must not suppress a real message that follows. Hide stream activity in chat by default and let the reader enable it in Appearance. Those activity records never count towards unread chat.

**W117 · Option A · Selected 21 December 2026.** While browsing the inbox, highlight only the Noise mark on the rail. The chat header identifies the open conversation. Leave server unread badges visible. [Compare active views and play the sound options](quickfire/alerts.html).

**W118 · Option A · Selected 21 December 2026.** On a linked server a DM contact qualifies only after both people have sent each other an ordinary message on that server. Opening a DM, receiving a one-way message or sending a voice invitation does not qualify. Apply the same rule to the profile, the contact’s ID and the DM linking controls. [Compare contact visibility](quickfire/noise-id.html#W118).

**W119 · Automatic previews · Selected 21 December 2026.** Keep linked images, GIFs and video thumbnails automatic by default. In Appearance, turning off External previews leaves the links readable and stops loading these previews in chat, threads, title thumbnails and the Seen GIF list. The setting is local to this server and browser profile. Explain that external sites can see the viewer’s IP address. Leave uploaded Noise attachments inline. [Compare the alternatives](quickfire/external-previews.html#W119).

**W120 · Option A · Selected 21 December 2026.** A new password sign-in expires on the server seven days after sign-in, even when the browser tab stays open with Remember off. Activity never restarts the clock. An unchecked browser sign-in stays in that tab. A remembered browser or a Windows client can restore its protected credential until the same deadline. Guest invitations and existing sessions without a deadline keep their previous behavior. [Compare the three time limits](quickfire/sign-in-duration.html#W120).

### 2.1 · Settings and device profiles

W121–W144 are the selected designs for 2.1. The [interactive examples](quickfire/foundations.html) simulate these choices with synthetic data. Track implementation and product verification in the [2.1 checklist](../../ROADMAP.md#21-implementation-checklist).

**W121 · Option B · Selected 21 December 2026.** Put routine explanations behind an information button beside the setting. Keep permissions, warnings, failures and recovery steps visible. Apply the same rule across settings. Make the button usable by keyboard and touch, name the setting in its accessible label and expose the expanded state. [Compare help text](quickfire/foundations.html#W121).

**W122 · Option B · Selected 21 December 2026.** Pair the waveform and play icons with “Test” for Microphone and Output respectively. Keep the two actions distinguishable by accessible name. Retain V12 alignment and stable sizing through state changes. The 2.1 desktop trial fits 256 px selectors and 80 px actions with the same 8 px gap. Allow wider actions or stacking for translations. Keep V13’s additional output chooser separate. [Compare test controls](quickfire/foundations.html#W122).

**W123 · Option C · Selected 21 December 2026.** Restore a saved headset setup on reconnect only after explicit opt-in for that headset. Identify what changed and offer Undo to return to the preceding setup. Never start capture, unmute or override Listen only through restore or Undo. W127 covers a lost active mic. [Compare reconnect behaviour](quickfire/foundations.html#W123).

**W124 · Option A · Selected 21 December 2026.** Place “Restore on reconnect” beside Output for the selected headset. Start off for each new headset. Identify the headset next to the switch and in its accessible name. Keep the V12 test and V13 chooser available independently. [Compare opt-in controls](quickfire/foundations.html#W124).

**W125 · Option B · Selected 21 December 2026.** Save the input, output and mic processing preferences such as noise suppression and echo cancellation locally per headset. Keep listening levels shared. W123 applies to both restore and Undo. A saved input is a preference and never authorizes capture. [Compare saved settings](quickfire/foundations.html#W125).

**W126 · Option B · Selected 21 December 2026.** When a headset disconnects during a call and Noise controls playback, stay connected and pause sound. Offer the last speakers by name in one tap if still available. Keep “Choose output” available when supported. Never send audio to speakers automatically. Where the operating system controls routing, describe the actual state and direct the user to its output picker. [Compare output recovery](quickfire/foundations.html#W126).

**W127 · Option B · Selected 21 December 2026.** If the active desktop mic disconnects, enter Listen only. Replace automatic fallback, including previous opt-ins, with “Turn on [device name]” beside “Choose input”. Offer the shortcut only when the default mic is identifiable and available. Recheck that exact device on activation and respect permissions. If it changed, keep the mic off and refresh the choices. Selecting an input alone never starts capture. Retain V33 on phones. [Compare mic recovery](quickfire/foundations.html#W127).

**W128 · Option B · Selected 21 December 2026.** When only an opted-in headset’s output returns, restore playback immediately, show the missing mic and offer Undo and “Choose input”. Keep the mic off even if it reconnects later. Preserve the saved input and processing while absent. Undo returns to the previous output or paused state. If that output disappeared, use W126. [Compare partial reconnects](quickfire/foundations.html#W128).

**W129 · Option A · Selected 21 December 2026.** Save deliberate mic processing changes to the active headset’s local setup automatically, including during calls. Name the affected headset and offer Undo to restore both the active and saved value. Keep recovery, device loss and automatic fallback changes out of the saved setup. Only report success after saving. [Compare setup updates](quickfire/foundations.html#W129).

**W130 · Option B · Selected 21 December 2026.** If another headset with restore enabled reconnects while listening on a working opted-in headset, keep the current route. Offer a one-tap switch naming the returning headset. Dismissing the offer keeps the current setup. This takes precedence over automatic playback restore in W123 and W128. [Compare two headsets](quickfire/foundations.html#W130).

**W131 · Option B · Selected 21 December 2026.** If a newly selected device matches a saved headset by name alone, ask whether it is the same headset before moving the local setup and its restore preference. Keeping them separate leaves the original intact and starts the new device with restore off. Never infer identity from a name or start capture when linking. [Compare uncertain matches](quickfire/foundations.html#W131).

**W132 · Option B · Selected 21 December 2026.** In Voice &amp; audio, keep disconnected headsets in a collapsed Saved setups section. Expand it in place with Manage. Identify each device by name, offer Forget with Undo, and leave the current audio route alone. Keep W124’s active headset switch beside Output. [Compare saved setups](quickfire/foundations.html#W132).

**W133 · Option B · Selected 21 December 2026.** Show the current output name under the room heading in the join prompt, above both voice modes. Update it after a device check. When the destination is unknown, describe system routing without guessing a device name. Keep the mic disclosure and room memory controls separate. [Compare output placement](quickfire/foundations.html#W133).

**W134 · Option B · Selected 21 December 2026.** Inside Check devices, give Microphone and Output separate selectors beside their W122 Test buttons where selection is supported. Show the actual route and any necessary system instructions otherwise. Selecting a device never starts a test or joins a call. Done or Escape stops tests and restores the V05 prompt with the chosen devices, pending room choices and focus intact. [Compare device checks](quickfire/foundations.html#W134).

**W135 · Option C · Selected 21 December 2026.** On desktop, if an explicit join would skip confirmation under V04 but the saved mic is missing, pause before joining. Offer “Join with [device name]” for the known default mic, “Listen only” and Cancel. Follow W127’s device and permission checks. If no named replacement is available, offer input selection when possible. Never silently substitute another mic. Preserve room-switch confirmation and the saved room mode. [Compare missing microphones](quickfire/foundations.html#W135).

**W136 · Option B · Selected 21 December 2026.** Changes in Check devices apply to this call only unless the user ticks “Use as my defaults”. Start unchecked and save the selected devices locally only after a successful join. Cancel and failed joins leave defaults alone. Keep this choice separate from remembering the room mode, W124 reconnect opt-in and W129 processing changes. [Compare device defaults](quickfire/foundations.html#W136).

**W137 · Option B · Selected 21 December 2026.** When a newly selected output has a known matching mic, keep the preselected input and offer one tap to select the matching mic by name. Respect an explicit input choice. Omit the suggestion when the match is uncertain or already selected. Never start a test or capture through device selection. [Compare paired devices](quickfire/foundations.html#W137).

**W138 · Option B · Selected 21 December 2026.** When an existing room can hear the user during Check devices, name the room and offer “Mute &amp; test”. Explain that the call stays muted afterwards. Ensure transmission has stopped before starting the private test. If muting fails, show the error and keep the test stopped. Ending the test, leaving the tester or a test failure never unmutes the call. Keep V05 room choices and the existing call intact until the user confirms a transfer. [Compare testing while live](quickfire/foundations.html#W138).

**W139 · Option B · Selected 21 December 2026.** In the Go live quality row, show Data saver above 720p30, Balanced above 1080p60 and High above 1440p60. Keep Custom, the existing targets, adaptive behaviour and selected preset unchanged. Include both lines in the accessible name. Retain the W91 dimensions and pinned actions. [Compare quality labels](quickfire/foundations.html#W139).

**W140 · Option A · Selected 21 December 2026.** When All PC audio is selected in the Windows app, keep the visible warning that viewers hear all apps and notifications except Noise. Keep the existing Go live button and audience notice. No extra confirmation checkbox. Never expand app audio to all PC audio automatically. [Compare audio disclosure](quickfire/foundations.html#W140).

**W141 · Option B · Selected 21 December 2026.** Add a separate, labelled “Mute stream audio” action directly below Audio in Sharing. Use the same 44 px minimum target as other W89 rows. One activation mutes outgoing stream sound while the picture, local listening and call microphone continue unchanged. Keep Audio available for source selection. A deliberate mute survives a game switch. Distinguish it from a source interruption. [Compare stream mute controls](quickfire/foundations.html#W141).

**W142 · Option C · Selected 21 December 2026.** If the Windows app follows a muted launcher's picture into a game, keep shared app audio muted and show a temporary notice naming the game. “Share game audio” starts only that game's sound in one tap. Dismissing or missing the notice leaves sound off and Audio available in Sharing. Retire the action if the source changes or the share ends. Recheck the target before sharing. Leave separately selected audio sources alone. [Compare game handoffs](quickfire/foundations.html#W142).

**W143 · Option C · Selected 21 December 2026.** After muting All PC audio while still sharing the same game on Windows, offer “Share [game] audio only” and “Resume all PC audio” separately in Sharing. Show the W140 warning next to the all-PC action. Offer game-only sound only when the current game can be identified and captured. Never substitute all PC audio if game capture fails. [Compare resume controls](quickfire/foundations.html#W143).

**W144 · Option B · Selected 21 December 2026.** When a browser source change omits requested audio, keep the picture running and show “Sharing video only” with the reason, Change source and Dismiss. Keep the notice until dismissed, the source changes or the share ends. Cancelling the picker leaves the original warning in place. Recheck the replacement source and report any new failure. Never warn for a deliberate mute or Off. [Compare missing sound notices](quickfire/foundations.html#W144).

### 2.2 · Voice and personal mixer

All 18 design choices are settled. Compare [mic cleanup and mixer access](quickfire/voice.html), [playback levels](quickfire/voice.html#W148), [mixer controls](quickfire/voice.html#W151), [private mic tests](quickfire/voice.html#W154), [mic recovery](quickfire/voice.html#W157) and [saving levels, muted sounds and peak feedback](quickfire/voice.html#W160) in Windows and phone layouts. The examples use synthetic data and do not capture or play audio.

**W145 · Option A · Selected 22 December 2026.** Group noise suppression, echo cancellation and automatic gain control in Voice & audio. Keep each independently adjustable. Preserve existing settings and saved headset setups.

**W146 · Option B · Selected 22 December 2026.** Let the user record one five-second mic test explicitly and replay the same take with and without processing. Match playback loudness and require Play. Keep the sample in memory on this device, discard it on close and never send it to the call or server. Follow W138 when already speaking and stay muted afterward. Only label a signal original if the capture path supplies unprocessed audio.

**W147 · Option A · Selected 22 December 2026.** Open the personal mixer from Output via the desktop headphone arrow or the phone gear. Keep volume available even when the browser controls output selection. Only local listening levels change. The stream’s game sound is one source. Keep outgoing audio and Windows volume changes for other apps separate.

**W148 · Option A · Selected 22 December 2026.** Keep default stream volume in Settings. Output names and adjusts only the stream you hear, in sync with its on-picture control. Use the default when the streamer has no saved level. When no stream is audible, show “No stream audio” and keep the default in Settings.

**W149 · Option A · Selected 22 December 2026.** Expand People inline below the overall Voice slider. Keep Voice visible and scroll long lists inside Output. Individual levels use the same 0–200% values as profiles and context menus, applied relative to Voice at 0–100%. Changing a person’s voice leaves their stream volume alone.

**W150 · Option B · Selected 22 December 2026.** When speech temporarily lowers stream audio, leave the slider and its reading at the saved level. Show the effective level beneath it, for example “Playing at 48%” for an 80% level lowered by 40%. Reserve that line when lowering is enabled so the controls stay still. Keep this feedback separate from the Windows option to lower other apps.

**W151 · Option C · Selected 22 December 2026.** In the mixer, sort People alphabetically by display name. Add search at eight or more adjustable people. Mark speakers in place. Keep the existing room roster order outside the mixer.

**W152 · Option A · Selected 22 December 2026.** When the audible streamer has a saved level, show “Use default · 60%” beside the stream using the actual current default. Keep the action even if the two values happen to match. One tap removes the override, updates playback and both sliders, and follows future changes to the default. Return focus to the slider if the button had focus.

**W153 · Option B · Selected 22 December 2026.** Show the current choice beside “Lower stream audio” in Output. Expand it to choose Off, A little (40% reduction) or A lot (75% reduction). Use the same setting as Voice & audio and fold the choices away after selection. W150 shows the temporary playback level during speech in a call.

**W154 · Option A · Selected 22 December 2026.** Start with the live mic meter. Only “Record 5 seconds” starts the private recording. Explain that it stays on this device and is discarded on close. Follow W138 and W146 for an active call, including on failure or cancellation.

**W155 · Option A · Selected 22 December 2026.** If the device or browser has already applied processing, state which effects are common to both versions when known. Compare “Without Strong” and “With Strong” on the same take only if Noise can actually run and isolate Strong. Otherwise keep the live meter only. Never describe a processed signal as original.

**W156 · Option B · Selected 22 December 2026.** Require Play. Let the listener switch between time-aligned, loudness-matched versions of the same take at the current playback position. Keep the selected version visible and accessible. Switching while stopped never starts playback.

**W157 · Option A · Selected 22 December 2026.** Keep a completed, very quiet five-second take available. Warn that the recording is quiet and give Play and Record again equal visual weight. Keep the warning visible during playback. Never play, discard or restart a quiet take solely on the strength of the meter reading.

**W158 · Option B · Selected 22 December 2026.** When the live meter stays loud, offer “Adjust level” next to the warning. Open a Microphone volume slider beside the test. Keep the meter visible while adjusting, with the existing 0–200% range and 5% steps. Preview the level privately until W160’s explicit save. A high level alone does not establish that the microphone is distorting.

**W159 · Option B · Selected 22 December 2026.** If the test mic disconnects during recording, discard the partial take and keep the call muted. Offer “Test with [named default mic]” and Choose input. Apply W127’s exact-device recheck and hide the shortcut if the mic cannot be identified. The shortcut starts only the private meter. Selecting a mic alone never starts capture. W154 still requires Record and W136 protects the saved defaults.

**W160 · Option B · Selected 22 December 2026.** Changes inside the private test affect only its preview. Show the saved volume alongside “Use this level”. Only that action applies the preview to calls and saves the shared microphone volume on this device. Closing without applying leaves the previous level intact. Keep this separate from W129’s headset processing preferences and W136’s device defaults. Applying never unmutes a call.

**W161 · Option B · Selected 22 December 2026.** When notification sounds are disabled, keep Notifications in Output. Show Off, the saved percentage and “Turn on”. One tap enables the existing local notification sounds setting at its saved level, including 0%. Keep Output and Settings in sync. Preserve individual cue preferences, channel mutes, desktop notifications, voice and soundboard levels.

**W162 · Option B · Selected 22 December 2026.** Briefly show “Loud peak reduced” beneath the test meter only when the mic processor reports actual peak reduction. Keep the meter and saved level steady. Coalesce repeated events. Omit the status where reduction cannot be confirmed. Neither a high meter reading nor a playback limiter qualifies. Keep W158’s sustained high-level warning available.

Apply W126 to private playback when the output disconnects. Pause where Noise controls routing. Never switch to speakers automatically. Keep the completed take in memory until close, and require Play to resume. Explain system-controlled routing where applicable.

Check devices, Settings and the in-call controls share one private test. Mute before capture and stay muted on every exit, including a pending move to another room. Verify from a second client during metering, recording and playback. Changing the output pauses playback and keeps the take. Changing the test input discards it.

Check the capture path before labelling a comparison. Ask the browser to disable its own suppression for the test. Some browsers keep the live call’s processing on a second track from the same microphone. If suppression stays on, use the W155 meter fallback. Do not stack Strong on top of it. Describe requested but unconfirmed effects separately from confirmed ones.

### Noise 2.3 · Mac menu bar

[Compare the Mac call controls](quickfire/mac.html).

**W163 · Option E · Selected 23 December 2026.** Keep the Noise mark in the Mac menu bar. During a call show a hollow badge for an open but quiet mic and green while speaking. Use red with a slash for muted and orange with two bars for deafened. Deafen takes precedence over mute and both override speaking. Show the state in words in the menu and accessible label. Outside a call use the plain mark.

**W164 · Option A · Selected 23 December 2026.** Clicking the Noise menu bar item during a call opens a native Mac menu with labelled actions. Name the room and current mic state in text. Keep Mute or Unmute, Deafen or Undeafen, Audio devices, Sharing, Leave call and Open Noise reachable by keyboard. Respect the existing microphone and mute guards.

**W165 · Option A · Selected 23 December 2026.** Closing the Mac window keeps the call connected and leaves the microphone as it was. On the first close during a call, say the call continues and show the actual mic state. Mention any ongoing screen share. Closing never starts capture. Quit Noise disconnects and ends capture.

**W166 · Option B · Selected 23 December 2026.** While sharing on Mac, put Stop sharing immediately below the Sharing submenu in the menu bar. Keep Leave call in a separate group. Stop sharing ends the picture and stream audio without changing the call or microphone.

**W167 · Option B · Selected 23 December 2026.** When assigning the Mac mute and unmute shortcut, let the user choose Noise only or Any app during calls. Never enable background use without that choice. Respect the existing mic guards in both cases.

### Noise 2.3 · Mac screen sharing

[Compare Mac sharing choices](quickfire/mac.html#W168).

**W168 · Option A · Selected 23 December 2026.** Open the macOS picker immediately when starting a share. Return to Noise to review the source, audience, audio and quality. Send no picture or stream audio to viewers until the user chooses Go live. Cancelling leaves the call alone.

**W169 · Option B · Selected 23 December 2026.** On the first window share for each app, ask whether to include that app’s audio. Remember the choice for that app on this Mac. Show the choice and explain that sound can include other windows and tabs of the same app before every share. Let the user change it. Never silently broaden capture to other apps. Keep the call microphone separate.

**W170 · Option B · Selected 23 December 2026.** Minimising a shared Mac window pauses the picture and stream audio. Keep viewers connected without showing the last frame. Restoring the window alone never resumes the share. Require Resume on the same restored window and preserve any stream mute. Leave the call and microphone unchanged.

**W171 · Option B · Selected 23 December 2026.** While a Mac window share is paused, show viewers the sharer’s avatar, display name and a paused message in place of the picture. Keep Stop watching available. Keep the last frame, window title and app name out of the placeholder. [Compare viewer states](quickfire/mac.html#W171).

**W172 · Option B · Selected 23 December 2026.** After the same window is restored, offer Resume with the source name in the main Noise menu in the Mac menu bar, above Sharing. Keep W164’s call controls, W166’s Stop sharing and the controls inside Noise. Verify the source is still available when Resume is chosen.

**W173 · Option A · Selected 23 December 2026.** Closing the shared window ends the stream immediately for everyone. Stop picture and stream audio, leave the call and microphone unchanged, and never pick a replacement automatically. A new share starts at W168. Minimising an existing window still follows W170.

### Noise 2.3 · Mac notifications

[Compare Mac notification options](quickfire/mac.html#W174). Keep W116’s one-alert rule and existing notification and mute preferences.

**W174 · Option A · Selected 23 December 2026.** Offer desktop notifications once after the first successful sign-in on this Mac, as on Windows. Request macOS permission only after the user chooses Enable. Keep Not now available and allow changes in Settings.

**W175 · Option B · Selected 23 December 2026.** When the user is not sharing, default Mac DM notifications to the sender and server without message text. Respect any stricter macOS preview settings.

**W176 · Option A · Selected 23 December 2026.** While Noise shares a whole screen on Mac, suppress Noise’s DM and voice invite banners. Keep unread messages and invitations accessible in Noise. Preserve the user’s sound preferences. This decision covers Noise’s own banners only.

### Noise 2.3 · Getting and updating the Mac app

[Compare desktop downloads and updates](quickfire/mac.html#W177). Keep W97’s Later, Escape and Skip this version behaviour, Settings dot and shared installation flow.

**W177 · Option B · Selected 23 December 2026.** In a browser on Mac, offer the Apple Silicon app once when the user first opens Go live. Keep sharing in the browser available without installing anything. Keep the download in Settings.

**W178 · Option B · Selected 23 December 2026.** If the Mac app discovers an update during a call or share, wait until both have ended. Show a quiet reminder with Review that opens the usual dialog. Keep the conversation and keyboard focus intact.

**W179 · Option A · Selected 23 December 2026.** Offer “Update and restart” as the only installation action for a verified Mac update. Neither closing the window nor quitting queues an update. Recheck that calls and shares have ended before restarting.

### Noise 2.3 · Mac audio devices

[Compare Mac audio controls](quickfire/mac.html#W180).

**W180 · Option A · Selected 23 December 2026.** In the Mac menu bar, Audio devices opens one list with separate Microphone and Output groups. Mark the current device in each group and keep Voice & audio available.

**W181 · Option A · Selected 23 December 2026.** When a working microphone is already live, offer “Switch live to [mic name]”. This explicit command switches immediately without another confirmation. Recheck the live state, target and permissions at activation. Never start or resume capture through an ordinary selection, a stale command, a reconnect or a lost-mic fallback. Preserve mute, deafen, moderator restrictions, push-to-talk and Listen only.

**W182 · Option A · Selected 23 December 2026.** In Check devices, when using a Bluetooth headset’s microphone may reduce playback quality, explain it directly under Microphone. Let the user choose a different input from the existing list. Keep the output unchanged. No additional prompt or automatic switch.

### Noise 2.3 · Mac sign-in

[Compare sign-in and recovery](quickfire/mac.html#W183). Keep the W101 host identity, W102 account boundaries and W120 server deadline.

**W183 · Option A · Selected 23 December 2026.** Automatically remember a registered account on Mac as on Windows. Store the session credential in Keychain, never the password. Restore only for the matching server and account until the original seven-day deadline. Signing out clears that account’s credential. Keep the browser opt-in and guest rules unchanged.

**W184 · Option A · Selected 23 December 2026.** When Keychain is temporarily unreadable, show the password field first. Put Retry Keychain and Use a different account under More options. A password sign-in during this outage lasts for this launch at most. Keep the unreadable entry untouched and never fall back to unprotected storage.

**W185 · Option A · Selected 23 December 2026.** If the session on another Mac server expires with no active call or share there, show a lock on that server icon and include the sign-in requirement in its accessible name. Keep the current server and focus unchanged. Selecting the locked server opens sign-in. W109 still applies if expiry stops capture.

### Noise 2.3 · Mac share sources and audio

[Compare screen audio and source changes](quickfire/mac.html#W186). Keep the call microphone independent of outgoing stream audio.

**W186 · Option C · Selected 23 December 2026.** Start each whole-screen share with audio Off. Offer One app and All Mac audio where supported. Explain that one app can include all its windows and tabs. Warn visibly that All Mac audio includes other apps and notification sounds. Exclude Noise itself and withhold the all-audio choice if that exclusion cannot be guaranteed. Never broaden capture on failure. W169’s saved per-app choice applies to window shares only.

**W187 · Option B · Selected 23 December 2026.** When changing from one live Mac window to another, pause picture and stream audio before opening the picker. Use W171’s viewer placeholder. Review the new source and audio before sending either. Preserve a deliberate mute. Cancelling leaves viewers connected and the original share paused until explicit Resume on the same available window. W173 still ends the stream if the original window closes before the switch.

**W188 · Option A · Selected 23 December 2026.** If the user presses Go live and the picture is ready but requested audio fails to start, start video immediately. Keep a Sharing video only warning with the reason, Change audio and Dismiss until dismissed, audio is restored, the source changes or sharing ends. Cancelling the audio picker keeps the warning. Silence, Off and deliberate mute never trigger it. Do not retry with a different source. Keep the saved per-app audio preference unchanged.

### Noise 2.3 · Mac sharing recovery

[Compare permissions, game audio and encoder changes](quickfire/mac.html#W189).

**W189 · Option B · Selected 23 December 2026.** If the user went to System Settings for screen recording access, recheck access when they return to the pending share. Show Choose source when ready. Keep recovery instructions visible if still blocked. Don’t automatically reopen the picker or resume a cancelled request. W168’s source review and Go live action still apply.

**W190 · Option B · Selected 23 December 2026.** During a whole-screen share with audio from one app, keep the picture live if that app quits. Stop its sound and show the video-only notice with Change audio. When the same app is verified again, offer Share [app] audio in one tap, with the reminder about other windows. Never restart audio automatically. Recheck the app and current share at activation. Retire the offer on dismissal, deliberate mute, source change or end of sharing. Never fall back to all Mac audio. Closing a shared window still follows W173.

**W191 · Option B · Selected 23 December 2026.** If hardware encoding gives way to software during a Mac stream and quality holds steady, show the change and possible higher CPU use beside quality in Sharing. Keep W89’s sender health information and the selected preset. No separate alert. Show the actual current encoder and remove the notice when hardware encoding returns.

### Noise 2.3 · Mac lock and sleep

[Compare locking and waking the Mac](quickfire/mac.html#W192). These choices apply to a valid session. If the session ends, W109 stops the call and share and sign-in never restarts either.

**W192 · Option A · Selected 23 December 2026.** Locking an awake Mac leaves an active call’s microphone and listening state unchanged. A live mic can still transmit while locked. Preserve mute, deafen and Listen only through unlock. Device loss and permission changes still apply. Unlocking alone never opens a mic.

**W193 · Option B · Selected 23 December 2026.** At lock, stop sending the shared picture and stream audio immediately, including for whole-screen shares. Keep viewers connected with the W171 paused view. Never show the lock screen or the last frame. No lock timer. After unlock, offer Resume for the same verified source in the W172 menu and in Noise. Require explicit Resume, preserve any stream mute and keep Stop sharing available. Closing the source window still ends the stream under W173. W192 governs call audio independently.

**W194 · Option B · Selected 23 December 2026.** After unlock, if sleep ended a call, offer Dismiss and one-click Rejoin muted for the named room with the current output shown. Recheck the account, room, access and output before rejoining. Respect device-loss safeguards. Dismiss leaves the user disconnected. Never reconnect automatically, open the mic or restart a share. A surviving call needs no rejoin offer.

### Reading and sending decisions

**R01 · Option C · Selected 17 December 2026.** In desktop channel chat, leave 4 px between consecutive messages in a group. Before the next group, leave 16 px in Compact, 22 px at default density and 28 px in Comfy. Measure between the last line box of one plain message and the next line box or author heading. Keep adjacent backgrounds continuous within each group.

Keep the existing seven-minute grouping rule, author and timestamp labels, avatar column and type settings. Preserve day divider spacing. R08 governs NEW in channel chat. Check focus, hover actions, replies, media and the reader’s scroll position. Review touch phones, threads and voice chat separately.

**R02 · Option C · Selected 17 December 2026.** In phone channel chat, keep consecutive plain messages from the same person 4 px apart. Use the R01 spacing between groups. Tapping a follow-up reveals its own message menu button. Highlight the selected message so the action target is clear. Leave the text and the reader’s scroll position in place.

Reserve room for the 44 × 44 px button even when it is hidden. In the trial, this takes 40 px from longer lines. Keep visible tap areas separate and clear of links, media and reactions. Preserve long press, keyboard access and focus return. Verify the last message above the composer, selection during scrolling and screen reader access on iOS and Android. Review menu visibility on opening messages separately.

**R03 · Option C · Selected 17 December 2026.** On phones, hide the ⋯ button at rest on every channel message, including the first message from a speaker. Tapping plain message text selects that message and reveals its own 44 × 44 px button. Only one message shows a button at a time. Keep the text, other messages and scroll position steady.

Keyboard focus must also reveal the action. Keep Shift+F10, long press and accessible message actions available. Escape from the menu returns focus to the selected message or its button. Check the first line directly below the author, where the profile target captured message taps in the trial.

**R04 · Option C · Selected 17 December 2026.** In phone channel chat, tapping an avatar opens the author’s profile. Tapping the name or plain text selects the message. Include “View [name]’s profile” in the message menu on both openings and follow-ups. Resolve the author from the message even if the opening is offscreen. Omit the action when the profile is unavailable.

Keep the avatar’s 44 × 44 px target clear of the text column. Give plain text a direct tap handler and preserve links, media, reactions and text selection. Check the first line below each name and the longest menu on a small phone. When the profile closes, restore focus to the originating message or menu button without moving the feed.

**R05 · Option C · Selected 17 December 2026.** On phones, shade the selected message and give its ⋯ control a small neutral button face. The trial uses an 8% foreground tint and a 32 × 24 px face in a 44 × 44 px tap area. Centre the dots on the selected line, including a short follow-up immediately above the composer. Leave the text and adjacent rows in place.

Layer the tint separately from the mention stripe, jump highlight and keyboard focus outline. Keep the selection visible while the jump highlight fades. Check one-line and wrapped messages, keyboard focus, forced colours and each theme. Keep the dots legible against the button surface.

Check the entire hit area when the message is partially visible. In landscape with an unread banner, keep the button inside the visible feed so the tap cannot activate Mark read. Returning from the menu should preserve the reading position.

**R06 · Option B · Selected 17 December 2026.** In phone channel chat, open message actions in a bottom sheet. Keep the author's name and a single line of message preview visible above the actions as they scroll. Use the same spoiler-safe text as Copy text and a short description for media-only messages. Keep the selected message shaded behind the sheet.

Provide a Close button, respect safe areas and keep taps on the dimmed background from reaching chat. Return focus to the message or its ⋯ button without moving the feed unless another action takes focus. Check landscape, the keyboard, long menus and return from the profile. Desktop menus stay anchored to their trigger.

**R07 · Option B · Selected 17 December 2026.** In the phone message sheet, put React, Reply and Thread in one equal-width row below the R06 preview. Stack each icon above its label. Use the shared 8 px action gap and at least a 44 × 44 px tap area. Keep the remaining actions in a labelled list with Delete separated at the end.

Omit unavailable actions. Use two equal cells when two shortcuts remain and return to a plain list for one or none. Preserve the full accessible action names and distinguish starting a thread from opening one. Check enlarged text, keyboard navigation within and beyond the row, the emoji picker and focus return. Verify that dismissing the sheet near the bottom of the feed keeps the exact reading position.

**R08 · Option C · Selected 17 December 2026.** Place NEW closer to the first unread message in desktop and phone channel chat. Leave 8 px between the badge and the first unread row, counting the group margin only once. Above the badge allow 12 px in Compact, 16 px at default density and 22 px in Comfy. When a date immediately precedes NEW, leave 12 px between the two divider boxes.

Start a fresh group with the author's avatar, name and time even if the same person wrote the last read message. Align the line and badge with the feed gutters. On desktop place the first unread row's toolbar above the row, leaving 8 px between its right edge and NEW. Check both hover and keyboard focus at the minimum chat width, plus unread mentions, opening and dismissing the divider. Keep the existing read position and announcement behaviour.

**R09 · Option A · Selected 17 December 2026.** In desktop and phone channel chat, place a one-line preview above the reply author's name. Draw an elbow from the centre of their avatar column to the preview. Align the preview's leading edge with the author and message text. Keep the name and answer together. Use a subtle tint on hover, focus and press, with a visible keyboard outline.

Use a 24 px minimum desktop target and a 44 px minimum phone target. Reserve the phone menu space once. Limit the quoted name to 40% of the preview and truncate long text visually while preserving the accessible label. Keep the jump action available when the original might still be retrievable from the host. Check that the quote, message actions and R08 badge remain independently visible and reachable.

**R10 · Option A · Selected 17 December 2026.** In narrow desktop channel chat, show only More beside a quoted reply on hover or keyboard focus. Keep it in the end gutter, vertically centred on the preview with at least 8 px of clearance. Keep the quote steady and clickable. Reply and React take an extra click through More. Preserve right-click and Shift+F10.

Use the available message text width so short and long quotes in the same pane have the same controls. The trial restores the full toolbar at 480 CSS px of text width and reserves its space before hover. Keep R08 placement for the first unread reply and the phone interaction from R03. Check both sides of the cutoff, skip hidden buttons with the arrow keys and restore focus on Escape.

**R11 · Option C · Selected 17 December 2026.** In desktop and phone channel chat, show “Replying to” and the author on the first line above the draft. Put the original message excerpt on its own line directly below, aligned with the start of “Replying to”. Truncate each line independently. Keep the full author and spoiler-safe preview available to assistive technology. Use a short description for media and unavailable originals.

Keep Cancel beside both lines with at least a 24 px desktop or 44 px phone target. The trial uses 46 px of height on desktop and 50 px on phone. Grow upward so the draft and Send stay in place. Check that Cancel and Escape preserve the unsent draft and return focus to it. Verify with attachments, a wrapped draft, large text and the phone keyboard open.

**R12 · Option C · Selected 17 December 2026.** In channel chat, stack staged attachments in compact full-width rows between the R11 reply preview and the draft. Align thumbnails, file names and sizes, with Remove in a consistent trailing column. Show a count for multiple files and the visible range when the list scrolls. Keep each full file name available to assistive technology and name each Remove button for its file.

Show two ordinary rows before vertical scrolling, or one when the visible phone viewport is short. The trial uses a 420 px height threshold. Allow extra height for video controls. Keep the draft and Send in place, preserve the reply and restore focus after removal. Check single files, long names, the maximum file count, compression states and the keyboard. Use at least 24 px desktop and 44 px phone targets for Remove and Compress.

**R13 · Option B · Selected 17 December 2026.** In desktop and phone channel chat, explain a failed send beneath the affected message, then show the available actions as labelled buttons on a separate row. Align the row with the message text. Use the shared 8 px action gap, 28 px desktop buttons and at least 44 px phone targets. Wrap whole buttons when needed. Keep the reason, actions and attachment together.

Put the safe recovery action first and Discard last. Offer Retry only when applicable. When the text can be sent without failed attachments, label that action “Send text only”. Ask before removing attachments and sending the text or discarding a message. Explain what will be lost, focus Cancel first and restore focus on Escape. Verify file-only failures, loss of access, review after sign-in and offline messages waiting to send. Keep the cross-channel Unsent notice independent.

**R14 · Option C · Selected 17 December 2026.** Show a compact Unsent count at the trailing edge of the typing row when any message needing attention or its recovery actions are out of view. Include messages in other channels and closed threads. Hide the count when all affected messages and actions are fully visible. Exclude pending sends that will retry automatically. Keep Unsent available in the server menu while any item needs attention.

Align the count with the right edge of the main composer and centre it vertically with the typing indicator. Preserve the row height while scrolling. Keep the button available while focused or while its dialog is open. Return focus to the draft if the last item clears. Verify partially hidden actions, changing channels, lost access, long typing names, draft retention and the phone keyboard.

**R15 · Option C · Selected 17 December 2026.** On desktop and phone, let people retry or send an individual message directly from Unsent. Show its destination, thread or reply context, time, content, attachments and reason before the actions. Keep spoilers hidden until revealed. Preserve the open conversation, reading position, reply target, draft and staged files.

Use the R13 labels, order and confirmations. Offer Retry for recoverable failures and an explicit Send for review after sign-in. Omit delivery actions when access was lost or the destination was deleted. Keep Copy text when there is text. Prevent duplicate attempts, show progress and report failures on the affected item. After success, move focus to the next item or return to the draft when the list empties. Check offline and locked states, concurrent changes in other tabs and cancellation. File recovery is a separate decision.

**R16 · Option A · Selected 17 December 2026.** In Unsent, show each attachment’s name and size with Save aligned in a trailing column. Use the same row structure as R12. Show the first three files and expand the rest in place with a labelled count. Keep the extension visible on long names and include the full file name in the accessible name of Save. Flag oversized files individually only when the size limit is known.

Offer a local copy while the signed-in user can access their outbox, including offline, after losing channel access or when a thread is deleted. Keep a locked profile private. Saving must leave the item, chat draft and reading position intact. Restore focus after cancellation and avoid claiming completion without confirmation from the platform. Verify saved bytes and names on Windows, web and phone. [Try the file recovery examples](index.html#file-example).

**R17 · Option A · Selected 17 December 2026.** Open a separate confirmation over Unsent for Discard and Send text only. Name the action, explain what will be removed and show the destination, message and attachment count. Keep the R16 file rows and Save available. For long lists, scroll the content while keeping Cancel and the final action visible. Align the trailing edge of Save with the final action and keep an 8 px gap between buttons.

Focus Cancel first. Escape dismisses only the confirmation and returns focus to the original action without moving the list. Guard against repeated taps. Recheck the item before acting and handle changes in another session without acting on a different message. [Try the confirmation examples](index.html#confirm-variant).

**R18 · Option C · Selected 17 December 2026.** In desktop and phone chat, place Cancel then Save inside the bottom right of the editor for a sent message. Keep the original message visible above it. Align the editor’s outside edges with the message text column. Give the editor one focus outline while typing and each button its own visible keyboard focus. Keep an 8 px gap between buttons and use 28 px desktop and at least 44 px phone targets.

Keep the buttons in place when shortcut hints change. Show hints only when enabled and appropriate for the input device. Let hints wrap onto a separate line in a narrow editor. Place a conflict notice between the text and the actions. Check long edits, the phone keyboard and a separate unsent draft in the main composer. [Try the editing examples](index.html#edit-placement).

**R19 · Option B · Selected 17 December 2026.** While editing a sent message on a touch device, Return starts a new line. Apply the edit with the R18 Save button. Keep it reachable above the keyboard as the text grows. A connected keyboard can also use Ctrl+Enter or ⌘+Enter. Keep Enter to save and Shift+Enter for a new line on desktop, even in narrow windows.

Use the primary pointer type for the trial. Respect input method composition and keep shortcut hints consistent with the active behaviour. Verify predictive text, an attached keyboard and assistive input on phones before adoption. New messages and thread replies are a separate decision. [Try the Return examples](index.html#return-variant).

**R20 · Option A · Selected 17 December 2026.** On phones, Return sends a new message or thread reply immediately. Keep the existing key label and visible Send button. With a physical keyboard, Shift+Enter inserts a line break. A software keyboard without Shift+Enter may offer no direct way to insert a line break here.

Keep the R19 exception for editing a sent message. Return adds a line there and Save applies the edit. Respect input method composition and let open suggestion lists handle Return first. Verify both operations with shortcut hints on and off. [Try the message and thread examples](index.html#compose-variant).

### Voice and device switching decisions

**V01 · Option B · Selected 17 December 2026.** On desktop and phone, put a radio button to the left of each voice option. Fill the selected circle and shade its row. Align the circles with the first line of each option and give labels and details a shared left edge. Keep selection visible with shortcut hints off, on hover, in forced colours and with keyboard focus on the confirmation button.

Expose one checked mode in the radio group. Keep keyboard focus distinct from selection. Selecting a mode updates the confirmation label. Joining from this prompt requires confirmation. V05 moves the device check into the heading. Keep phone targets at least 44 px tall. Verify long device names and compare hint states without shifting the labels. [Try the selection examples](index.html#voice-marker).

**V02 · Option B · Selected 17 December 2026.** Show “Saved” beside a voice mode only when the current account has explicitly remembered that mode for this room on this device. Omit the label when the prompt uses the general preference. Keep it on the stored mode while the user explores other options. Only update it when the stored choice changes.

The V01 radio and shaded row show the current selection. Include “for this room on this device” in the accessible text for “Saved”. Verify both modes, rooms without a saved choice, unavailable storage and long device names with hints on and off. [Try the saved choice examples](index.html#voice-tag).

**V03 · Option C · Selected 17 December 2026.** A one-off join keeps the room’s saved mode. With no saved mode, offer an unchecked Remember box. When a different mode is selected, offer an unchecked Save box that names the replacement. When the saved mode is selected, show its status instead. Give saved choices a separate Forget button.

Forget leaves the current selection alone. Show “Forget when I join” with Undo until confirmation. Undo restores the pending choice. Apply a replacement or removal only on join confirmation. Cancel and device checks leave storage untouched. The next visit after removal uses the general preference. Keep the V02 label on the stored mode until the change succeeds. Report storage failures. [Try keeping, replacing and forgetting a choice](index.html#voice-memory).

**V04 · Option C · Selected 17 December 2026.** Use the same confirmation rule for `/join` and the Join button on a member invite. When out of voice, use this room’s saved mode on this device if available, otherwise the general preference.

| Effective mode | What happens |
| --- | --- |
| Listen only | Join immediately with the microphone off. |
| Microphone saved for this room and general setting Use microphone | Join immediately, subject to microphone permission. |
| Any other microphone choice | Show the prompt before opening the microphone. The general setting alone never authorises immediate mic use. |
| Ask before using mic | Show both modes with Join with mic focused. The device check is optional under V06. |

Confirm before switching rooms. Keep an existing call in the same room unchanged. Check access and invite validity before joining. Keep ordinary room navigation, links, device transfers and explicit rejoin actions separate. Verify both entry points with missing storage, conflicting preferences and denied permissions. [Try the confirmation rules](index.html#entry-variant).

**V05 · Option C · Selected 17 December 2026.** Place a separate Check devices button at the trailing edge of the room heading on desktop and phone. Centre it vertically beside the title. When they cannot fit together, wrap the whole button onto the next line at the heading’s leading edge with the shared action gap. Keep the phone target at least 44 px tall. Keep only Join with microphone and Listen only in the radio group.

Open the tester in one action. Opening it never joins a call or requests mic access. Only Test microphone starts a mic test. Show the selected mode in the tester and hide the join controls while testing. Done or Escape stops the test and returns focus to the join confirmation. Preserve the selected mode, Saved label and pending Save or Forget without writing to storage. Verify a long room switch heading, keyboard use and a narrow phone. [Try the three device check placements](index.html#voice-check).

**V06 · Option A · Selected 17 December 2026.** When Ask before using mic (formerly Check devices) is the general preference and this room has no saved choice, an explicit `/join` or accepted member invite while out of voice opens the prompt with both modes visible. Select Join with microphone and focus Join with mic. The button beside the title opens the optional tester. Opening the prompt never requests mic access or joins a call.

Enter on the focused Join with mic button confirms joining, even if the user has skipped the tests. Keep the focus outline distinct from the radio selection. Verify Enter, Escape, Listen only and the Check devices button. Preserve V04 for saved choices and avoid moving focus when someone simply browses a room. [Try the three initial states](index.html#voice-setup).

**V07 · Option C · Selected 17 December 2026.** In Voice & audio settings, show all three “When joining voice” options as stacked radio rows. Keep each explanation visible beside its radio, including the two unselected options. Align radio circles with the first line and give each title and its explanation a shared left edge. Shade the selected row. Stack the group below the heading on narrow screens. Keep each phone target at least 44 px tall.

Explain that these rules apply to `/join` and member invites. A room saved as Listen only always joins with the mic off.

- **Use microphone** opens the mic immediately only where microphone use was saved. Ask if the room has no saved choice.
- **Listen only** keeps the mic off. Ask first if microphone use was saved for that room.
- **Ask before using mic** requires confirmation even where microphone use was saved. Keep the existing `setup` value and the old search term “Check devices”. The V05 tester button keeps its name.

Verify the descriptions and arrow-key order, stable layout on selection, and V04 outcomes for all nine combinations of general preference and room choice. [Compare the three Settings treatments](index.html#preference-trial).

**V08 · Option B · Selected 17 December 2026.** Give “When joining voice” its own card after Voice quality and before Advanced, on desktop and phone. Keep the three V07 explanations visible together without requiring anyone to open Advanced. Settings search should take the user directly to the chosen radio. Keep the device controls in their existing positions.

Align the heading with Microphone and the radio group’s right edge with the other controls. Use the same card spacing above and below. Verify the first screen and the scrolled view at 320, 390, 820, 1240 and 1440 px. [Try the placement examples](index.html#placement-trial).

**V09 · Option B · Selected 17 December 2026.** Below the V08 card, use one full-width Advanced button for all advanced voice settings. Start collapsed. Align the name with other row labels, with the count and chevron at the trailing edge. Give the entire header a target at least 44 px tall. The chevron changes direction without shifting the header.

Count the settings the button reveals, including visible disabled controls. Exclude unavailable rows, such as stream previews when the room does not offer them. Recalculate when availability or placement changes. Use `aria-expanded` and `aria-controls`. Enter and Space toggle the section. Keep focus on the button when collapsing. A search result for an enclosed control opens the section and focuses that control. A result elsewhere leaves Advanced alone. [Try the three arrangements](index.html#advanced-trial).

**V10 · Option B · Selected 18 December 2026.** On desktop and phone, put Voice volume directly below Output and above Voice quality. Keep Microphone volume and Soundboard volume inside Advanced. V09 now counts six settings, or seven with stream previews. Leave the V08 join card between Playback and Advanced.

Align slider labels with the device labels and the right edge of each percentage with the controls above. Reserve four characters for the reading so changing the value keeps the track still. On phones use the full row width and keep the slider target at least 44 px tall. Search for Voice volume focuses it directly, while search for either of the other levels opens Advanced first. [Try the three placements](index.html#volume-trial).

**V11 · Option A · Selected 18 December 2026.** In Voice & audio on desktop and phone, show only the current percentage beside each volume slider. Leave the track free of extra numbers and ticks. Voice volume still ranges from 0% to 100%. Microphone and Soundboard volume still range from 0% to 200%. Keep the native range values and the V10 alignment, including the fixed space for the current value. [Try the three scales](index.html#scale-trial).

**V12 · Option B · Selected 18 December 2026.** Match the Microphone and Output selectors across their separate cards, and give both test buttons one shared width. Keep both edges of each column aligned within 0.5 CSS px. Keep the selector still through Test mic, Starting…, Stop mic test and Retry mic test. Size the button column for its longest label. The English trial used 220 px selectors and 116 px buttons with an 8 px gap. Centre the 34 px field and 28 px button vertically.

When space runs out (below 520 px of card content width in the trial), stack a full-width selector above a leading-aligned test button. Retain the shared button width and 44 px minimum touch targets on phones. Truncate long names in the closed selector while keeping the full choice available. Keep Voice volume directly below Output as in V10. [Try the three arrangements](index.html#device-trial).

**V13 · Option B · Selected 18 December 2026.** When the browser offers “Choose another output”, show it as a separate, quiet outlined button. Align both edges with the Output selector within 0.5 CSS px. Place the button below the selector on desktop. In the stacked layout keep Play test sound directly after the selector, followed by the full-width chooser. Keep the 8 px gap, V12 test button alignment and 44 px minimum touch targets.

Keep the chooser out of the list of devices. Give it its own focus stop after Play test sound. When unavailable, omit it and its gap. Check that cancelling the picker preserves the device and restores focus. [Try the three arrangements](index.html#picker-trial).

**V14 · Option B · Selected 18 December 2026.** On desktop and phone, show the sensitivity threshold in dB above its handle. Keep the live microphone level and the −60 dB and 0 dB endpoints below the bar. Reserve 20 px above the meter for the value in Auto and Manual. Use tabular numerals, centre the value over the handle within 0.5 CSS px and clamp the text inside the meter edges at either end. With a fixed threshold, a changing input level must never move its value or resize the row.

Keep the readout clear of the focus outline and pointer input. Preserve the 44 px phone target, slider name, threshold and mode in the accessible value, keyboard steps and drag behaviour. [Try the three arrangements](index.html#threshold-trial).

**V15 · Option B · Selected 18 December 2026.** On desktop and phone, centre the live Input reading below the sensitivity meter, between the −60 dB and 0 dB endpoints. Keep the V14 threshold above its handle. Keep the reading centred within 0.5 CSS px of the bar’s midpoint and give the digits a fixed width. Changing levels must leave the label, endpoints and row height still. A missing reading shows “Input —” in the example, distinct from a measured −60 dB.

Keep the slider’s accessible value informative about the threshold, mode and available input level. Avoid announcing every meter update. [Try the three arrangements](index.html#live-trial).

**V16 · Option C · Selected 18 December 2026.** In the docked desktop channel sidebar while reading text chat, separate the active call from the list with a full-width 1 px top divider. Use the sidebar background without a surrounding card. Match W04 by starting the signal bars and call actions at `--panel-pad` (16 px) and both status lines at 40 px from the inside edge. Allow 18 px for the bars and `--control-gap` (6 px) before the text. Inset the end of the action row by 16 px.

Check those edges within 0.5 CSS px at 200, 232, 264 and 380 px. Preserve the order and targets of the controls, the height of the panel and the 66 px profile strip below. V38 moves the panel and its divider up 10 px, keeping W12’s composer positions fixed. Check the connection label beside latency at minimum width and signal visibility in forced colours before shipping. The phone drawer and on-stage call controls keep their own layouts. [Compare the three treatments](index.html#dock-trial).

**V17 · Option B · Selected 18 December 2026.** In the docked desktop channel sidebar, start the 32 px profile avatar at `--panel-pad` (16 px) on the same line as the channel icons and V16 signal bars. For fine pointers use `--action-gap` (8 px) between the 32 px Mute, Deafen and Settings buttons. Keep the Settings hit box 8 px from the trailing edge. The 18 px glyph ends 15 px from that edge. Keep these positions with and without a call. See W21 for touch spacing.

Align the avatar and buttons within 0.5 CSS px of the W12 tool centres in the 66 px strip specified in V38. At 264 px this leaves 75 px for the name and status, at 232 px it leaves 43 px and at 200 px only 11 px. Review how to handle narrow labels separately. [Compare the strip layouts](index.html#profile-trial).

**V18 · Option B · Selected 18 December 2026.** Below 232 CSS px of docked desktop sidebar width, visually hide the name and status in the profile strip. Hovering over the avatar shows the full name and current status. W22 adds tap and keyboard access. Expose both lines once to assistive technology. Use a hollow dot for offline and a filled dot for online, including in forced colours. Preserve all three controls and their pressed states.

At 232 px and above, including the compact preset, show both lines again. Base this on sidebar width including its divider. Verify 200, 216, 231, 232 and 264 px with and without a call. Keep V17’s insets, button gaps and V38’s 66 px strip height through the transition. Verify access to the full identity with a keyboard and screen reader before shipping. [Try the narrow layouts](index.html#narrow-trial).

**V19 · Option B · Selected 18 December 2026.** Below 232 CSS px of docked desktop sidebar width, move latency into Connection details. Make the signal bars the button that opens it. Keep the status and room lines at the V16 text inset. At 232 px and above, show the reading on the right and use it to open the same details.

Keep the bars at 16 px and the text at 40 px from the inside edge, with W24’s exception for touch. Provide a target at least 24 px square with a visible focus ring and an accessible name including “Connection details” and the current reading when available. Preserve focus when crossing the threshold. Verify Enter, Escape, focus return, forced colours and two-, three- and four-digit readings. The status still returns to the call. [Try the three arrangements](index.html#latency-trial).

**V20 · Option A · Selected 18 December 2026.** In the desktop sidebar during Listen only, keep the microphone icon and use “Turn on mic” at every width. Keep “Turn on microphone” as the accessible name and tooltip. The action requests microphone access and can enable the microphone immediately when permission has already been granted. Keep Leave beside it in the existing two-to-one layout.

Check that the label fits without truncation at 200, 232, 264 and 380 px, including the compact preset. Keep the 30 px face height, V16 panel height and V17 profile strip position. See W23 for touch targets. Scope this wording to the desktop sidebar. [Compare the Listen only buttons](index.html#listen-trial).

**V21 · Option A · Selected 18 December 2026.** In Listen only, keep the neutral crossed-out mic beside the desktop profile. Name the action “Turn on microphone” in the tooltip and accessible label. Remove the pressed state while it serves as an action. Activating it requests microphone access directly, just like V20. With permission already granted, one click can make the microphone live.

Keep the 32 px target, 8 px gaps and V38’s 66 px profile strip. Preserve the existing disabled state while deafened for this trial. Check that the selected room preference survives activation and that a failed attempt leaves the listener connected with a reason. [Compare the profile controls](index.html#profile-mic-trial).

**V22 · Option A · Selected 18 December 2026.** In Listen only, the desktop mute shortcut requests microphone access immediately, including when Noise is in the background. Play the mic-on sound once when activation succeeds. With access already granted, one press can make the microphone live before the sound plays. Keep the current window in front.

Handle one press once, including when Windows and the page both receive it or another server owns the call. A denied or failed request leaves the mic off and gives a reason. Never play the success sound for an unsuccessful request. Check the actual Windows hotkey and audible feedback with another app in front. Keep the V20 and V21 buttons and normal in-call mute behaviour. [Try the shortcut simulations](index.html#mute-shortcut-trial).

**V23 · Option A · Selected 18 December 2026.** In Listen only, running `/mute` in desktop or phone chat requests microphone access directly. Show “Turn on your mic” beside the command before activation. Enter on the selected suggestion or a tap can run the command, even when only `/m` has been typed. Apply the same rule to channel chat and thread replies.

Wait for the result. On success, play the mic-on sound once, report the actual mic state and clear only the submitted command. Preserve any newer draft. On denial or failure, stay in Listen only, explain why and keep the command available without playing the success sound. Guard against duplicate activation. Preserve the existing toggle in ordinary calls. [Try the command alternatives](index.html#mute-command-trial).

**V24 · Option A · Selected 18 December 2026.** If you muted yourself before joining in Listen only, deliberately turning on the microphone clears that earlier self-mute as soon as the microphone connects successfully. Apply this to V20–V23. In voice activity mode you can speak immediately. With push-to-talk you still need to hold the talk key.

Keep the earlier mute if activation fails, is cancelled or never starts. Joining with a mic, automatic input replacement and reconnection must not clear it through this rule. Keep moderator mute and deafening independent. Check the actual state before playing the success sound or reporting “Mic on”. [Try the earlier mute scenarios](index.html#prior-trial).

**V25 · Option A · Selected 18 December 2026.** If you try to turn on your mic in Listen only while deafened, leave it off. Explain “Undeafen first to turn on your mic.” Undeafening restores incoming sound and leaves you in Listen only. Turning on the mic requires a separate action.

Apply this rule to call and profile controls, the in-app and Windows background shortcuts and `/mute` in chat and threads. Do not request microphone access, queue activation, clear a prior mute or play the mic-on sound while deafened. Keep a blocked command available. Leave the foreground window alone. Check that undeafening after any blocked attempt never starts capture. [Try the deafened scenarios](index.html#deaf-trial).

**V26 · Option A · Selected 18 December 2026.** If you try to turn on your mic in Listen only while a moderator has muted you, keep the microphone off and explain “Muted by a moderator. Mic stays off.” When the moderator lifts the mute, stay in Listen only. Wait for a separate action from the listener before starting the microphone.

Apply this to deliberate activation from the call controls, profile, shortcuts, palette and `/mute` in chat and threads. A blocked request must not open the device, queue activation, clear an earlier self-mute or play the success sound. Recheck the mute after a permission prompt. Keep host enforcement and ordinary microphone calls unchanged. Check the sequence through mute removal and a fresh activation. [Try the moderator mute scenarios](index.html#moderator-trial).

**V27 · Option B · Selected 18 December 2026.** In Listen only, tapping the neutral crossed-out mic in the phone call bar above chat turns on the microphone directly. Give the button the accessible name “Turn on microphone” and omit the pressed state while it serves as an action. With permission granted and voice activity enabled, one tap can make you audible immediately.

Keep the 44 px target and 8 px gap to Leave. Align the 60 px bar with both draft edges and centre Leave over Send. Keep the keyboard-open header shortcut to the call. Apply V24–V26 to the tap. Play the mic-on sound once on success, retain push-to-talk gating and explain failures without leaving Listen only. Check status and latency at 320 px, repeated taps and blocked activation. [Try the phone call bars](index.html#pill-trial).

**V28 · Option B · Selected 18 December 2026.** In Listen only, a headset or system microphone command received by a browser can turn on the mic only when the Noise page is visible. If the page is hidden, keep the microphone off. On return, explain how to turn it on in Noise. Never queue the request, open the device on return or play the success sound for a blocked command.

When visible, apply V24–V26 and play the mic-on sound once after successful activation. Keep ordinary mute and unmute, hangup and the Windows app’s V22 shortcut unchanged. This rule covers phone and desktop browsers that deliver the command. Test a hidden press, return with the mic still off, then a fresh visible press. [Try the system mic controls](index.html#system-trial).

**V29 · Option B · Selected 18 December 2026.** While typing on a phone during a call, show the signal bars, room name and a 16 px microphone state icon in the header. Replace the numeric delay with the icon. Keep the whole indicator a single 44 px-high button. Tapping the icon opens the call, closes the keyboard and leaves the microphone unchanged.

Keep the icon centred above Send and the button’s right edge aligned with the draft. Reserve the icon slot across state changes. Use a plain mic when enabled, a crossed-out mic for Listen only or mute, crossed-out headphones when deafened and an ellipsis while connecting. Include the full room name and precise state in the accessible name, including moderator mute and push-to-talk. Shorten long room and channel names with ellipses so both stay visible at 320 px. [Compare the phone indicators](index.html#chip-trial).

**V30 · Option B · Selected 18 December 2026.** On the phone call screen, group “Listening only” and “Your mic is off” on two lines beside “Turn on mic”. The header already names the room. Align the crossed-out microphone with the first line and centre the button beside the text. Match the draft’s 10 px side insets. Keep “Turn on microphone” as the accessible name and tooltip.

Keep the action at least 44 px high and on one line. The standard banner is 60 px high at 320 and 390 px. Allow longer explanations to wrap and move the whole action below the text when space runs out. Keep V24–V26 in effect, show a pending request once and retain the separate recovery banner for equipment or permission failures. Scope this arrangement to the Listen only banner. [Compare the phone banners](index.html#listener-trial).

**V31 · Option A · Selected 18 December 2026.** When the browser blocks microphone access on the visible phone call screen, keep the recovery banner and also show a temporary Help notice below the header. Leave the draft, call controls and recovery actions clear. Omit the extra notice if it would cover the error or its actions. Dismiss it after 12 seconds unless it holds focus.

The banner stays available after the notice closes. Help in the notice opens the same instructions as Show help and moves focus to the disclosure. Try again after a second denial shows the guidance automatically. Announce the failure once. Align the banner with the draft and keep the 44 px actions 8 px apart. Keep feedback outside the call screen separate. [Compare the phone recovery options](index.html#denial-trial).

**V32 · Option B · Selected 18 December 2026.** If the browser blocks the microphone in visible phone chat, show the V31 Help notice below the header for 12 seconds and mark the mic as blocked immediately. While reading, replace the call bar’s secondary line with “Mic blocked”. While typing, put an exclamation mark beside the crossed mic and include “Microphone blocked” in the call indicator’s accessible name. Keep the mic centred over Send and the whole indicator a single open-call button.

Keep the draft, caret and keyboard in place. Help opens the call with instructions expanded. Keep the bar’s mic available to retry. The indicator describes the last attempt and stays after the notice expires until a retry succeeds or the call ends. Announce each denial once. Skip the temporary notice if it would obscure suggestions or controls, and keep it while it holds focus. [Compare the phone chat options](index.html#chat-block-trial).

**V33 · Option C · Selected 18 December 2026.** On the phone call screen, if the mic is missing or won’t start, offer “Choose input” beside “Try again” when another microphone is available. Open the selector in place and focus it. Changing the input leaves you in Listen only. Wait for a separate tap on Try again before requesting the mic. With no alternative input, show a short fix for the problem and Try again alone.

Align the banner with the draft and keep 8 px between 44 px actions. Keep Try again on the same horizontal line as the selector opens and closes. On failure, update the reason and keep focus on retry. V24–V26 still govern activation. Handle browser denial under V31–V32 and a disconnected live track separately. [Compare the phone input options](index.html#device-error-trial).

**V34 · Option B · Selected 18 December 2026.** On a phone call with chat and no shared video, keep the full tiles when they fit above microphone recovery. When there’s too little room for a tile, show one 44 px row aligned with the banner and draft. Keep yourself first, preserve the order of the other people and show “+N” for anyone who doesn’t fit. Open the full list from +N and return focus on close. Keep names and mic states accessible. Mark a speaker with a ring and sound bars, or put the sound bars on +N for someone outside the row.

In short landscape, use a tappable participant count in the room header instead of the row so the call controls stay reachable. The trial uses a 99 px minimum tile budget and the header count at heights up to 420 px. Keep the treatment stable as Help or Choose input opens and closes. Restore the regular grid after recovery and preserve the reader’s place. [Compare participant layouts](index.html#recovery-people-trial).

**V35 · Option C · Selected 18 December 2026.** In short phone landscape during microphone recovery, put recovery on the left and room chat on the right. Keep the draft and its tools on one row below the messages. Keep the participant count in the header and centre the call controls across the full width below both columns. This arrangement covers calls with chat, no shared video and the keyboard closed.

Align the recovery banner and input selector on both edges. Keep the divider between the header and dock, apply safe areas once at the outer edges and keep the draft, tools and Send on one centre line. The trial gives recovery 46% of the available width up to 300 px. Return to one column after recovery, preserving the draft, caret and reading position. [Compare landscape layouts](index.html#landscape-chat-trial).

**V36 · Option B · Selected 18 December 2026.** In V35’s narrow chat column, group Attach, Emoji and GIF under +. Keep +, the draft and Send on one centre line. When all the tools fit with at least 180 px left for writing, show them inline. The trial switches at a composer width of 374 px. Use the available width after safe areas and insets, independent of message length and recovery state.

Name the tools in the accessible label for + and expose its expanded state. Keep each action at least 44 px square. In the trial, one horizontal row opens above the draft. Close it on a second tap, Escape, a tool choice, a tap outside or the end of recovery. Preserve the draft, caret and reading position. Return focus to + on Escape. [Compare draft tools](index.html#landscape-chat-tools).

**V37 · Option C · Selected 18 December 2026.** When the software keyboard reduces the available height during mic recovery in short phone landscape, give room chat the full width. Collapse the call dock and recovery panel. Keep V34’s participant count and a single mic status button in the header. Show “Mic blocked” for permission denial and “Mic unavailable” for a device problem. Align the button’s trailing edge with the draft and its mic icon with Send. Keep the 44 px targets and V36’s grouped tools.

Wait for the keyboard inset before switching. Tapping the status closes the keyboard, restores V35’s two columns and the dock, and focuses the open selector or Try again. Dismissing the keyboard directly restores the layout without forcing focus out of the draft. Keep the selected input, draft, caret and reading position. A hardware keyboard alone keeps V35. [Compare layouts while typing](index.html#landscape-chat-key).

**V38 · Option C · Selected 18 December 2026.** In the docked desktop channel sidebar, use a 66 px profile strip. Allow 1 px for the top divider, 12 px above the 32 px avatar and buttons, and 21 px below. Centre the avatar, Mute, Deafen and Settings 37 px above the window bottom, on the same line as the chat and thread tools. Use the same strip with no call, no thread or no composer.

This supersedes the earlier 56 px height in V16–V18 and V21. Give up 10 px of channel space. Move the entire call panel up with the profile and retain its height. Keep V17’s side insets and gaps, V18’s narrow treatment and W12’s composer positions. Check the three centres within 0.5 CSS px. Keep the phone drawer unchanged. [Compare desktop bottom alignment](index.html#bottom-trial).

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

The initial captures used the prior RC13 UI1 snapshot and a disposable demo. The [CSS inventory](css-baseline.json) counts literal values in selected declarations per file. The first audit found 120 spacing literals in voice and 99 in streaming. Replacing exact scale matches left six in voice and one in streaming. Treat these as review candidates. A coordinate for a video overlay can be intentional. The inventory excludes the token definitions, counts selected colour formats and does not detect a same-count substitution or validate a rendered layout. Lower the limits when migrating existing literals. Document deliberate exceptions with their component and visual reason.

## Verification

Run from the checkout root. The library uses the app styles in production order with sample markup. Browser checks use throwaway profiles. Set `NOISE_DESIGN_SHOTS` to an output directory for Dark and Paper example captures.

```powershell
node --test scripts/test-design-system.mjs
node scripts/check-theme-contrast.mjs
node scripts/browser/design-system.mjs
node scripts/browser/foundations.mjs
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
