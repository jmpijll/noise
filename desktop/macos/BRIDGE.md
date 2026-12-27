# Mac host integration

Each saved server has its own main-frame WebKit bridge and MacServices instance. Calls use `window.noiseMac.request(method, payload)` and return a promise. Events arrive as `noise-mac` on window, with a typed detail object. `window.noiseMac.features` is a frozen array of supported capabilities (`['servers', 'voiceKey', 'liveInputSwitch']`). The host checks the origin and document. Starting capture, granting notification access, installing an update, opening another server, switching a live microphone, pressing a cross-server voice key and enabling a global shortcut also require a recent action on the visible page.

## Sessions, servers and calls

Both server entry buttons call `openLauncher`. The native launcher, title bar and menu bar own the server list. On sign-in, supply the public server label with `request("signedIn", {serverName})`. Guests send `{guestMemberId, serverName}`. This optional string updates only the caller’s saved origin. Noise ignores values over 1,024 UTF-8 bytes, strips line and directional controls and keeps up to 80 characters. An empty label restores the host. Omitting it preserves the previous name or host.

- The four session methods on `window.__noiseDesktop` are saveSession, loadSession, clearSession and discardExpiredSession. A save returning false lasts for this launch only. A clear returning 'launch' leaves the saved entry untouched.
- Use `loadSession()` or `loadSession(false)` on startup, including at login. If the silent read fails, keep the password fallback. Pass `loadSession(true)` only from Retry Keychain. The underlying `request("loadSession", {retry:true})` consumes a fresh action on the focused, shown, signed-out page of an unlocked Mac. An empty object also means silent.
- `servers` returns `[{ origin, name, dms, mentions, voice, sharing }]` for saved servers; a `{ type: 'servers', servers }` event follows each change. No other server data is exposed.
- `openServer` takes `{ url }` (including `#c=`, `#m=`, `#dms`, `#dm-home=` or voice-room invite `#<pin>.<token>~<room>`) only for a saved server, from the visible page with a user action. `removeServer` takes `{ origin }` only for the calling page’s own origin. `reportUnread` takes `{ dms, mentions }` (optional `unread` boolean) with non-negative bounded counts, updating the title bar, menu bar and Dock badge.
- `signedIn` and `sessionExpired` update the server lock. `callState` sends connection, room, voice status, device lists and current device identifiers. Send `busy:true` during a join or reconnect, even with `connected:false`. Omit it or send `false` when the attempt ends. Busy blocks update installation. Only `connected:true` claims voice ownership. A disconnected report clears the live call fields. Device IDs are opaque and change with the list.
- A removed server's page can finish leaving its own call. It cannot take voice ownership. A pending `loadSession` returns null if the server registration or page changed during the read.
- `voiceKey` accepts `{ action: 'toggle-mute' | 'toggle-deafen' }` or `{ ptt: true | false }` from the front page and forwards them to the active voice server (`toggle-mute`/`toggle-deafen` as `action` events; `ptt` as the tagged `ptt` event described under global shortcuts, only when that page reports a `pttId`). Pressing requires focus and a real key press seen by AppKit (a click does not count); releasing needs no user action and is also sent automatically when the window loses focus, the page changes, the Mac locks/sleeps or the call ends.
- `switchLiveInput` takes `{ id }` (opaque ID from the latest `callState.inputs`) from the front page with a user action on an unlocked Mac, rechecks that this page owns voice and the microphone is live, and resolves `true` before the page performs its live input switch (W197).
- Native `action` events carry `toggle-mute`, `toggle-deafen`, `leave-call`, `share`, `devices`, `settings`, `select-input` or `select-output`. The page rechecks the call and device before switching. `{ type: 'voice-moved', from }` tells the new voice page which server’s call ended. `sleep` and `wake` events govern the muted rejoin offer. Lock pauses capture while preserving call audio.
- `notificationState`, `requestNotifications`, `notificationsOff` and `notify` handle banners. Suppress DM and invitation banners on every server while sharing a display. `hotkey` and `getHotkey` manage the user-selected shortcut scope. `checkUpdate` and `installUpdate` handle explicit, verified updates.

## Offline launch

The Mac prepares the static client after a saved HTTPS sign-in. It verifies the pinned account first, then downloads and hashes the public shell. An AES-GCM key stays in the existing local sign-in item. Only public client files and their manifest and policy go in the encrypted file for that origin and pin. No account data, API responses or session headers are cached with them.

