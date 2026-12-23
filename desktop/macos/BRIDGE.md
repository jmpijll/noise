# Mac host integration

Each saved server has its own main-frame WebKit bridge and MacServices instance. Calls use `window.noiseMac.request(method, payload)` and return a promise. Events arrive as `noise-mac` on window, with a typed detail object. The host checks the origin and document. Starting capture, granting notification access, installing an update and enabling a global shortcut also require a recent action on the visible page.

## Sessions and calls

Both server entry buttons call openLauncher. The native launcher and title bar own the server list.

- The four session methods on `window.__noiseDesktop` are saveSession, loadSession, clearSession and discardExpiredSession. A save returning false lasts for this launch only. A rejected load offers Keychain recovery. A clear returning 'launch' leaves the saved entry untouched.
- signedIn and sessionExpired update the server lock. clearMedia stops sharing. callState sends connection, room, voice status, device lists and current device identifiers. A disconnected state clears the call. Device IDs are opaque and change with the list.
- Native action events carry toggle-mute, toggle-deafen, leave-call, share, devices, select-input or select-output. The page rechecks the call and device before switching. sleep and wake events govern the muted rejoin offer. Lock pauses capture while preserving call audio.
- notificationState, requestNotifications, notificationsOff and notify handle banners. Suppress DM and invitation banners on every server while sharing a display. hotkey and getHotkey manage the user-selected shortcut scope. checkUpdate and installUpdate handle explicit, verified updates.

## Sharing

- shareStart takes startId (UUID), channel, room, track, audioTrack, session, pin, fps, resolution, kbps and an optional codec preference. It returns shareId when the picker opens. Only native code sees the picker catalog and private preview. Native code obtains the relay address directly from the authenticated presence response. The live event carries the actual wire codec (`h264` or `h265`).
- The origin-bound bridge exposes `av1HardwareDecode` and `hevcHardwareDecode` as read-only VideoToolbox capabilities. The web client also checks the receive offer in WebKit. Neither flag is an encoder or live playback statistic.
- shareChange requires startId, sourceRevision and change. Supported actions are source, audio, quality, review, mute, resume, restoreAudio and dismiss. Mute also checks the previous muted state. shareStop requires startId.
- Share events identify startId and shareId. Live and paused events carry sourceRevision, canResume, screen, audio, muted and quality readings. Ended, cancelled and error retire the transaction. Ignore stale events after a switch.
- The native transaction posts set_publication, set_paused and end_publication for its own track and generation. Only generic Window and Screen titles reach the server. Pause stops local delivery immediately, before the HTTP acknowledgement. Resume keeps the publication and requests a fresh keyframe.
