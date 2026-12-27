# Noise design system

Named rules for building any part of Noise: browser, installed web app, Windows app, Mac app and phones. Follow them and ordinary work needs no design decision. The [component library](index.html) shows each part running with the app's own styles and synthetic data. The [decision record](decisions.md) holds the choices behind the rules.

**Before you build**

1. Find your surface in [Where to look](#where-to-look) and read the rules it names.
2. Search the [decision record](decisions.md) for the IDs listed under those rules. *Detail* entries give the exact measurements for one surface.
3. Check [Who decides](#who-decides). If the work follows the system, build it. If it is new, prepare options.
4. Finish with [Review](#review) and [Verification](#verification).

Each rule has a short name, such as `confirm`. Cite the name in reviews and in code comments as `design: confirm`. A rule covers every client unless it says otherwise. When a decision under a rule is narrower or stricter than the rule, the decision wins for its surface.

A few words used here: the **rail** is the narrow server column, the **profile strip** is your own name and mic controls at the bottom of the sidebar, and a **[Noise ID](../noise-id.md)** is an identity that links your accounts across servers. *Dark*, *Paper* and *Contrast* are built-in themes. **Forced colours** is the system's high contrast mode, where only system colours show.

## What Noise should feel like

People arrive knowing what they want: join the call, answer a friend, change one setting. Judge every screen and every new feature by how quickly they get there.

- **Shortest way.** Use the fewest clicks and the least pointer travel. Put an action where people already look. One press does it, unless a principle below asks for more. Never add a press to a frequent action to make room for a rare one.
- **Obvious without reading.** A familiar icon does what people expect: the speaker mutes sound, the mic mutes the mic. Add a visible word only where the icon alone is unclear.
- **No explainers for simple things.** A clear label is enough. Anything more sits behind the information button, one click away.
- **Right from the start.** The app and the server work well before anyone opens Settings. Choose the best default before adding an option.
- **Advanced is out of the way.** Settings for the few who cannot live with the default stay folded away, and search finds them.
- **Inclusive without being in the way.** Accessibility settings are complete and in the expected place. Keyboard and screen reader support is always on. Nobody has to pass these options to reach their goal.
- **Familiar, but better.** Stay close to the popular apps people know. Be faster, calmer and better looking.

Before adding a setting, menu item, dialog or line of help, try in this order: remove the need, choose it automatically, combine it with something that exists. Removing friction never removes a capability.

Decisions: W196

## Principles

These settle a question when no rule does, in this order.

1. **Nothing is captured, sent or shared without a deliberate act.** A mic, a screen, a sound or a message starts only from an action that names it.
2. **Say only what is known.** A missing reading is never a value, a mute or a success.
3. **Everything stays reachable.** Every person, on every input, keeps every action and the full information, even when it is drawn smaller.
4. **Nothing moves under the pointer.** Text and state update in place. Drafts, focus, scroll and drags survive.
5. **Prefer undo to a question.** Ask first only when the result cannot be taken back or gives away control.
6. **One look for one job.** Reuse the component. Keep the layout compact, with the conversation, the call and the share in view together.

## Who decides

**Follows the system: build it.** Everything below needs no design decision. Show the before and after in the pull request.

- A new screen, row, menu item or message made from the components and rules here.
- An existing pattern on another platform or layout, adapted by [Platforms](#platforms).
- A fix that brings a surface back to a rule.
- Labels, errors and confirmations worded by [Words](#words).
- Sizes from [Tokens](#tokens), and how a control shortens or folds when space runs out.

**New: the maintainer decides.** Bring labelled options before building it.

- A component, gesture or interaction that is not on this page.
- A new colour role, text size, icon meaning, motion or sound.
- A different default, or a change to what is recorded, shared, stored, announced or shown to other people.
- A new destination in the rail, sidebar or Settings, or a new name for something people already know.
- Anything that changes a rule or a recorded decision, or needs a new exception.

**No rule covers it?** Apply the rule for the nearest component of the same kind. If that gives one sensible answer in line with the principles, build it and say in the pull request which rule you extended. If two answers remain, it is new.

**Two rules disagree?** Take the first that settles it:

1. The principles, in their order.
2. A recorded decision that names this exact surface and state. The latest one wins.
3. The rule for the component, then the general rule.

If two decisions still name the same case, keep the shipped behaviour and ask. Never pick a side quietly.

**How to ask.** State the problem in one line. Give each option a letter, its trade-off and a matching frame made from synthetic data. Say which one you recommend. Collect the questions and ask them together, and keep building the parts that do not depend on the answer. Record the answer in [decisions.md](decisions.md) with the next free ID. If it holds beyond one surface, change the rule here too.

## Where to look

| Surface | Rules |
| --- | --- |
| Every surface | [tokens](#tokens) [type](#type) [colour](#colour) [contrast](#contrast) [icons](#icons) [motion](#motion) [still](#still) [recheck](#recheck) [deliberate](#deliberate) [name](#name) [focus](#focus), and [Words](#words) and [Platforms](#platforms) |
| Rail, sidebar, Members, headers | [panes](#panes) [align](#align) [rows](#rows) [state-mark](#state-mark) [caption](#caption) [fit](#fit) |
| Messages, threads, search | [message](#message) [composer](#composer) [keys](#keys) [recover](#recover) [panes](#panes) |
| Settings and server tools | [settings-row](#settings-row) [field](#field) [choice](#choice) [save](#save) [help](#help) [undo](#undo) |
| Dialogs, menus, cards | [dialog](#dialog) [menu](#menu) [confirm](#confirm) [button](#button) [focus](#focus) |
| Notices and errors | [notice](#notice) [status](#status) [recover](#recover) |
| Calls and devices | [call](#call) [mic](#mic) [device](#device) [mic-test](#mic-test) [levels](#levels) [slider](#slider) |
| Watching a stream | [watch](#watch) [picture](#picture) [fit](#fit) [truth](#truth) |
| Sharing a screen | [share](#share) [share-audio](#share-audio) [share-pause](#share-pause) [permission](#permission) |
| Sign-in, accounts, direct messages | [session](#session) [identity](#identity) |
| Notifications and updates | [notify](#notify) [update](#update) [permission](#permission) |
| Phones and touch | [phone](#phone) [touch](#touch) [keys](#keys) |
| Tray, menu bar, native windows | [native](#native) [caption](#caption) [call](#call) |

## Foundations

### Tokens

[tokens.css](../../src/browser/tokens.css) holds every size, radius, colour and duration. Use a role token first, then the scale. Suffixes are positions on a scale, not pixels. Write a raw value only for geometry with no token, such as a position over a video, and say why beside it.

| Role | Token | Value |
| --- | --- | --- |
| Icon to its label | `--control-gap` | 6 px |
| Between actions | `--action-gap` | 8 px between hit boxes |
| Text button | `--control-pad-x`, `--control-radius` | 12 px sides, 8 px corners |
| Panel, card and pane inset | `--panel-pad`, `--r-2xl` | 16 px, 12 px corners |
| Dialog | `--dialog-pad`, `--dialog-radius` | 22 px, 14 px corners |
| Conversation gutter | `--chat-gutter` | 16 px |
| Control heights | `--ctl-h-xs` `-sm` `--ctl-h` `-md` `-lg` | 24 code tools, 26 chips, **28 buttons**, 32 toolbars, 36 share footer |
| Text field | `--text-field-h` | 34 px |
| Tap area | `--tap` | 44 px |
| Header and native buttons | `--subbar-h`, `--caption-reserve` | 52 px, 138 px |

New layouts use a 4 px rhythm: 4, 8, 12, 16, 20, 24, 32. Existing optical offsets, 1 px separators and the 6 px icon gap stay.

Decisions: detail W245

### Type

Figtree (`--ui`) for the interface and conversations. JetBrains Mono (`--mono`) for code, keys and technical readings. Message text uses the `--msg-*` variables so the reader's own size applies.

| Text | Size and weight |
| --- | --- |
| Page heading, dialog title | 18–22 px, 16 px in compact cards, semibold |
| Row title | 14 px semibold |
| Body controls | 13–13.5 px |
| Button | 12.5 px semibold |
| Supporting text | 12 px |

Use tabular figures for a number that changes in place.

### Colour

Use roles, never raw colours. `--bg0` to `--bg5` give depth, `--line*` separates, `--fg` is for labels, `--fg2` and `--fg3` for supporting text, `--txt` for messages. `--fg4` is only for decoration and disabled controls.

- **Accent.** `--amber` with `--amber-ink`: the one primary action, the current item, a control that is on.
- **Live.** `--live` with `--live-ink`: a live stream or an urgent count.
- **Red and green.** `--red` for errors, destructive actions and being muted. `--green` for success and speaking. Always with words or a shape.
- **On a picture.** `--glass*` and `--on-media*`, because the video underneath can be any colour.

The workspace has one continuous background. No pane restarts a gradient. Each theme works without its gradient and without colour.

Decisions: detail W110

### Contrast

Text reaches 4.5:1 and meaningful icons, borders and focus rings 3:1 against the surface they sit on, in every theme. In forced colours, state stays visible through a border, a shape or a system colour. Colour alone never carries meaning.

### Icons

Use the shared sprite and `.i` sizes. One icon has one meaning, and one meaning has one icon. When two controls beside each other would share an icon, change one. Beside a wrapped notice, align the icon with the first line. Decorative SVGs are `aria-hidden`.

Decisions: detail W83 W205 W212 W213 W243

### Motion

`--motion-fast` (130 ms) for state and `--motion-surface` (150 ms) for surfaces, with the shared easing. Never animate a size that shifts the conversation. Honour reduced motion, and pause moving backgrounds during video.

## Layout

### Align

Things that line up share one edge or one centre line, within half a CSS pixel. The first three measures are for docked desktop panes. Phones keep the shared edges and add the safe areas.

- Headers of every pane share the 52 px row. The first control below them shares the next line, 78 px from the top.
- Along the bottom, the profile strip, the chat tools and the thread tools share a line 37 px above the window edge.
- Content starts at the 16 px pane inset. Nested content steps in on the existing columns. Measure the box, not the drawn shape.
- Labels, hints, badges and counts never move a neighbour's edge when they come and go.

Decisions: detail W01 W02 W03 W04 W05 W12 W13 W49 V16 V17 V38 · exception W48

### Panes

Rail, channel sidebar, conversation, then one side pane. `body[data-layout]` from [shell.js](../../src/browser/shell.js) decides which are docked: wide from 1400 px, regular from 1100, compact from 820, narrow from 700, phone below 700 or when a touch device's short side is under 500.

- Each docked pane has its own 52 px header with its title and controls. Its content scrolls on its own beneath it.
- When space runs out the conversation keeps its place. Members becomes a drawer first, then channels.
- A drawer opens from a visible button. Escape closes it and focus returns to that button.
- A temporary limit never overwrites a width the user chose.
- Resizing across a boundary keeps the draft, caret, filters, focus and reading position.

Decisions: detail W01 W02 W07 W09 W10 W11 W14 W90 W111 W112

### Caption

*Windows app, and Mac where the window buttons overlap.* Keep `--caption-reserve` and 8 px clear of the native window buttons, in dialogs and sheets as well. Keep at least 44 px of empty header to drag the window by. Header controls are `no-drag`.

Decisions: detail W01 W39 W43

### Fit

Measure the space that is really available, after the caption, splitters and safe areas. Use the measured text, not a fixed breakpoint, so other fonts and languages work.

Give things up in this order: shortcut hint, extra reading, icon's repeated label, long label for its short form, label for the icon alone, then the last actions into **More**. The name of a person or place keeps its room longest and ends in an ellipsis.

- Drop a hint or a reading whole, never clipped.
- Two controls that do the same job shorten together, side by side or stacked.
- The accessible name stays complete and unchanged.
- Folding keeps keyboard focus on the action or on the button that now holds it.
- Every path to a task stays reachable at 320 px and at 150% scaling.

Decisions: detail W08 W15 W19 W40 W41 W45 W47 W69 W71 W72 W74 W79 W82 W86 W198 W211 W218 V18 V19 V34 V36 R10

### Touch

*Coarse primary pointer, and every phone.* Each target is at least 44 × 44 px (`--tap`) around the normal compact face. The face, its centre line and the density do not grow.

- Aim for 8 px between targets. In a tight toolbar they may meet. They never overlap.
- Draw focus and pressed states on the face.
- Follow the primary pointer, not the window width. A narrow desktop window keeps mouse sizes.
- What hover reveals also has a tap or a menu.
- Opening a panel by touch does not raise the keyboard, so focus goes to the panel and not to its field.

Decisions: detail W17 W19 W20 W21 W23 W24 W39 W44 W46 W65 W70 W89 W195 W205 W213 R02 · exception W25 W26

### Phone

One column. Navigation is a drawer. The room or channel name stays in the header.

- Message actions, threads, pinned messages and other long lists open as bottom sheets. Closing something opened from a list returns to that list. Short choices keep the anchored menu. Questions are dialogs.
- Respect the visible viewport, the keyboard and the safe areas, and apply each inset once.
- With the keyboard open, keep the draft and Send in view and reduce the call to one status button.
- In short landscape, put the task beside the conversation.
- Rotation keeps the reading position. A reader at the latest message stays there.
- Hide what the device cannot do. Offer *Install Noise* in place of desktop downloads. In an iPhone Safari tab, keep that route and hide the notification switch.

Decisions: W244 · detail W92 W93 W94 W95 W96 W107 W224 W237 W241 W243 V29 V32 V34 V35 V37 R06 R07

## Components

### Button

`.btn` for text buttons, `.btn-accent` for the primary one, `.ghost` for a quiet one, `.is-danger` for a destructive one. `.chrome-btn` for toolbars. Text buttons are 28 px high with 12 px sides and 8 px corners. `.icon-button` for an icon alone: 28 × 28 px with 6 px corners.

- One filled primary per group. It is the obvious next step and names it: *Create link*, not *OK*.
- In a row, Cancel comes first and the confirming action last. In a vertical list of choices, Cancel is last and still has focus in a [confirmation](#confirm).
- A toggle shows its state with `aria-pressed` and keeps its size. A button that performs an action is never shown as pressed.
- While working, disable repeats and keep the width.
- States: rest, hover, focus, pressed, disabled, working.

Decisions: detail W61 W77 V21

### Field

A visible label above or beside the field. Text fields and selects are 34 px high (`--text-field-h`) with 12 px sides and 8 px corners, in Settings and in every dialog. Fields in a dialog get this without a class. Sign-in fields are 40 px, the share sheet keeps its compact 28 px selects, and search boxes 30 to 32 px with their icon inside. Placeholder text is an example, never the label. Show a problem beside its field in words and keep what was typed. Pick files with a **Choose image…** or **Choose file…** button that shows the chosen name, not the bare system field. States: empty, filled, focus, invalid, disabled.

### Choice

Radio rows when the options need explaining, a segmented control for two to four short ones, a switch for on or off that applies at once, a checkbox for consent or for a form that is submitted. Mark the selected option with the control itself as well as shading, so it survives forced colours. Keyboard focus looks different from selection. A label such as *Saved* describes what is stored, not what is selected.

Decisions: W240 · detail W139 V01 V02 V07

### Slider

Label, one reading and the track. A 4 px track with a 12 px handle, and a 20 px handle in a 44 px input on touch. Reserve the width of the longest reading so the track stays still. Mark 100% on a 200% range and snap nearby pointer input to that mark. Keyboard steps stay exact. Keep each scale: voice and streams 0–100%, people, mic and soundboard 0–200%, sensitivity in dB. A drag keeps its value, size and focus until release, even when the layout changes. Native sliders in forced colours.

Decisions: detail W66 W67 W68 W69 W74 W75 W81 W223 V11 V14 V15

### Menu

Anchor a menu or card to its trigger, flip or clamp it inside the window with an 8 px margin, and keep it clear of the native window buttons. The trigger exposes `aria-expanded` and closes it on a second press.

- Put usual actions before settings and separate destructive actions in red. Sharing puts Stop first and starts keyboard focus on a safe action.
- A label ends in **…** when it opens something that asks for more.
- A shortened name or reading opens its full text in a small read-only card.
- Omit an action that can never apply. Disable one that could, and say why.

Decisions: W238 · detail W22 W42 W199 W207 W209 W210 W215 W216 W217 W220 W233 W245 V19 R06 R07

### Dialog

A dialog is for a decision or a short task that must finish first. It uses the native `<dialog>` with `--dialog-pad`, `--dialog-radius` and `.dialog-actions`. Anything else is a menu, a pane or a notice.

- The title names the thing or asks the question. The first line says what happens.
- Every dialog has a visible way out. A dialog with a Cancel or Done needs no ×. A × is the shared icon button named *Close*.
- Title and actions stay in view while the content scrolls.
- One dialog at a time. A question about an item in a list opens over that list and returns to it.

Decisions: detail W91 W219

### Notice

| The message | Use |
| --- | --- |
| Lasts as long as the condition, such as offline or a blocked mic | Banner in the pane it concerns |
| Reports something that just happened, or offers one quick action | Toast |
| Belongs to one field, row or message | [Status](#status) beside it |
| Must be answered now | [Dialog](#dialog) |

A notice says what happened, then what to do, with at most two actions. A toast stays while it holds focus or the pointer. One with an action that is not offered elsewhere stays until dismissed or no longer true. Report each problem once, where the user can act on it. Announce an action result to screen readers even when the visible control already shows it. Keep notices clear of both composers, the call controls, Leave and the action the notice describes. On a short or highly zoomed screen, let feedback scroll with its field when pinning it would cover a control.

Decisions: W144 W239 W242 · detail W188 W218 V30 V31

### Status

Show the result where the action was taken: beside the field, on the row, under the reading. Reserve its space.

- **Loading** says what is loading and leaves loaded content in place.
- **Empty** says what belongs here and offers the first step when there is one.
- **Error** follows [Recover](#recover).
- Announce a change once and politely. Use an assertive announcement only for something lost right now, such as a call or a session. Never announce a meter.

Decisions: W37 W109 · detail W191 W214 W218 R14

### Rows

A row has one main action on its name, and a separate target for anything else, such as LIVE or More. The current item has a fill and an accent bar. Unread has a bold name and a neutral tick. The two can appear together, and neither shifts the name. Each person appears once in a group, and counts match what is listed.

Decisions: detail W06 W27 W56 W117 W245

### Settings row

Title on the left, control on the right, on one centre line. Leave out the explanation when the title is clear. Follow [Help](#help) for risks and reminders. Rows sit in cards by topic. When the card gets narrow the control moves below at full width.

- Controls in a card share a column: same left edge, same width.
- *Advanced* is only for things most people never need. The main purpose of a page is never folded.
- Count the available settings in *Advanced*. Omit counts for read-only facts. Search opens nested groups and focuses the setting, including one that loads on demand. See the [interactive trials](index.html#settings-disclosure).
- A setting that can never work on this device is hidden. One that is unavailable for now is disabled and says why.
- An action button in a row is a normal `.btn` and is never the primary.

Decisions: W196 W240 · detail W105 W122 W145 W225 W226 W230 W232 V08 V09 V10 V12 V13

### Help

Use the information button for risks to data, privacy or sound and for routine permission explanations. Keep risky grants explained inline. Name it for the setting. Use the accessible description for routine advice. Keep warnings, permissions, failures and recovery steps in view. When people must compare options to choose, show every explanation.

Decisions: W121 W196 W240 · detail W225 V07

### State mark

One mark per person, in a fixed place before the avatar. The most restrictive state wins: muted by a moderator, deafened, listen only or streaming without the call, muted. Nothing when the state is unknown.

- A mark informs. It is not a button and adds no tab stop. The state is in words in the profile and the accessible name.
- The stream badge is separate: LIVE when available, LIVE with an eye while watching, LIVE with a circled minus at the two-stream limit. Tap areas and sizes stay the same.

Decisions: W53 · detail W28 W29 W30 W50 W51 W52 W54 W55 W58 W59 W163 V29

### Message

Consecutive messages from one person form a group with one avatar and name. Actions appear on hover, on keyboard focus, or after tapping a message on a phone, without moving text. A reply shows the quoted message above the name. New messages start a fresh group below the NEW divider.

Decisions: W242 W244 · detail W195 W209 W224 R01 R02 R03 R04 R05 R08 R09 R10

### Composer

The draft and Send never move. Everything else grows upward above them: the reply being written, staged files, suggestions. Tools fold into **+** or **More** before the writing space gets tight. Send stays visible on touch and is disabled while there is nothing to send. Cancelling a reply keeps the draft.

Decisions: detail W16 W94 W211 W224 W243 V36 R11 R12 R18 · exception W18

### Picture

Controls sit over the video in fixed corners: who and what at the top left, quality at the top right, actions at the bottom. Keep 12 px from the edge and 8 px between one group and the next. Tap areas inside the playback row meet. Stats and Volume open inside the picture, one at a time per picture. When they need the room, hide the labels, never the buttons. Use a single quality button. It opens Stats when watching and Sharing when it is your own. At most two streams play and one is heard.

Decisions: detail W70 W72 W73 W76 W77 W78 W81 W84 W85 W86 W87 W88 W89 W92 W93 W212 W216 W221

## Behaviour

### Truth

Show a state only when Noise knows it. While waiting, say so: *Connecting…*, *Waiting for video*, *Input —*. A real zero is shown as zero. Say where a reading comes from if it is a promise and not a measurement. Success is reported after it happened, from the actual result.

Decisions: W53 W80 W150 W155 W162 W244 · detail W55 W79 W105 W133 W191 W230 W241 V02 V15

### Still

Text and state change in place. When something must grow, hold the edge nearest the controls. A late option is added without moving the ones already there. An update never takes focus, closes an open menu, scrolls the reader or changes a drag.

Decisions: W37 W38 W60 W63 W80 · detail W16 W61 W64 W66 W87

### Recheck

A choice can be out of date by the time it is pressed. On activation, check again that the person, room, stream, device, permission and item are the ones that were offered. If not, do nothing, say what changed in the same place, and leave that place without a control so a second tap is harmless. Never substitute the nearest alternative.

Decisions: W38 W63 · detail W31 W142 W214 W221

### Deliberate

What others will hear, see or receive starts only from a control that names it, such as *Turn on mic* or *Switch live to Yeti*. One press on that control is enough, and so is a choice the user saved for this room.

Clicking a voice room or a Join button names joining. Choosing a source in the share picker names sharing it. Show what will happen first, and let a second press do it, when the control alone cannot say it: sound that reaches wider than the chosen source, or watching a version that may stutter when no smooth version is available. A profile invitation names the room and sends on one press. Selecting a device, opening a panel and moving focus never start anything. Offer the likely next step as a named button, never as an automatic action.

Decisions: W35 W62 W137 W154 W181 W238 W239 · detail W134 W206 W214 W221 W222 V04 V05 V06

### Confirm

Ask before an action that cannot be undone, affects other people’s things, or grants wide powers. Otherwise act and offer [Undo](#undo). Deleting your own message offers Undo.

- The title is the question with the thing's name: *Delete #general?* The text says what is lost.
- Cancel comes first and has focus. Enter cancels, Escape cancels, and focus returns to where it was.
- The action repeats the verb from the title and is red when it destroys something.
- Repeated presses do nothing. [Recheck](#recheck) the item before acting.

Decisions: W103 W104 W242 R13 R17 · detail W31 W228

### Undo

An action that can be taken back happens at once, with a visible **Undo** that restores exactly what was there, including what was selected. Applies to deleting your own message, unpinning, forgetting a device, resetting keys, deleting a theme, restoring a headset and saving a headset's processing. Inside a prompt that still has to be confirmed, the change and its Undo wait for that confirmation. Undo never starts capture.

Decisions: W98 W123 W242 V03 · detail W96 W132

### Save

A single setting saves when it is changed. A name edited in place saves on Enter and when it loses focus. A form that changes how other people see you or the server, such as Profile, has one Save button and says what is not saved yet. Say *Saved* only after it is stored, and keep the edit if saving fails.

- Inside a device check, a mic test or a join prompt, a change applies there only, unless the user ticks or presses something that says it will be kept.
- During a call, a deliberate change is kept as usual: a person's level, a stream's level, the active headset's processing with **Undo**. What Noise changed by itself to recover is not.
- Granting wide powers still asks first.
- Cancel leaves everything as it was.

Decisions: W103 W129 W160 V03 · detail W136

### Recover

Say what failed, then why if known, then what to do, in that order. Offer the safest action that can work, first.

- Keep everything the user made: the draft, the files, the edit, the selection, the place.
- An automatic retry happens once, for the same thing, and says how it went. A deliberate cancel is never retried or undone. Reconnecting is the exception: a saved page that finds its server again, and messages and deletions waiting to be sent, keep trying quietly with growing pauses, because nobody has to act and nothing is asked twice.
- Leave out an action that cannot work. Name the replacement when one is offered.
- A failed message stays where it was sent, with its actions under it, and in *Unsent*.

Decisions: W32 W33 W34 W100 W102 W127 R13 R15 · detail W159 W184 W215 W228 W229 V33 R16

### Focus

Every control works with the keyboard and shows a 2 px `--focus` outline that is distinct from selection.

- Opening moves focus inside: to the first field, or to Cancel in a [confirmation](#confirm). A small card that is only read leaves focus on its trigger. A menu opened by keyboard focuses its first item.
- Closing returns focus to the opener, or to the nearest control that survived. Rerendering never loses it.
- Escape closes the innermost thing only: suggestion, menu, dialog, drawer, then pane.
- Tab stays inside an open dialog.

Decisions: detail W84 W90 W152 W207 W219 W226 V06

### Name

Every control has an accessible name that includes its visible label and names its object: *Remove holiday.png*. A badge that acts, such as LIVE, is named for the action. Icon buttons have the same text as a tooltip. State goes in `aria-pressed`, `aria-expanded` or `aria-checked`, not only in the name. A shortened label, a truncated name and a hidden reading keep their full text here. Say each thing once.

### Keys

Enter sends, Shift+Enter starts a line, Escape backs out. While someone composes text with an input method, keys belong to it. An open suggestion list takes Enter first.

- Shortcut hints follow the user's preference and appear only for a physical keyboard. On a phone, keyboard tools appear after the first physical keypress.
- A hint is decoration: the shortcut works without it, and `aria-keyshortcuts` carries it.
- Labels and `aria-keyshortcuts` come from [shortcuts.mjs](../../src/browser/shortcuts.mjs), never from the markup: *Ctrl* and *Alt* on Windows, *Cmd* and *Option* on a Mac.

Decisions: W99 · detail W211 W219 W225 W226 W231 W243 R20 · exception R19

### Permission

Ask the system for access only after the user presses something that needs it, with one line that says why.

- If refused, keep the task open, show the steps for this system and offer the action again.
- On return, check again and show the next step. Never resume by itself.
- Offer installation or notifications once after a successful send or the end of a connected call. Keep **Not now** and the option in Settings.

Decisions: W174 W189 · detail W169 W177 W210 W217 W222 W227 W236 W237 V31 V32

## Journeys

### Call

A call ends only by leaving, quitting, signing out or losing it. Minimising, locking and browsing other channels leave it running, and the mic as it was. So does closing the window in the apps, when closing goes to the tray or the menu bar. The first time that happens during a call, say that it continues, what the mic is doing and whether a share is still on. In a browser, closing the page ends the call. A person speaks and streams in one channel, and can watch others. When a call was lost to sleep on a Mac, offer *Rejoin muted* with the room's name and the current output. No client rejoins by itself.

Decisions: W57 W192 · detail W106 W165 W194 W206 W212 W213

### Mic

One set of checks for every way to turn on a mic: button, command, shortcut, headset key and menu.

- Only an explicit *turn on* or a join starts capture. The first join on a device asks once: with mic or Listen only. Later joins use that choice, and the room’s menu offers the other.
- A moderator mute keeps the mic off. Queue nothing. In a connected microphone call pressing the mic while deafened undeafens and unmutes. Undeafening alone restores the earlier mute. Listen only still requires microphone activation.
- A lost mic means *Listen only*, with a named replacement to turn on. Never switch quietly.
- The crossed mic in a neutral colour is the action to turn it on. Play the mic-on sound once, after it works.
- A hidden browser page never turns on a mic.
- Turning on the mic from *Listen only* clears an earlier self-mute once it works. A join, a reconnect or a failure never clears it.

Decisions: W127 W135 W181 W192 W238 V22 V25 V26 · detail W167 W194 W197 W206 W231 V04 V20 V21 V23 V24 V27 V28 V33

### Device

Choosing a device never starts sound or capture. Losing the headphones pauses sound and offers the last speakers by name. Audio never moves to speakers by itself. A headset can restore its own setup after the user opted in for it, with Undo. If a second such headset returns while the first is in use, stay on the first and offer the switch. If only its output returns, the mic stays off. Two devices with one name are different until the user says otherwise. Where the system controls the route, say so and point there.

Decisions: W123 W126 W129 W131 W135 W238 · detail W124 W125 W128 W130 W132 W133 W182 W208 W225 W236

### Mic test

A test is private and says so. In a call, mute first and stay muted afterwards. Recording starts from its own button, stays in memory and is gone when the test closes. Playback needs Play. A quiet take is kept and can be played. A take cut short by a lost mic is discarded. Compare versions only when both are real. Changes are a preview until *Use this level*.

Decisions: W138 W146 W154 W155 W156 W160 W162 · detail W134 W157 W158 W159 W208 V05

### Levels

A listening level changes what this person hears, on this device, and nothing else. *Microphone volume* and *Soundboard volume* are separate, because others hear them. The same level shows the same value everywhere it appears. When Noise lowers something for a moment, the slider stays and the effective level is shown beneath it. A saved level offers *Use default* with the number.

Decisions: W150 · detail W147 W148 W149 W151 W152 W153 W161 W205 W208 W210 W216 W223 V10

### Watch

Two streams at most. A third asks which one to replace, and both keep playing until the choice is made. Check that the device can play it before stopping anything. Start a playable lower version when 4K may stutter. Offer 4K through the quality chip. Warn before starting when only the heavy version is available. If the new stream fails, restore the old one once. If the viewer cancels, leave the place free.

Decisions: W32 W34 W35 W36 · detail W30 W31 W88 W200 W221

### Share

Choosing a source starts the share. A short summary names the room, the source and the sound, with **Change** and **Stop**. Ask first only when sound would reach wider than the chosen source. Cancelling the picker sends nothing. *Stop sharing* ends picture and sound and leaves the call and the mic. If the shared window closes, the share ends. Changing the source works the same way.

Decisions: W173 W239 · detail W91 W166 W168 W203 W204 W220 W222 W233

### Share audio

Shared sound never becomes wider than what was chosen. One app stays one app. All-computer sound always shows its warning, never includes Noise itself, and is not offered where that cannot be guaranteed. Keep the note that one app can include its other windows and tabs behind the information button beside Audio. On a Mac, a whole screen starts without sound. If the sound fails, the picture goes on with *Sharing video only*, the reason and a way to change it. Silence, *Off* and a deliberate mute never show that notice. Muting stream audio is separate from the mic and survives a change of source.

Decisions: W140 W144 W239 · detail W141 W142 W143 W169 W186 W188 W190 W220 W230

### Share pause

*Desktop apps.* Minimising a shared window pauses picture and sound, except for recognised games. On Mac the exception and following a launcher require existing Screen Recording permission. Following never asks for it. Locking always pauses. A Mac window change pauses while choosing. Viewers stay connected and see the person's avatar, name and a paused message, never the last frame, the window title or the app's name. Only *Resume* starts it again, for the same source.

Decisions: W170 W187 W193 · detail W171 W172 W204

### Session

Sign-in shows which server it is for. An invite asks for a name and offers **Join**, with one Sign in link; the picture is folded, and the key, version, expiry and uses wait behind the information button. Somebody already signed in gets Join without a name. An expired invite and a changed key stay in full view and block. See the [invite page](index.html#invite-page-trial). A password sign-in lasts seven days, whatever the activity. When it ends, stop capture, say what stopped, and ask for the password over the read-only workspace. Offer password recovery in the prompt. The same verified account gets its drafts and place back. Another account gets none of it. A changed server identity blocks, and is never a warning to click past.

Decisions: W100 W102 W109 W120 W183 · detail W101 W108 W184 W185 W201 W229 W234 W241

### Identity

Accounts are separate per server. A matching name proves nothing. Linking an account to a *Noise ID* is opt-in for each server. Moving a direct message to a shared server needs both people, and they count as contacts only after each has sent the other an ordinary message. Passphrases and private keys never enter a server's page. Say what others can see before it is shared, and give a local switch for content that contacts other sites.

Decisions: W113 W114 W115 · detail W118 W119 W228 W229 W241

### Notify

One event gives one alert. By default a notification says who and where, without message text. Stricter system settings win. On a Mac, hold Noise's own banners while a whole screen is shared. Sounds have their own level and choices. Muting one kind leaves the others alone.

Show **Phone notifications** only where this server and phone can deliver them. Keep the last known state during an outage. Focused activity in Noise keeps the phone quiet. A tap opens the conversation or room and leaves joining voice to the listener.

Decisions: W174 W175 W176 · detail W116 W161 W207 W227 W237

### Update

Offer the version, what changed, *Later* and *Skip this version*. Wait until calls and shares have ended. Nothing installs because a window closed or Noise quit. A quiet dot in Settings remains.

Decisions: W97 W178 W179 · detail W235

### Native

*Tray, Mac menu bar, native menus and pickers.* They are another view of the same call. Use the same names, order, checks and states as the window. Show the state in words as well as in the icon: muted and deafened win over speaking. Follow the system's own look for menus, pickers and window buttons. The Mac in-game overlay stays hidden while reviewing or sharing a whole display, even during a pause.

Decisions: detail W106 W163 W164 W165 W166 W167 W172 W180 W202 W204 W230 W231 W232 W233 W234 W235 W236 W245

## Words

Short, plain and specific. Sentence case everywhere. Talk to the reader as *you* and name the thing. No exclamation marks, no *please*, no *successfully*, no *OK* as a button.

| Write | For | Not |
| --- | --- | --- |
| **Can’t** | Something not possible now: *Can’t reach the server.* | Unable to, Cannot |
| **Couldn’t** | An attempt that failed: *Couldn’t save this theme.* | Could not, Failed to |
| **Try again** | At the end of an error, and to repeat a permission or a device | Please try again |
| **Retry** | A button that repeats a failed send or load | Resend |
| **server** | The community and the service behind it | host |
| **host** | The computer or the person that runs a server: *Host a server* | |
| **mic** | Buttons, states and sentences | |
| **Microphone** | The name of the setting, the device and the permission, and full accessible names | |
| **Push-to-talk** | The input mode and its key | Push to talk, PTT |
| **Listen only** | The mode. *Listening only* for the state you are in | Muted |
| **Go live**, **Stop sharing**, **Stop watching** | Start and end a share, end watching | Stream, End, Close |
| **Leave** | End your part in a call or a server | Hang up, Disconnect |
| **Sign in**, **Sign out** | Accounts | Log in |
| **Remove**, **Delete**, **Discard**, **Forget** | From a list, for everyone, unsent work, a remembered choice | |
| **Not now**, **Later**, **Dismiss**, **Cancel** | A one-time offer, an update, a notice, a dialog | No thanks |
| **Settings › Voice & video** | A path | → or > |
| **emoji** | One and many | emojis |

- Punctuate with ’ “ ” and …. No full stop after a button, title or label. Full stops in sentences.
- *One reason, one remedy*: “Can’t reach the server. Check your connection and try again.”
- Use the reader's locale for dates and times, without seconds. Write out singular and plural: *1 message*, *2 messages*.
- Numbers keep their unit: *80%*, *1080p60*, *−60 dB*.

## Platforms

Start from the shared rules. Only these things change.

| Where | What changes |
| --- | --- |
| **Windows app** | Leave the caption area free. Closing goes to the tray and keeps the call. System shortcuts, tray and the native picker are available. Sign-in is stored by the app. Sharing pauses with the window and the lock. |
| **Mac app** | *Cmd* for *Ctrl*. The menu bar carries the call. The system picker chooses the source and starts the share. Sign-in is in Keychain. Sharing pauses with the window and the lock. |
| **Browser** | The browser owns some routes, permissions and pickers. Say so and point to them. Remembering a sign-in is opt-in, except in the installed web app. No action from a hidden page. |
| **Desktop with touch** | The desktop layout and density, with 44 px tap areas and 20 px slider handles. Return adds a line while editing a sent message. |
| **Phone** | One column, bottom sheets, safe areas. Return sends a new message and adds a line in an edit. No keyboard tools until a keyboard is used. |

- **The same control does the same thing everywhere.** If a platform gets there another way, keep the name and the result.
- **Hide what can never work on this device.** Disable what is unavailable for now, and say why.
- **Ask the device, not the window.** Offer a download, a capability or a permission by what the system can do, never by layout width.
- **Name the right place:** *this Mac*, *this PC*, *this browser*. An app is never *the browser*. Point to the settings that really hold the permission.
- A missing feature is a feature request, not a design exception.

## Exceptions

Only these depart from a rule. Do not copy them to another surface.

| Entry | Departs from | Only here |
| --- | --- | --- |
| W18 | [composer](#composer) | Reply tools move below the draft in a narrow docked thread on touch |
| W25, W26 | [touch](#touch) | Docked channel and voice-participant rows stay 30 px on touch |
| W48 | [align](#align) | The sidebar's server icon starts at 14 px to centre on the icon column |
| R19 | [keys](#keys) | Return adds a line while editing a sent message on touch |

## Review

1. Reproduce the case with synthetic content. Capture the same component, size, scale, scroll position and theme before and after. Keep private conversations, server details and credentials out.
2. Show the comparison in the conversation or pull request. Mark the changed edge when the difference is small.
3. Try Dark, Paper and Contrast, the smallest window, the native window buttons, keyboard only, touch, a long name and 150% scaling, wherever they apply.
4. Put a new reusable pattern in the [library](index.html) and add a check for it. Keep alternatives in the library, labelled as trials.
5. Say what you checked on a real device, in emulation and only by reading.

## Verification

The checks compare the app, the library and this page. They catch raw values where a token exists, one-off buttons and dialogs, missing names and focus, unknown rule names or decision IDs, and wording outside the table. [css-baseline.json](css-baseline.json) counts the literals that are left per file. Lower it when you remove some. Never raise it without a reason in the pull request.

Run from the checkout root. Browser checks use throwaway profiles. Set `NOISE_DESIGN_SHOTS` to an output directory for Dark and Paper captures of the library.

```powershell
node --test scripts/test-design-system.mjs
node scripts/check-theme-contrast.mjs
node scripts/browser/design-system.mjs
node scripts/browser/foundations.mjs
cargo build --offline --locked --bin noise-server -j 2
$bin = (Resolve-Path target/debug/noise-server.exe).Path
$env:NOISE_TEST_BROWSER_SOFTWARE = '1'
node scripts/browser/consistency.mjs --binary $bin
node scripts/test-rc10-ui.mjs $bin
node scripts/browser/mobile.mjs --binary $bin --only targets
node scripts/browser/voice-transfer.mjs --binary $bin
node --test scripts/test-desktop-sheet.mjs
node scripts/ui-shots.mjs --no-mockup --binary $bin --out results/design-review --only join,settings
```

For chat, run the last command separately for `--only chat-1240` and `--only chat-phone`. A shared call can leave a temporary transfer notice in the next scene. The unit and browser suites in [test-rc-client.ps1](../../scripts/test-rc-client.ps1) include the design checks.