Only an unredirected network failure before any response for the exact `/client/` page can use this copy. WebKit loads a simulated HTTPS response on the original origin, with the original IndexedDB and bridge. Certificate errors, invitations, HTTP replies and cancellations never use it. The next navigation goes to the network. A refused account, changed pin, sign-out, expiry or server removal invalidates the copy.

For the page, look for `offlineClient` in `window.noiseMac.features`.

- When the server announces a different build, call `window.__noiseDesktop?.cacheOfflineClient?.(next.build)?.catch(() => {})` on Mac too. The argument is exactly 16 lowercase hex digits. The underlying request is `request("cacheOfflineClient", {build})`. An unlocked, registered main document can send this hint in the background. The promise resolves to `true` for accepted hints, including duplicates. The host chooses the addresses and independently verifies the current build.
- In the `noise-mac` event handler, pass `{type:"retryConnection"}` to the same guarded `tryOnline(false)` used by the online event. The host sends bounded retry hints to a responsive saved page. After a watchdog stall without live media, the host reloads from the network and can fall back to the saved copy as on startup. Keep the existing page rules for locks, session expiry, history visibility, reconnect, outbox delivery and update offers. No forced reload or new UI is needed.

## Game overlay

Check `window.noiseMac.features.includes('gameOverlay')`. The corner is shared across servers on this Mac.

- `request('gameOverlay', {})` returns the saved string, initially `off`. Set it with `request('gameOverlay', { corner })` using `off`, `top-left`, `top-right`, `bottom-left` or `bottom-right`. A write requires the shown page, an unlocked Mac and a fresh user action. It returns the saved string and sends all pages a `noise-mac` event with `{ type: 'gameOverlay', corner }`.
- Only the signed-in page with the connected call can send `request('reportGameOverlay', { members })`, even in the background. Send changes and a heartbeat every five seconds while enabled. An empty array clears the overlay. A successful request returns `true` regardless of foreground activity.
- Send up to eight rows with unique positive JS safe integer `id`, nonblank `name` (up to 48 Unicode scalars, no controls, bidi controls or line breaks), and boolean `muted` and `speaking`. Mute wins. Optional `avatar` is standard padded base64 of 32 × 32 straight RGBA pixels in row order. Omit to reuse by ID, send `""` to clear. Refresh portraits on heartbeats.
- After 16 seconds without a valid report, on lock, sleep, call loss or Off, the Mac drops all rows and stops checking the foreground. A new report is required to restart. Game detection stays local. The panel stays hidden while Noise reviews or shares a whole display, including pauses. The picker excludes Noise from window and app choices.

## Sharing

Check `window.noiseMac.features.includes("shareOnPick")`. From a fresh click on the visible, unlocked page, send the usual start fields with `shareOnPick: true` when supported.

```js
const mac = window.noiseMac;
const startId = crypto.randomUUID();
const direct = mac.features.includes("shareOnPick");
const {shareId} = await mac.request("shareStart", {
  startId, channel, room, track, audioTrack, session, pin, fps, resolution, kbps,
  ...(direct ? {shareOnPick: true} : {})
});
```

- `codec` is optional. `shareOnPick` and `includeAudio` are optional JSON booleans. Missing or false `shareOnPick` keeps the native Go live and Switch source review. No second page request is needed in either mode.
- `{shareId}` means the picker opened. Queue early `noise-mac` events for this `startId` until the reply. Accept only `detail.type === "share"` with matching `startId` and `shareId`. A verified choice starts the direct flow. There is no capture, preview or publication before the initial choice. The Mac rechecks the source before publishing.
- Show the summary on `state: "live"` or `"paused"`. Use `title` (owner app or generic label), `screen`, `audio` (`"off"`, `"app"` or `"system"`), `muted`, `canResume`, optional `audioWarning`, `restoreApp` and `message`. Quality fields include `codec` (`"h264"` or `"h265"`), `fps`, `resolution`, `kbps` and `metrics`. Only generic Window and Screen names reach the server.
- Change calls `request("shareChange", {startId, sourceRevision, change:"source"})`. Use the latest positive integer `sourceRevision`. It starts at 1 on commit, advances on a new live source including a verified game move, and stays unchanged on resume, cancelled or failed picks. Ignore older revisions. A switch pauses the old source first. A failed or cancelled switch leaves it paused if still available. Offer Resume only with `canResume`.
- Stop calls `request("shareStop", {startId})`, even while picking. No revision is needed. The first picker’s cancellation ends with `"cancelled"`. A closed source during startup fails the start. Retire on `"ended"`, `"cancelled"` or `"error"`. Start again with a fresh UUID.
- Each window pick defaults to its owner app’s sound, including other windows and tabs. Send `includeAudio:false` for silent window picks. Displays always start silent. There is no remembered per-app question. `change:"audio"` requires native confirmation before adding a separate app. This WebKit host withholds All Mac audio. A verified game move keeps the selected window-audio policy and mute. Failed sound leaves video running, without a wider fallback.
- Other `shareChange` actions are `"preview"` (see `sharePreview` below), `"quality"`, `"review"` (opens quality), `"mute"` (also send the previous boolean `muted`), `"resume"`, `"restoreAudio"` (explicitly accept the offered app) and `"dismiss"`. All require the visible unlocked page and current IDs. All except review and dismiss require a fresh action. Change and Stop acknowledge with `true`. Follow events for the outcome.
- The Mac obtains the relay address from authenticated presence and posts `set_publication`, `set_paused` and `end_publication` for its own track and generation. Pause stops local delivery immediately, before the HTTP acknowledgement.
- The origin-bound bridge exposes `av1HardwareDecode` and `hevcHardwareDecode` as read-only VideoToolbox capabilities. The web client also checks the receive offer in WebKit. Neither flag is an encoder or live playback statistic.

## Voice shortcuts

`voiceHotkeys` adds `action` to `getHotkey` and `hotkey` (omit for `mute`, or use `deafen` or `ptt`). Read with `{action}`, write with `{action,key,modifiers,global}`. Both return `{key,modifiers,global}`. Refetch on `{type:"hotkey",action}`. A write needs the shown unlocked page, plus a user action for global use. Rebinding should clear global use. Keep the existing in-page shortcuts when Noise handles the key. Mute defaults to Command-Shift-M in Noise.

Use KeyboardEvent.code and lower-case control, option, shift, command. Clear with an empty key. A global key needs Command, Control or Option unless F1–F20. No bare modifiers, mouse buttons, media keys or system-reserved combinations. Report conflicts beside the recorder. Global mute and deafen emit the existing actions.

Global shortcuts and cross-server `voiceKey({ptt:true|false})` share one bounded hold. The host releases it when the source visit ends or stalls, even without a key-up. For both, add `pttId` to callState, a fresh lowercase UUID per connected push-to-talk call, absent outside that mode. Consume `{type:"ptt",pttId,pressed,expiresAt}` only for that call. Check the usual mic guards, never start capture, ignore expired presses (Unix milliseconds), clear synchronously on release and expire locally by the deadline (30 seconds maximum). After clearing the host hold synchronously, acknowledge release with event.preventDefault() even if already released. Without that acknowledgement within one second WebKit stops microphone capture. New host presses are dropped until acknowledgement or completion of that stop. They never extend the deadline. Keep this separate from an in-page hold. Do not double-handle the registered combination. A new press after timeout requires a key-up.

## Sharing review and local preview

Direct picks use the saved Show cursor choice for screens, windows and games. The native quality sheet and legacy review can change it and check the server’s streaming preview for decoder and bandwidth warnings.

With `sharePreview`, a click can call `shareChange` with `{startId, sourceRevision, change:"preview"}` for the live share. The same action is in the Sharing menu. The native preview stops sampling when covered or closed and closes on pause, source change, lock or end. The reply is true. There is no frame or new event for the page.

## Guest accounts

With `upgradeGuest`, include `guestMemberId` in `signedIn` only for guests. After the server confirms the upgrade, while that guest is still current, call `upgradeGuest({token,pin,username,memberId})`. Use the original token (1–4096 bytes), 64 hex pin, confirmed name (1–256 UTF-8 bytes, no controls) and same positive safe integer. Never send a password or recovery code. The same guest must stay on the shown, registered, unlocked document through the final check before writing. A switch, lock, sign-out or navigation before that check cancels the upgrade. A completed write updates the same server registration even if the visit then changes. A later sign-out still clears it. Use the returned `{kept,expiresAt}` to arm normal expiry in Unix milliseconds (at most seven days). Remove that token’s guest record after success, update the account hint only when kept, and show the usual launch-only warning for false. No event. A Keychain failure must never hide the recovery code.

## Start at login

With `startAtLogin`, call `startAtLogin({})` when showing the setting. Use `startAtLogin({enabled:true|false})` only from a click or key press. The shown registered page and an unlocked Mac are required. The reply is `off`, `enabled`, `requiresApproval` or `unavailable`. Listen for `{type:"startAtLogin",state}` after a write or a change detected on activation. Show pending approval separately, with the option to turn it off. Leave unavailable disabled. Never write on launch or while rendering the control.

## Room stills

Keep using the server’s existing per-room `voice_preview.set_previews` switch. During a live share the Mac reads `presence.voice_preview.allow_stills` and verifies the root track and generation before each thumbnail. It sends a 320 × 180 JPEG of at most 49,152 bytes via `voice_preview.put_still` about every 20 seconds. The server checks consent and ownership again and expires stale pictures. Pause, lock, source replacement and stop cancel picture work and uploads. No new page method or web upload is needed.

When presence advertises `voice_preview.source_revisions: true`, each `put_still` includes `source`, starting at zero per track and generation. On a committed source change (including game handover), the Mac increments this number, cancels old work and immediately sends `voice_preview` with `{op:"still_source",channel,track,generation,source}`. The server clears the old picture and rejects lower revisions. The Mac waits for confirmation before uploading new pixels. Resume keeps the same number. This counter is separate from the page's one-based `sourceRevision`. On older servers the Mac omits both the field and the operation and stops publishing pictures after the first switch until a new publication.

## Release candidates and server hints

With `updateHint`, the shown registered page on an unlocked Mac can call `request("updateHint", {version:"2.4.0-rc.2"})` when its server advertises a newer version. Only canonical x.y.z or x.y.z-rc.N (N = 1–999) is accepted. A stable Mac only checks stable releases. A candidate checks the ten most recent official releases. At most one hint per five minutes across all servers triggers a GitHub check. The result is the same `{version}` as `checkUpdate`, or null for no offer or an ignored hint. Ignore null hints without clearing a previous offer. Supply no URL or metadata. Keep the existing manual check and explicit `installUpdate({version})` flow.

## Noise ID

Look for `noiseId` in `window.noiseMac.features`. These five methods are also on `window.__noiseDesktop`. They require the focused, shown, registered main document on an unlocked Mac. For an account, save the normal `{token,pin,memberId,expiresAt}` session (Unix milliseconds) and report `signedIn`. Neither guests nor a missing session can sign. Identity status, link commits and unlinking use silent Keychain access. Only explicit signing, backup and restore can prompt for Noise ID access. Both sign methods consume a fresh click or key press and require a native confirmation with Cancel as the default. Changing the page, session or pin invalidates that approval.

- `getIdentityStatus({memberId?})` returns `{available:true,bound:false,origin}` unless this account is linked here. A bound result sets `bound:true` and adds `serverPin,memberId,publicKey,fingerprint`.
- `signIdentityBind({origin?,serverPin,memberId,accountLabel,challenge,expiresAt?,replace?,deferCommit?})` returns `{publicKey,fingerprint,serverPin,origin,memberId,challenge,issuedAt,signature,pendingCommit}`. Use the server challenge and Unix seconds here. The deadline must be in the next hour. Both flags default to false. Use `replace:true` only after agreeing to replace a different account. Use `deferCommit:true` to wait for the host to accept the link.
- `commitIdentityBinding(proof)` takes the above eight proof fields without `pendingCommit` in camelCase or snake_case, exactly as signed. Submit once in the same visit, before the challenge or five minutes expire. A successful reply has `committed:true,bound:true,origin,serverPin,memberId,publicKey,fingerprint`.
- `signDmRoute({action,memberId,peerPublicKey,peerFingerprint,peerLabel?,pairId,canonicalServerPin,canonicalChannelId,epoch,proposerSignature?})` uses this server as home. Use `propose` without a signature or `accept` with the peer’s exact signature. A proposal can advance a conflicting epoch. Use the returned `{action,pairId,publicKey,fingerprint,canonicalServerPin,canonicalChannelId,epoch,signature}` unchanged.
- `clearIdentityBinding({})` returns true. It removes this origin’s link and pending proof, preserving the key and replay history. Removing a server or signing out also unlinks it. Session expiry alone leaves its link intact.

IDs and epochs are positive safe integers. Labels are 1–80 Unicode scalars after trimming, without controls, bidi controls or line breaks. Pins, pair IDs and fingerprints are 64 hex digits. Keys and challenges are 32 bytes, signatures 64, in unpadded base64url. The native launcher’s `getLocalIdentity()` reads `{exists:false}` or `{exists:true,publicKey,fingerprint}` without creating a key. The launcher’s Noise ID row opens native backup and restore sheets using the same encrypted v1 files as Windows. If the sheet closes during a successful replacement, the launcher shows the restore confirmation on the next opening in this run. Server pages have no backup method, feature flag or access to passphrases, files or restore tokens.
