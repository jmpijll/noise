# Noise design decisions

Every interface choice made with the maintainer, with its reason, measurements and checks. The [design system](README.md) holds the general rules drawn from them. Start there for ordinary work. Come here for the exact detail of one surface, or to see why a rule exists.

- **Find one.** Search this page for an ID such as `W103`, or for a word in the index. Each ID links to its entry.
- **Role.** *Rule*: the general rule was drawn from it. The entry keeps the reason and the exact conditions. *Detail*: the rule applies, and the entry adds measurements or steps for its own surface. *Exception*: the entry deliberately departs from the rule, only where it says. *Refined by*: a later decision changed part of it.
- **Which one applies?** The latest entry wins for the case it names. [Clarifications](#clarifications) settle the overlaps. Everything outside an entry's stated scope follows the general rule.
- **Add, do not rewrite.** Leave the text of a settled entry alone. Record a changed choice as a new entry with the next free ID, and mark the old one as refined.
- **What shipped?** An entry records design intent. Compare the [2.3.0 client](https://github.com/jmpijll/noise/tree/v2.3.0/src/browser) and [Windows shell](https://github.com/jmpijll/noise/tree/v2.3.0/src/desktop) for the release baseline.

The comparisons behind each choice stay in the [component library](index.html) and the [quickfire pages](quickfire/). They label the selected option. The other options are trials and never describe the app.

## Index

After changing the Rules or Role column, run `node scripts/design-rules.mjs --write` to refresh the citations in the design system.

| ID | Decision | Choice | Rules | Role |
| --- | --- | --- | --- | --- |
| [W01](#w01) | A heading for every docked pane | Option C | [panes](README.md#panes) [align](README.md#align) [caption](README.md#caption) | Detail |
| [W02](#w02) | First member group level with Jump | Option A | [align](README.md#align) [panes](README.md#panes) | Detail |
| [W03](#w03) | Members content starts at 16 px | Option A | [align](README.md#align) | Detail |
| [W04](#w04) | Sidebar content columns at 16, 32 and 40 px | Option A | [align](README.md#align) | Detail |
| [W05](#w05) | Typing indicator on the message columns | Option B | [align](README.md#align) | Detail |
| [W06](#w06) | Current channel and unread markers | Option B | [rows](README.md#rows) | Detail |
| [W07](#w07) | Channels docked, Members a drawer at 820–1099 px | Option A | [panes](README.md#panes) | Detail |
| [W08](#w08) | Search label folds to its icon | Option B | [fit](README.md#fit) | Detail |
| [W09](#w09) | Search query below the results heading | Option C | [panes](README.md#panes) | Detail |
| [W10](#w10) | Search beside chat from 997 px | Option B | [panes](README.md#panes) | Detail |
| [W11](#w11) | Opening message scrolls with the thread | Option C | [panes](README.md#panes) | Detail |
| [W12](#w12) | Reply tools level with the chat tools | Option B | [align](README.md#align) | Detail |
| [W13](#w13) | Reply box inset and text start | Option C | [align](README.md#align) | Detail |
| [W14](#w14) | Search borrows width, never the saved preference | Option B | [panes](README.md#panes) | Detail |
| [W15](#w15) | Reply tools fold into More | Option B | [fit](README.md#fit) | Detail |
| [W16](#w16) | Send stays visible on touch | Option B | [composer](README.md#composer) [still](README.md#still) | Detail |
| [W17](#w17) | Thread Send target | Option C | [touch](README.md#touch) | Detail |
| [W18](#w18) | Reply tools move below a narrow draft | Option B | [composer](README.md#composer) | Exception |
| [W19](#w19) | Chat composer targets and hints | Option C | [touch](README.md#touch) [fit](README.md#fit) | Detail |
| [W20](#w20) | Compact outlines inside thread targets | Option B | [touch](README.md#touch) | Detail |
| [W21](#w21) | Profile strip targets meet | Option B | [touch](README.md#touch) | Detail |
| [W22](#w22) | Name and status behind the avatar when narrow | Option A | [menu](README.md#menu) | Detail |
| [W23](#w23) | Sidebar call action targets | Option B | [touch](README.md#touch) | Detail |
| [W24](#w24) | Return to call and connection details targets | Option B | [touch](README.md#touch) | Detail |
| [W25](#w25) | 30 px channel rows on touch | Option A | [touch](README.md#touch) | Exception |
| [W26](#w26) | 30 px voice participant rows on touch | Option B | [touch](README.md#touch) | Exception |
| [W27](#w27) | Name opens the profile, LIVE watches | Option B | [rows](README.md#rows) | Detail |
| [W28](#w28) | Available stream badge | Option A | [state-mark](README.md#state-mark) | Detail |
| [W29](#w29) | Watched stream badge | Option C | [state-mark](README.md#state-mark) | Detail |
| [W30](#w30) | Badge at the two-stream limit | Options B + C | [state-mark](README.md#state-mark) [watch](README.md#watch) | Detail, refined by W200 |
| [W31](#w31) | Choose which stream to replace | Option C | [watch](README.md#watch) [recheck](README.md#recheck) [confirm](README.md#confirm) | Detail, refined by W200 |
| [W32](#w32) | Restore the previous stream once after a failure | Option C | [recover](README.md#recover) [watch](README.md#watch) | Rule |
| [W33](#w33) | Cancelling a switch frees the slot | Option A | [recover](README.md#recover) | Rule |
| [W34](#w34) | Explain an unplayable stream and restore | Option B | [recover](README.md#recover) [watch](README.md#watch) | Rule |
| [W35](#w35) | Offer the lower resolution first | Option B | [watch](README.md#watch) [deliberate](README.md#deliberate) | Rule |
| [W36](#w36) | Warn before a 4K stream that may stutter | Option B | [watch](README.md#watch) | Rule |
| [W37](#w37) | A late option appears without moving others | Option B | [still](README.md#still) [status](README.md#status) | Rule |
| [W38](#w38) | An expired option becomes an explanation | Option B | [recheck](README.md#recheck) [still](README.md#still) | Rule |
| [W39](#w39) | Channel header targets | Option B | [touch](README.md#touch) [caption](README.md#caption) | Detail |
| [W40](#w40) | Order in which header tools expand | Option B | [fit](README.md#fit) | Detail |
| [W41](#w41) | When the topic is shown | Option B | [fit](README.md#fit) | Detail |
| [W42](#w42) | Full topic behind the channel name | Option C | [menu](README.md#menu) | Detail |
| [W43](#w43) | Drag space before the chat tools | Option B | [caption](README.md#caption) | Detail |
| [W44](#w44) | Server menu and Invite targets | Option B | [touch](README.md#touch) | Detail |
| [W45](#w45) | Server icon hidden in a narrow header | Option C | [fit](README.md#fit) | Detail |
| [W46](#w46) | Jump target | Option B | [touch](README.md#touch) | Detail |
| [W47](#w47) | Jump shows its shortcut only when it fits | Option B | [fit](README.md#fit) | Detail |
| [W48](#w48) | Server icon centred on the icon axis | Option B | [align](README.md#align) | Exception |
| [W49](#w49) | Participant avatar aligned with the room name | Option B | [align](README.md#align) | Detail |
| [W50](#w50) | Mute mark before the avatar when narrow (extended by W51) | Option C | [state-mark](README.md#state-mark) | Detail, refined by W51 |
| [W51](#w51) | Mute mark before the avatar at every width | Option B | [state-mark](README.md#state-mark) | Detail |
| [W52](#w52) | Moderator mute mark | Option A | [state-mark](README.md#state-mark) | Detail |
| [W53](#w53) | Unknown mic state stays blank | Option B | [truth](README.md#truth) [state-mark](README.md#state-mark) | Rule |
| [W54](#w54) | Listen only mark on your own row | Option C | [state-mark](README.md#state-mark) | Detail |
| [W55](#w55) | Streaming without joining the call | Option B | [state-mark](README.md#state-mark) [truth](README.md#truth) | Detail |
| [W56](#w56) | Streaming only group in Members | Option C | [rows](README.md#rows) | Detail |
| [W57](#w57) | Call and stream share one channel | Same-channel rule (clarified) | [call](README.md#call) | Rule |
| [W58](#w58) | Mute stays off the Members activity line | Option A | [state-mark](README.md#state-mark) | Detail |
| [W59](#w59) | Activity and mute lines in a profile | Option B | [state-mark](README.md#state-mark) | Detail |
| [W60](#w60) | Profile grows upward | Option B | [still](README.md#still) | Rule |
| [W61](#w61) | Message first, Watch on the right | Option B | [still](README.md#still) [button](README.md#button) | Detail |
| [W62](#w62) | Reveal, then send a voice invitation | Option C | [deliberate](README.md#deliberate) | Rule |
| [W63](#w63) | Invitation retired when the call moves | Option B | [recheck](README.md#recheck) [still](README.md#still) | Rule |
| [W64](#w64) | Invite stays put as Watch comes and goes | Option B | [still](README.md#still) | Detail |
| [W65](#w65) | Profile action targets | Option B | [touch](README.md#touch) | Detail |
| [W66](#w66) | Profile volume rows on touch | Option B | [slider](README.md#slider) [still](README.md#still) | Detail |
| [W67](#w67) | 20 px handle on touch | Option B | [slider](README.md#slider) | Detail |
| [W68](#w68) | Settings volume rows on touch | Option B | [slider](README.md#slider) | Detail |
| [W69](#w69) | Stream volume bar on touch | Option B | [slider](README.md#slider) [fit](README.md#fit) | Detail |
| [W70](#w70) | Playback button targets | Option A | [touch](README.md#touch) [picture](README.md#picture) | Detail |
| [W71](#w71) | Stop watching shortens to Stop, then × | Option B | [fit](README.md#fit) | Detail |
| [W72](#w72) | Playback actions fold into More | Option B | [fit](README.md#fit) [picture](README.md#picture) | Detail |
| [W73](#w73) | Labels hide while Volume needs the space | Option A | [picture](README.md#picture) | Detail |
| [W74](#w74) | Volume bar in a narrow picture | Option B | [slider](README.md#slider) [fit](README.md#fit) | Detail |
| [W75](#w75) | Level shown during adjustment | Option C | [slider](README.md#slider) | Detail |
| [W76](#w76) | Stats inside a short picture | Option B | [picture](README.md#picture) | Detail |
| [W77](#w77) | Stats button closes Stats | Option B | [picture](README.md#picture) [button](README.md#button) | Detail |
| [W78](#w78) | Quality reading opens Stats | Option A | [picture](README.md#picture) | Detail |
| [W79](#w79) | Codec, then frame rate drop from the reading | Option A | [fit](README.md#fit) [truth](README.md#truth) | Detail |
| [W80](#w80) | Connecting state of the quality reading | Option A | [truth](README.md#truth) [still](README.md#still) | Rule |
| [W81](#w81) | Volume on the audible stream | Option B | [picture](README.md#picture) [slider](README.md#slider) | Detail |
| [W82](#w82) | Paired labels shorten together | Option B | [fit](README.md#fit) | Detail |
| [W83](#w83) | Sliders icon for the second volume control | Option B | [icons](README.md#icons) | Detail |
| [W84](#w84) | Quality and Stats with two equal streams | Option B | [picture](README.md#picture) [focus](README.md#focus) | Detail |
| [W85](#w85) | Controls on the smaller stream | Option B | [picture](README.md#picture) | Detail |
| [W86](#w86) | Grid and Focus switcher | Option B | [picture](README.md#picture) [fit](README.md#fit) | Detail |
| [W87](#w87) | Switcher names follow the stream count | Option B | [picture](README.md#picture) [still](README.md#still) | Detail |
| [W88](#w88) | Own preview moves to the people strip | Option B | [picture](README.md#picture) [watch](README.md#watch) | Detail |
| [W89](#w89) | Own preview controls | Option C | [picture](README.md#picture) [touch](README.md#touch) | Detail |
| [W90](#w90) | Room chat beside the stage | Option B | [panes](README.md#panes) [focus](README.md#focus) | Detail |
| [W91](#w91) | Go live sheet | Option C | [dialog](README.md#dialog) [share](README.md#share) | Detail, refined by W239 |
| [W92](#w92) | Mic on a filled phone picture | Option A | [picture](README.md#picture) [phone](README.md#phone) | Detail |
| [W93](#w93) | Pager hides behind Stats and Volume | Option A | [picture](README.md#picture) [phone](README.md#phone) | Detail |
| [W94](#w94) | One-row composer on a short phone | Option A | [composer](README.md#composer) [phone](README.md#phone) | Detail |
| [W95](#w95) | Phone search controls | Option A | [phone](README.md#phone) | Detail |
| [W96](#w96) | Threads and Pinned in bottom sheets | Option B | [phone](README.md#phone) [undo](README.md#undo) | Detail |
| [W97](#w97) | Later, Skip this version and the update dot | Option A | [update](README.md#update) | Rule |
| [W98](#w98) | Undo for key reset and theme deletion | Option A | [undo](README.md#undo) | Rule |
| [W99](#w99) | Keyboard tools wait for a physical key | Option A | [keys](README.md#keys) | Rule |
| [W100](#w100) | Expired invite keeps its routes | Option A | [session](README.md#session) [recover](README.md#recover) | Rule |
| [W101](#w101) | Host identity on every sign-in | Option A | [session](README.md#session) | Detail |
| [W102](#w102) | Sign in again in place | Option A | [session](README.md#session) [recover](README.md#recover) | Rule |
| [W103](#w103) | Role edits save themselves | Option A | [save](README.md#save) [confirm](README.md#confirm) | Rule |
| [W104](#w104) | Cancel focused on irreversible actions | Option A | [confirm](README.md#confirm) | Rule |
| [W105](#w105) | Stream diagnostics card | Option A | [truth](README.md#truth) [settings-row](README.md#settings-row) | Detail |
| [W106](#w106) | Closing to the Windows tray keeps the call | Option B | [call](README.md#call) [native](README.md#native) | Detail |
| [W107](#w107) | Install Noise page on phones | Option B | [phone](README.md#phone) | Detail |
| [W108](#w108) | Remember this device | Option A | [session](README.md#session) | Detail, refined by W201 |
| [W109](#w109) | Say what a lost session stopped | Option A | [session](README.md#session) [status](README.md#status) | Rule |
| [W110](#w110) | One continuous background | Option B | [colour](README.md#colour) | Detail |
| [W111](#w111) | Noise mark on the rail | Option B | [panes](README.md#panes) | Detail |
| [W112](#w112) | Inbox replaces the channel list | Option A | [panes](README.md#panes) | Detail |
| [W113](#w113) | Both people agree on a DM's server | Option A | [identity](README.md#identity) | Rule |
| [W114](#w114) | Noise ID linking is opt-in per server | Option A | [identity](README.md#identity) | Rule |
| [W115](#w115) | Noise ID backup | Option A | [identity](README.md#identity) | Rule |
| [W116](#w116) | Sound default and one alert per invitation | Option A | [notify](README.md#notify) | Detail |
| [W117](#w117) | Rail highlight in the inbox | Option A | [rows](README.md#rows) | Detail |
| [W118](#w118) | When a DM contact qualifies | Option A | [identity](README.md#identity) | Detail |
| [W119](#w119) | External previews | Automatic previews | [identity](README.md#identity) | Detail |
| [W120](#w120) | Seven-day sign-in deadline | Option A | [session](README.md#session) | Rule |
| [W121](#w121) | Explanations behind an information button | Option B | [help](README.md#help) | Rule |
| [W122](#w122) | Test buttons for microphone and output | Option B | [settings-row](README.md#settings-row) | Detail |
| [W123](#w123) | Headset restore needs opt-in | Option C | [device](README.md#device) [undo](README.md#undo) | Rule |
| [W124](#w124) | Restore on reconnect beside Output | Option A | [device](README.md#device) | Detail |
| [W125](#w125) | What a headset setup stores | Option B | [device](README.md#device) | Detail |
| [W126](#w126) | Losing the output pauses sound | Option B | [device](README.md#device) | Rule |
| [W127](#w127) | Losing the mic means Listen only | Option B | [mic](README.md#mic) [recover](README.md#recover) | Rule |
| [W128](#w128) | Only the headset's output returned | Option B | [device](README.md#device) | Detail |
| [W129](#w129) | Processing changes save to the headset | Option A | [save](README.md#save) [device](README.md#device) | Rule |
| [W130](#w130) | A second headset is offered, never taken | Option B | [device](README.md#device) | Detail |
| [W131](#w131) | A matching name needs confirmation | Option B | [device](README.md#device) | Rule |
| [W132](#w132) | Saved setups section | Option B | [device](README.md#device) [undo](README.md#undo) | Detail |
| [W133](#w133) | Current output in the join prompt | Option B | [truth](README.md#truth) [device](README.md#device) | Detail, refined by W238 |
| [W134](#w134) | Selectors inside Check devices | Option B | [deliberate](README.md#deliberate) [mic-test](README.md#mic-test) | Detail |
| [W135](#w135) | Saved mic missing before a join | Option C | [mic](README.md#mic) [device](README.md#device) | Rule |
| [W136](#w136) | Check devices changes are for this call | Option B | [save](README.md#save) | Detail, refined by W238 |
| [W137](#w137) | Offer the matching mic | Option B | [deliberate](README.md#deliberate) | Rule |
| [W138](#w138) | Mute before a test in a call | Option B | [mic-test](README.md#mic-test) | Rule |
| [W139](#w139) | Named quality presets | Option B | [choice](README.md#choice) | Detail |
| [W140](#w140) | All PC audio warning | Option A | [share-audio](README.md#share-audio) | Rule |
| [W141](#w141) | Mute stream audio | Option B | [share-audio](README.md#share-audio) | Detail |
| [W142](#w142) | Game sound after a muted launcher | Option C | [share-audio](README.md#share-audio) [recheck](README.md#recheck) | Detail |
| [W143](#w143) | Resume game or all PC audio | Option C | [share-audio](README.md#share-audio) | Detail |
| [W144](#w144) | Sharing video only | Option B | [share-audio](README.md#share-audio) [notice](README.md#notice) | Rule |
| [W145](#w145) | Mic processing grouped | Option A | [settings-row](README.md#settings-row) | Detail |
| [W146](#w146) | Five-second recording | Option B | [mic-test](README.md#mic-test) | Rule |
| [W147](#w147) | Opening the personal mixer | Option A | [levels](README.md#levels) | Detail |
| [W148](#w148) | Stream volume in Output | Option A | [levels](README.md#levels) | Detail |
| [W149](#w149) | People inside the mixer | Option A | [levels](README.md#levels) | Detail |
| [W150](#w150) | Lowered stream shows its real level | Option B | [levels](README.md#levels) [truth](README.md#truth) | Rule |
| [W151](#w151) | Mixer order and search | Option C | [levels](README.md#levels) | Detail |
| [W152](#w152) | Use default | Option A | [levels](README.md#levels) [focus](README.md#focus) | Detail |
| [W153](#w153) | Lower stream audio in Output | Option B | [levels](README.md#levels) | Detail |
| [W154](#w154) | Only Record starts a recording | Option A | [mic-test](README.md#mic-test) [deliberate](README.md#deliberate) | Rule |
| [W155](#w155) | What a comparison may claim | Option A | [mic-test](README.md#mic-test) [truth](README.md#truth) | Rule |
| [W156](#w156) | Switching between versions | Option B | [mic-test](README.md#mic-test) | Rule |
| [W157](#w157) | Quiet take | Option A | [mic-test](README.md#mic-test) | Detail |
| [W158](#w158) | Adjust a loud level | Option B | [mic-test](README.md#mic-test) | Detail |
| [W159](#w159) | Test mic disconnected | Option B | [mic-test](README.md#mic-test) [recover](README.md#recover) | Detail |
| [W160](#w160) | Use this level | Option B | [save](README.md#save) [mic-test](README.md#mic-test) | Rule |
| [W161](#w161) | Notifications level while off | Option B | [notify](README.md#notify) [levels](README.md#levels) | Detail |
| [W162](#w162) | Loud peak reduced | Option B | [truth](README.md#truth) [mic-test](README.md#mic-test) | Rule |
| [W163](#w163) | Mac menu bar mark | Option E | [native](README.md#native) [state-mark](README.md#state-mark) | Detail |
| [W164](#w164) | Mac call menu | Option A | [native](README.md#native) | Detail |
| [W165](#w165) | Closing the Mac window keeps the call | Option A | [call](README.md#call) [native](README.md#native) | Detail |
| [W166](#w166) | Stop sharing in the Mac menu | Option B | [native](README.md#native) [share](README.md#share) | Detail |
| [W167](#w167) | Scope of the Mac mute shortcut | Option B | [native](README.md#native) [mic](README.md#mic) | Detail |
| [W168](#w168) | Pick, review, then Go live | Option A | [share](README.md#share) | Detail, refined by W239 |
| [W169](#w169) | App audio asked once per app | Option B | [share-audio](README.md#share-audio) [permission](README.md#permission) | Detail, refined by W239 |
| [W170](#w170) | Minimising pauses the share | Option B | [share-pause](README.md#share-pause) | Rule |
| [W171](#w171) | What viewers see while paused | Option B | [share-pause](README.md#share-pause) | Detail |
| [W172](#w172) | Resume in the Mac menu | Option B | [share-pause](README.md#share-pause) [native](README.md#native) | Detail |
| [W173](#w173) | Closing the window ends the share | Option A | [share](README.md#share) | Rule |
| [W174](#w174) | Notification offer on Mac | Option A | [notify](README.md#notify) [permission](README.md#permission) | Rule |
| [W175](#w175) | DM notifications without message text | Option B | [notify](README.md#notify) | Rule |
| [W176](#w176) | Quiet while the whole screen is shared | Option A | [notify](README.md#notify) | Rule |
| [W177](#w177) | Mac app offered at Go live | Option B | [permission](README.md#permission) | Detail |
| [W178](#w178) | Mac update waits for the call | Option B | [update](README.md#update) | Rule |
| [W179](#w179) | Update and restart | Option A | [update](README.md#update) | Rule |
| [W180](#w180) | Audio devices in the Mac menu | Option A | [native](README.md#native) | Detail |
| [W181](#w181) | Switch live to another mic | Option A | [mic](README.md#mic) [deliberate](README.md#deliberate) | Rule |
| [W182](#w182) | Bluetooth quality note | Option A | [device](README.md#device) | Detail |
| [W183](#w183) | Remembered account on Mac | Option A | [session](README.md#session) | Rule |
| [W184](#w184) | Keychain unavailable | Option A | [session](README.md#session) [recover](README.md#recover) | Detail |
| [W185](#w185) | Lock on another server's icon | Option A | [session](README.md#session) | Detail |
| [W186](#w186) | Whole screen starts without audio | Option C | [share-audio](README.md#share-audio) | Detail |
| [W187](#w187) | Changing a live window | Option B | [share-pause](README.md#share-pause) | Rule |
| [W188](#w188) | Picture starts when audio fails | Option A | [share-audio](README.md#share-audio) [notice](README.md#notice) | Detail |
| [W189](#w189) | Back from System Settings | Option B | [permission](README.md#permission) | Rule |
| [W190](#w190) | The app whose sound is shared quits | Option B | [share-audio](README.md#share-audio) | Detail |
| [W191](#w191) | Software encoding shown beside quality | Option B | [truth](README.md#truth) [status](README.md#status) | Detail |
| [W192](#w192) | Locking the Mac keeps the call | Option A | [call](README.md#call) [mic](README.md#mic) | Rule |
| [W193](#w193) | Locking the Mac pauses the share | Option B | [share-pause](README.md#share-pause) | Rule |
| [W194](#w194) | Rejoin muted after sleep | Option B | [call](README.md#call) [mic](README.md#mic) | Detail |
| [W195](#w195) | Tap areas for reactions and quotes | Option B | [touch](README.md#touch) [message](README.md#message) | Detail |
| [W196](#w196) | Frictionless by default | Maintainer’s choice | [settings-row](README.md#settings-row) [help](README.md#help) | Rule |
| [W197](#w197) | Switch the live mic in the Mac app | Maintainer’s choice | [mic](README.md#mic) | Detail |
| [W198](#w198) | Zoom in the desktop apps | Maintainer’s choice | [fit](README.md#fit) | Detail |
| [W199](#w199) | System menu in text fields | Maintainer’s choice | [menu](README.md#menu) | Detail |
| [W200](#w200) | Replace a stream with a mouse | Maintainer’s choice | [watch](README.md#watch) | Detail |
| [W201](#w201) | Installed web app stays signed in | Maintainer’s choice | [session](README.md#session) | Detail |
| [W202](#w202) | In-game overlay on Mac | Maintainer’s choice | [native](README.md#native) | Detail |
| [W203](#w203) | Follow a game from its launcher on Mac | Maintainer’s choice | [share](README.md#share) | Detail |
| [W204](#w204) | Games, minimising and display privacy | Maintainer’s choice | [share-pause](README.md#share-pause) [native](README.md#native) [share](README.md#share) | Detail |
| [W205](#w205) | Speaker buttons mute locally | Maintainer’s choice | [icons](README.md#icons) [levels](README.md#levels) [touch](README.md#touch) | Detail |
| [W206](#w206) | An explicit mic press while deafened | Maintainer’s choice | [mic](README.md#mic) [deliberate](README.md#deliberate) [call](README.md#call) | Detail |
| [W207](#w207) | Channel actions and notifications | Maintainer’s choice | [menu](README.md#menu) [notify](README.md#notify) [focus](README.md#focus) | Detail |
| [W208](#w208) | Names in the device menus | Maintainer’s choice | [device](README.md#device) [levels](README.md#levels) [mic-test](README.md#mic-test) | Detail |
| [W209](#w209) | Edit on a personal message | Maintainer’s choice | [message](README.md#message) [menu](README.md#menu) | Detail |
| [W210](#w210) | A person in voice | Maintainer’s choice | [menu](README.md#menu) [permission](README.md#permission) [levels](README.md#levels) | Detail |
| [W211](#w211) | Finding commands in both composers | Maintainer’s choice | [composer](README.md#composer) [keys](README.md#keys) [fit](README.md#fit) | Detail |
| [W212](#w212) | One copy of call and playback actions | Maintainer’s choice | [picture](README.md#picture) [call](README.md#call) [icons](README.md#icons) | Detail |
| [W213](#w213) | Profile and mic in the rail | Maintainer’s choice | [icons](README.md#icons) [call](README.md#call) [touch](README.md#touch) | Detail |
| [W214](#w214) | A named invitation | Maintainer’s choice | [deliberate](README.md#deliberate) [status](README.md#status) [recheck](README.md#recheck) | Detail |
| [W215](#w215) | Server upkeep | Maintainer’s choice | [menu](README.md#menu) [recover](README.md#recover) | Detail |
| [W216](#w216) | Playback context menu | Maintainer’s choice | [menu](README.md#menu) [picture](README.md#picture) [levels](README.md#levels) | Detail |
| [W217](#w217) | Sections and empty areas | Maintainer’s choice | [menu](README.md#menu) [permission](README.md#permission) | Detail |
| [W218](#w218) | One result per action | Maintainer’s choice | [notice](README.md#notice) [status](README.md#status) [fit](README.md#fit) | Detail |
| [W219](#w219) | Start a direct message | Maintainer’s choice | [dialog](README.md#dialog) [focus](README.md#focus) [keys](README.md#keys) | Detail |
| [W220](#w220) | Share review and controls | Maintainer’s choice | [share](README.md#share) [share-audio](README.md#share-audio) [menu](README.md#menu) | Detail, refined by W239 |
| [W221](#w221) | Start with smooth video | Maintainer’s choice | [watch](README.md#watch) [picture](README.md#picture) [deliberate](README.md#deliberate) [recheck](README.md#recheck) | Detail |
| [W222](#w222) | Share outside a call | Maintainer’s choice | [share](README.md#share) [deliberate](README.md#deliberate) [permission](README.md#permission) | Detail |
| [W223](#w223) | Normal level on a boosted slider | Maintainer’s choice | [slider](README.md#slider) [levels](README.md#levels) | Detail |
| [W224](#w224) | Short empty states | Maintainer’s choice | [composer](README.md#composer) [phone](README.md#phone) [message](README.md#message) | Detail |
| [W225](#w225) | Common and advanced settings | Maintainer’s choice | [settings-row](README.md#settings-row) [help](README.md#help) [device](README.md#device) [keys](README.md#keys) | Detail, refined by W240 |
| [W226](#w226) | Find a folded setting | Maintainer’s choice | [settings-row](README.md#settings-row) [focus](README.md#focus) [keys](README.md#keys) | Detail |
| [W227](#w227) | Offer after a conversation | Maintainer’s choice | [permission](README.md#permission) [notify](README.md#notify) | Detail |
| [W228](#w228) | Create and identify an invite | Maintainer’s choice | [confirm](README.md#confirm) [recover](README.md#recover) [identity](README.md#identity) | Detail |
| [W229](#w229) | Recover in place | Maintainer’s choice | [session](README.md#session) [recover](README.md#recover) [identity](README.md#identity) | Detail |
| [W230](#w230) | Device-specific details | Maintainer’s choice | [native](README.md#native) [settings-row](README.md#settings-row) [share-audio](README.md#share-audio) [truth](README.md#truth) | Detail |
| [W231](#w231) | Voice shortcuts in Keybinds | Maintainer’s choice | [keys](README.md#keys) [mic](README.md#mic) [native](README.md#native) | Detail |
| [W232](#w232) | Start at login | Maintainer’s choice | [native](README.md#native) [settings-row](README.md#settings-row) | Detail |
| [W233](#w233) | Private stream preview | Maintainer’s choice | [share](README.md#share) [menu](README.md#menu) [native](README.md#native) | Detail |
| [W234](#w234) | Guest upgrade on Mac | Maintainer’s choice | [session](README.md#session) [native](README.md#native) | Detail |
| [W235](#w235) | One Windows confirmation | Maintainer’s choice | [update](README.md#update) [native](README.md#native) | Detail |
| [W236](#w236) | Windows tray devices | Maintainer’s choice | [device](README.md#device) [native](README.md#native) [permission](README.md#permission) | Detail |
| [W237](#w237) | Phone notifications | Maintainer’s choice | [phone](README.md#phone) [permission](README.md#permission) [notify](README.md#notify) | Detail |
| [W238](#w238) | Click a room to join | Maintainer’s choice | [mic](README.md#mic) [deliberate](README.md#deliberate) [device](README.md#device) [menu](README.md#menu) | Rule |
| [W239](#w239) | Live after the system picker | Maintainer’s choice | [share](README.md#share) [share-audio](README.md#share-audio) [deliberate](README.md#deliberate) [notice](README.md#notice) | Rule |
| [W240](#w240) | Eleven settings pages | Maintainer’s choice | [settings-row](README.md#settings-row) [help](README.md#help) [choice](README.md#choice) | Rule |
| [W241](#w241) | A name and Join | Maintainer’s choice | [truth](README.md#truth) [session](README.md#session) [identity](README.md#identity) [phone](README.md#phone) | Detail |
| [W242](#w242) | Delete your message with Undo | Maintainer’s choice | [confirm](README.md#confirm) [undo](README.md#undo) [notice](README.md#notice) [message](README.md#message) | Rule |
| [W243](#w243) | Formatting bar on a selection | Maintainer’s choice | [composer](README.md#composer) [icons](README.md#icons) [keys](README.md#keys) [phone](README.md#phone) | Detail |
| [W244](#w244) | Named links and richer messages | Maintainer’s choice | [truth](README.md#truth) [message](README.md#message) [phone](README.md#phone) | Rule |
| [W245](#w245) | Servers first in the launcher | Maintainer’s choice | [native](README.md#native) [rows](README.md#rows) [menu](README.md#menu) [tokens](README.md#tokens) | Detail |
| [R01](#r01) | Space between messages and groups | Option C | [message](README.md#message) | Detail |
| [R02](#r02) | Message menu button on phones | Option C | [message](README.md#message) [touch](README.md#touch) | Detail |
| [R03](#r03) | Button hidden until a message is tapped | Option C | [message](README.md#message) | Detail |
| [R04](#r04) | Avatar opens the profile, text selects | Option C | [message](README.md#message) | Detail |
| [R05](#r05) | Look of a selected message | Option C | [message](README.md#message) | Detail |
| [R06](#r06) | Message actions in a bottom sheet | Option B | [phone](README.md#phone) [menu](README.md#menu) | Detail |
| [R07](#r07) | React, Reply and Thread row | Option B | [phone](README.md#phone) [menu](README.md#menu) | Detail |
| [R08](#r08) | NEW divider spacing | Option C | [message](README.md#message) | Detail |
| [R09](#r09) | Quoted reply preview | Option A | [message](README.md#message) | Detail |
| [R10](#r10) | Only More beside a narrow quote | Option A | [message](README.md#message) [fit](README.md#fit) | Detail |
| [R11](#r11) | Replying to, above the draft | Option C | [composer](README.md#composer) | Detail |
| [R12](#r12) | Staged attachment rows | Option C | [composer](README.md#composer) | Detail |
| [R13](#r13) | Failed message: reason, then actions | Option B | [recover](README.md#recover) [confirm](README.md#confirm) | Rule |
| [R14](#r14) | Unsent count in the typing row | Option C | [status](README.md#status) | Detail |
| [R15](#r15) | Resolve messages from Unsent | Option C | [recover](README.md#recover) | Rule |
| [R16](#r16) | Attachment rows and Save in Unsent | Option A | [recover](README.md#recover) | Detail |
| [R17](#r17) | Discard and Send text only questions | Option A | [confirm](README.md#confirm) | Rule |
| [R18](#r18) | Cancel and Save inside the message editor | Option C | [composer](README.md#composer) | Detail |
| [R19](#r19) | Return adds a line in a touch edit | Option B | [keys](README.md#keys) | Exception |
| [R20](#r20) | Return sends on phones | Option A | [keys](README.md#keys) | Detail |
| [V01](#v01) | Radio beside each voice option | Option B | [choice](README.md#choice) | Detail |
| [V02](#v02) | Saved label on the remembered mode | Option B | [choice](README.md#choice) [truth](README.md#truth) | Detail |
| [V03](#v03) | Keep, replace or forget a saved mode | Option C | [save](README.md#save) [undo](README.md#undo) | Rule |
| [V04](#v04) | When joining asks first | Option C | [mic](README.md#mic) [deliberate](README.md#deliberate) | Detail, refined by W238 |
| [V05](#v05) | Check devices beside the heading | Option C | [deliberate](README.md#deliberate) [mic-test](README.md#mic-test) | Detail, refined by W238 |
| [V06](#v06) | Join with mic focused in the prompt | Option A | [focus](README.md#focus) [deliberate](README.md#deliberate) | Detail, refined by W238 |
| [V07](#v07) | When joining voice options | Option C | [choice](README.md#choice) [help](README.md#help) | Detail, refined by W240 |
| [V08](#v08) | Place of the When joining voice card | Option B | [settings-row](README.md#settings-row) | Detail, refined by W240 |
| [V09](#v09) | Advanced disclosure | Option B | [settings-row](README.md#settings-row) | Detail |
| [V10](#v10) | Voice volume below Output | Option B | [levels](README.md#levels) [settings-row](README.md#settings-row) | Detail |
| [V11](#v11) | One reading per slider | Option A | [slider](README.md#slider) | Detail |
| [V12](#v12) | Device rows share columns (sizes refined by W122) | Option B | [settings-row](README.md#settings-row) | Detail, refined by W122 |
| [V13](#v13) | Choose another output | Option B | [settings-row](README.md#settings-row) | Detail |
| [V14](#v14) | Threshold above its handle | Option B | [slider](README.md#slider) | Detail |
| [V15](#v15) | Live input reading | Option B | [slider](README.md#slider) [truth](README.md#truth) | Detail |
| [V16](#v16) | Call panel columns (height set by V38) | Option C | [align](README.md#align) | Detail, refined by V38 |
| [V17](#v17) | Profile strip columns (height set by V38) | Option B | [align](README.md#align) | Detail, refined by V38 |
| [V18](#v18) | Name hidden in a narrow profile strip (height set by V38) | Option B | [fit](README.md#fit) | Detail, refined by V38 |
| [V19](#v19) | Latency behind the signal bars | Option B | [fit](README.md#fit) [menu](README.md#menu) | Detail |
| [V20](#v20) | Turn on mic in the sidebar | Option A | [mic](README.md#mic) | Detail |
| [V21](#v21) | Turn on microphone in the profile strip (height set by V38) | Option A | [mic](README.md#mic) [button](README.md#button) | Detail, refined by V38 |
| [V22](#v22) | Mute shortcut in Listen only | Option A | [mic](README.md#mic) | Rule |
| [V23](#v23) | /mute in Listen only | Option A | [mic](README.md#mic) | Detail |
| [V24](#v24) | An earlier self-mute clears on success | Option A | [mic](README.md#mic) | Detail |
| [V25](#v25) | Deafened means undeafen first | Option A | [mic](README.md#mic) | Rule |
| [V26](#v26) | Moderator mute blocks activation | Option A | [mic](README.md#mic) | Rule |
| [V27](#v27) | Mic in the phone call bar | Option B | [mic](README.md#mic) | Detail |
| [V28](#v28) | System mic commands need a visible page | Option B | [mic](README.md#mic) | Detail |
| [V29](#v29) | Call indicator while typing | Option B | [state-mark](README.md#state-mark) [phone](README.md#phone) | Detail |
| [V30](#v30) | Listen only banner on phones | Option B | [notice](README.md#notice) | Detail |
| [V31](#v31) | Help after a blocked mic on the call screen | Option A | [permission](README.md#permission) [notice](README.md#notice) | Detail |
| [V32](#v32) | Blocked mic in phone chat | Option B | [permission](README.md#permission) [phone](README.md#phone) | Detail |
| [V33](#v33) | Choose input on phones | Option C | [recover](README.md#recover) [mic](README.md#mic) | Detail |
| [V34](#v34) | People row during mic recovery | Option B | [fit](README.md#fit) [phone](README.md#phone) | Detail |
| [V35](#v35) | Recovery and chat side by side in landscape | Option C | [phone](README.md#phone) | Detail |
| [V36](#v36) | Draft tools under + | Option B | [composer](README.md#composer) [fit](README.md#fit) | Detail |
| [V37](#v37) | Typing during recovery in landscape | Option C | [phone](README.md#phone) | Detail |
| [V38](#v38) | 66 px profile strip | Option C | [align](README.md#align) | Detail |

## Clarifications

- **Workspace.** W01 gives each docked pane its own header. W07, W10 and W14 describe text chat and Search. W90 describes chat beside a voice stage. V35–37 cover mic recovery without shared video. W92–94 cover active playback. The narrow composer uses the same + menu in V36 and W94.
- **Sidebar and Members.** W48 centres the larger server icon on the icon axis. W51 extends W50 to every docked width. Use one status symbol per voice row, with moderator mute first, then local deafen, local Listen only and confirmed mute. W58 leaves the mute off the Members activity line for a streamer. W52 and W59 retain it in the sidebar and profile.
- **Participation.** Streaming alone is supported (W55–56). A simultaneous call and broadcast share a channel (W57). Keep the existing activity if the requested channel conflicts, and explain how to switch. An account can broadcast into one room at a time across devices. A viewer can watch across channels, including after a move or a disconnect from voice. A stream-only row never increases a voice count or grants a voice action.
- **Watching.** The W30 limit badge opens W31. Before replacing, cancellation preserves both originals. After replacement starts, a connection failure permits one recovery attempt (W32), while deliberate cancellation leaves the slot free (W33). W37 adds a newly available lower resolution. W38 revalidates the chosen version on activation.
- **Playback layouts.** W69–80 cover a single focused picture. W81–84 define equal pictures and W85 carries the focused controls to the lead. W87 refines W86's first segment by count. W88 moves your preview to the strip only when watching two others. W89 opens Sharing from your quality reading, while a viewer's reading opens Stats.
- **Account state.** An expired invite permits another route to sign-in. A key mismatch stays blocked (W100–101). Only the same authenticated account resumes a locked workspace (W102). Hide staged attachments, stale presence and audio controls until then. Optional browser remembering uses a host-enforced, non-sliding 7-day expiry for registered browser sign-in and reauth, off by default and absent for guests and Windows (W108). When a session ends during voice or screen sharing, stop capture immediately and tell the member what stopped in both the lock banner and reauth dialog without restarting it on sign-in (W109). Closing to the tray leaves a call running under W106. Explicit Quit and sign-out remain separate actions.

## Decision record

The [2.1 Voice & audio trials](quickfire/foundations.html) label selected options separately from the 2.0 baseline and open questions. Selections guide implementation. They do not change the installed app.

Keep the compact desktop layout. A conversation, voice state and active share should stay visible together. Align related controls by their centres. Use a stronger action colour to show which choice continues the task. Limit repeated messages about system state.

| Join voice example | Button height | Between actions | Panel inset | Use |
| --- | ---: | ---: | ---: | --- |
| A · Standard | 28 px | 8 px | 16 px | Current desktop choice. Keeps more room for tiles and chat. |
| B · Roomy | 32 px | 12 px | 20 px | Library trial only. Gives controls more separation at the cost of vertical space. |
| Phone | ≥44 px | 8 px | 16 px | Place the remember option on its own row. Wrap actions when needed. |

A demo density only changes the examples. The user's message density and type size remain independent preferences.

### Desktop workspace decisions

<a id="w01"></a>**W01 · Option C · Selected 17 December 2026.** The separate pane headings replace the shared toolbar from RC15.

When the member list is docked, give it its own Members heading and count. Align the server, channel and Members headers on the same `--subbar-h` row. Centre the titles and controls vertically and continue the pane dividers through that row. Keep the message search trigger in the chat toolbar so its scope is clear. The channel topic may shorten sooner.

When changing a pane heading, verify the minimum and maximum member widths, long labels and counts, the Windows `--caption-reserve` and drag region, and transitions to search results, threads, voice and a hidden roster. Keep the single-column phone header and drawer independent. Revisit this decision if a related layout loses a required action or clips content.

<a id="w02"></a>**W02 · Option A · Selected 17 December 2026.** At the top of the docked member list, centre the first group label vertically with the channel jump field. In the default desktop layout both centres sit 26 px below the header divider, at y = 78 px. This keeps the first member visible without adding a spacer.

Let group labels scroll with their members. The jump field stays in place. Channels, chat and members scroll independently. Check the first line at scroll position zero, then scroll by two member rows and verify that the label leaves the viewport while the jump field and chat stay put. Keep channel and member row heights independent.

<a id="w03"></a>**W03 · Option A · Selected 17 December 2026.** In the docked Members pane, align the heading, group labels and avatar boxes at `--panel-pad` (16 px) from the inside of the divider. This matches the chat gutter and keeps the available width for names. Use type size and weight to distinguish groups from people. Preserve the wider row highlight and focus area.

Check those three left edges to within 0.5 CSS px, measuring the avatar box rather than the visible pixels of the circle. Keep the 16 px inset when the heading uses an icon to clear Windows controls. Check the drawer separately.

<a id="w04"></a>**W04 · Option A · Selected 17 December 2026.** In the docked desktop channel sidebar, start the server title, jump icon, section chevrons and channel icons at `--panel-pad` (16 px) from the inside edge. Start section titles at 32 px and channel names and jump text at 40 px. The 8 px indent makes the group hierarchy visible while keeping existing channel rows in place.

Start the jump field, server button hit area and channel selection surface at 8 px. Account for the jump field's 1 px border in its padding. Keep the unread marker flush with the pane edge and the mention count clear of long names. Verify at 200, 264 and 380 px sidebar widths. Check server icons, direct messages, nested participants and drawers separately.

<a id="w05"></a>**W05 · Option B · Selected 17 December 2026.** In desktop channel chat, centre the typing dots beneath the avatar and align the first typing name with message authors. Use the same `--msg-avatar` width and `--msg-gap-x` as the feed. Keep the 16 px outer gutter and the full writing width, padding and controls of the composer.

Measure the author and typing name from the inside edge of chat. The expected positions are 58 px in Compact density, 70 px in the default density and 72 px in Comfy. Reserve the typing row when idle so the composer stays still. Check a multi-person typing line, an open reply and a long draft. Review phone and voice chat layouts separately.

<a id="w06"></a>**W06 · Option B · Selected 17 December 2026.** Mark the channel being viewed with the neutral selection fill and a tall theme-accent bar. Use the existing rail proportions (`--rail-pill-w` × `--rail-pill-on`, 4 × 28 px) centred at the sidebar edge. Keep the 4 × 8 px neutral tick and bold name for unread activity. Keep mention counts, muted labels and the keyboard focus outline distinct.

The current channel can still have unread activity when a drawer covers chat or a voice room's chat is closed. In that case, keep the short tick at the edge and move the accent bar inside the row (3 × 22 px in the desktop trial). Preserve both cues without shifting names or covering badges. In voice, the selection follows the room being viewed. Show the joined call separately.

<a id="w07"></a>**W07 · Option A · Selected 17 December 2026.** In desktop text chat at 820–1099 CSS px, keep the channel list docked. Keep Jump, unread counts and the voice dock within reach. Leave the Members button visible in the chat header and open the member list as a drawer. Escape closes it and restores focus to the button. The comparison used the existing compact channel width of 232 px.

Check that a draft and the reader's place survive opening the drawer and crossing the 820 and 1100 px boundaries. Preserve the user's wider layout preferences. Search results, threads, theatre and phone have separate constraints. Recheck these when reviewing those journeys.

<a id="w08"></a>**W08 · Option B · Selected 17 December 2026.** Keep message search one click away in desktop text chat. Show the Search label when space permits and keep the magnifying glass in the same toolbar when it gets tight. Use the width available to the chat header after reserving any Windows caption controls. The trial switches at 520 CSS px. Check both sides of that threshold when resizing either sidebar.

Keep one button with the accessible name “Search messages” in both states. Keep Ctrl F working, respect the shortcut hint preference and avoid a duplicate Search entry in More. Restore focus to the opener on Escape, or to the visible alternative if the layout changed. The phone keeps Search in More. Review the open field separately.

<a id="w09"></a>**W09 · Option C · Selected 17 December 2026.** Place the active query directly below the desktop results heading. Keep the count, sort and close controls in the 52 px header, clear of the Windows caption buttons. Inset the field by `--panel-pad` and align its centre with Jump at y = 78 px when channels are docked. Show active filters once, below the field. Keep the W08 trigger visible so it can return focus to the query.

Prioritise the width of the field over fitting another result above the fold. Check that the suggestion menu stays on screen, Escape dismisses suggestions before closing Search, and resizing preserves focus, caret, query and filters. Keep the phone sheet independent. Review which panes remain visible during compact desktop search separately.

<a id="w10"></a>**W10 · Option B · Selected 17 December 2026.** During compact desktop search, show channels, chat and results together from 997 CSS px. This fits the 64 px rail, 232 px sidebar, 1 px divider, 360 px chat and 340 px results pane. Grow results to 420 px before widening chat. At 820–996 px, keep chat and results side by side and open channels on demand. Closing Search restores the W07 channel list.

Use the same width rule for layout, drawer behaviour and focus. Align Jump, the context bar and the W09 search field at y = 78 px when present together. Escape should dismiss the channel drawer first and return focus to the query. Verify the draft, reader's place, filters and caret across 996–997 and 1099–1100 px. The trial corrected a double dismissal that still occurs in the shipped interface.

<a id="w11"></a>**W11 · Option C · Selected 17 December 2026.** In a docked desktop thread, put the full opening message first in the scrollable list. Follow it with the reply count and replies. Keep the 52 px Thread header and Close control visible. Give the opening message the same 16 px inset as the reply list. Scrolling to newer replies frees that space for reading.

Preserve the reader’s place when opening at the first unread reply or at the end. Verify that scrolling back reveals the original, including code, media and attachments. Check unavailable originals, long names, narrow panes and Windows caption clearance. Keep the compact drawer and phone sheet independent.

<a id="w12"></a>**W12 · Option B · Selected 17 December 2026.** In docked desktop threads, keep the reply tools beside the last line of the draft. Align both composer bottoms at `--sp-7` (14 px) above the window edge. Align the centres of both tool rows 37 px above that edge. The thread box starts at 46 px tall, with a 1 px border, 6 px vertical padding and a 32 px minimum inner row.

Let each draft grow upward independently. Check the bottom edges and tool centres within 0.5 CSS px with empty, wrapped and multiline drafts, a chat reply banner and a visible typing indicator. Preserve keyboard access and verify the extra Send control on touch devices. Review horizontal spacing separately. Keep the compact drawer and phone layouts independent.

<a id="w13"></a>**W13 · Option C · Selected 17 December 2026.** In a docked desktop thread, inset the reply box by `--sp-4` (8 px) on both sides. Align the draft and placeholder with reply names at `--panel-pad` (16 px) from the inside edge of the pane. Allow for the 1 px box border in the 7 px of left padding. Preserve W12’s bottom edge and tool positions.

Check text alignment within 0.5 CSS px with focus and a wrapped draft. At the 240 px minimum pane width verify the command list, the touch Send button and clearance from the resize handle. Preserve the separate drawer and phone layouts.

<a id="w14"></a>**W14 · Option B · Selected 17 December 2026.** With desktop Search open, grow the channel list gradually beyond the W10 compact layout. At 1099 px the channel list is 232 px wide. For each additional CSS pixel, give the list one pixel up to its saved width. A narrower saved width takes precedence on regular and wide layouts. Once the list reaches its preferred width, give extra space to chat.

With a saved width of 380 px, keep chat at 382 px and results at 420 px from 1099 through 1247 px. Check both directions across 1099–1100 px with the caret, query, filters, visible result and draft intact. Closing Search restores the preferred channel width. Keep preferred pane widths separate from temporary size limits so resizing alone never changes a preference.

<a id="w15"></a>**W15 · Option B · Selected 18 December 2026.** In a docked desktop thread, keep Emoji beside the draft. If showing all three tools would leave less than 150 px of writing space, group GIFs and Slash commands under More. Count Send whenever visible. Measure the reply box as the pane or primary pointer changes. Keep the slash target at least 24 px wide and preserve the W12, W13 and V38 alignment, including the 37 px tool centre.

Name the menu button “More reply tools”. Support Enter, Space, arrow keys and Escape. Return focus to the trigger on dismissal and let Escape close the menu before the thread. Preserve the draft, caret and keyboard access when controls move into or out of More. Keep typing / available. [Compare reply tools](index.html#reply-tools-trial).

<a id="w16"></a>**W16 · Option B · Selected 18 December 2026.** In a docked desktop thread with a coarse primary pointer, always show Send. Disable it for an empty or whitespace-only draft and while sending. Use the neutral colours of the empty chat Send button until the reply is ready. Count Send in W15’s width calculation even when the draft is empty. Focusing, typing and clearing a reply leave the tools in place.

Recheck the layout when the primary pointer changes. Keep the draft, caret and focus intact. Preserve Enter to send, the fine-pointer layout and the phone layout. [Compare Send visibility](index.html#reply-tools-send).

<a id="w17"></a>**W17 · Option C · Selected 18 December 2026.** On a touch device in a docked desktop thread, match chat’s 32 px Send button and centre it in a 44 × 44 px tap area. Keep the whole target inside the reply box and clear of neighbouring tools. Keep Send centred 37 px above the bottom of the window, including when a draft wraps. The empty box remains 46 px tall.

Leave 8 px between the end of the text and the first tool. Keep the draft’s leading edge at 16 px and the reply box inset at 8 px. Verify the tap area in enabled, disabled and forced-colour states. [Compare Send sizes](index.html#reply-tools-target).

<a id="w18"></a>**W18 · Option B · Selected 18 December 2026.** On a touch device in a docked desktop thread, give the reply tools 44 × 44 px tap areas with 8 px gaps. Give More menu items at least 44 px of height. If Emoji and More beside the draft would leave less than 96 px for text, put Emoji, More and Send in a row below the draft. Keep Emoji one tap away. At the default scale, stack below 280 px, show Emoji and More inline from 280 px, and show all three tools inline from 386 px under W15.

This is a narrow touch exception to W12. The stacked box starts at 86 px tall. Keep the 14 px bottom edge, the 37 px tool centres and W13’s text alignment. Preserve the reader’s place, draft, caret and keyboard focus across width and pointer changes. Keep fine-pointer, drawer and phone layouts independent. [Compare touch tools](index.html#reply-tools-spacing).

<a id="w19"></a>**W19 · Option C · Selected 18 December 2026.** On a touch device using desktop channel chat, give Attach, Emoji, GIF, Commands and Send tap areas of at least 44 × 44 px with at least 8 px between them. Keep the compact 26 px outlines around GIF and Commands and the 32 px Send button face. Preserve the centres of Attach and Send, the draft width and the 86 px starting height. Align the toolbar with the profile and thread controls 37 px above the bottom.

At 360 px of chat width, keep the full Commands label. Hide shortcut hints together when they do not fit. Preserve the user’s hint preference, draft, caret and focus across pointer changes. Keep phone and voice-room chat separate. [Compare channel chat tap areas](index.html#chat-tools-trial).

<a id="w20"></a>**W20 · Option B · Selected 18 December 2026.** On a touch device, match the inline GIF and slash command buttons in a docked desktop thread to the compact 26 px outlines in channel chat. Centre each outline inside the full 44 × 44 px tap area, leaving 9 px clear above and below. Retain the 8 px gaps, W15’s writing space and W18’s switch to More.

Keep the active fill inside the visible button, distinguish keyboard focus and draw a single outline in forced colours. Preserve the fine-pointer and phone layouts. [Compare thread button outlines](index.html#reply-tools-face).

<a id="w21"></a>**W21 · Option B · Selected 18 December 2026.** On a touch device with a docked desktop sidebar, keep the 32 px faces of Mute, Deafen and Settings inside adjacent 44 × 44 px tap areas. Reserve the trailing 4 px for the resize handle. Keep the name and status visible from 232 px, including the compact preset. Centre the avatar and controls 37 px above the bottom in V38’s 66 px strip.

This is the touch exception to V17’s spacing. The faces have 12 px between them and the tap areas meet without overlapping. Keep the 16 px avatar inset, keyboard focus and pressed states. Fine pointers and phone drawers keep their existing spacing. [Compare profile controls](index.html#profile-touch).

<a id="w22"></a>**W22 · Option A · Selected 18 December 2026.** Below 232 CSS px of docked desktop sidebar width, tap the avatar to open a small read-only popover above it with the full name and current status. At 232 px and above, keep the inline text and offer the same popover whenever the name or status is clipped. Wrap long names. Leave the channel list, call panel and V38 centre line in place. Keep the 32 px avatar inside a 44 × 44 px target and leave at least 8 px clear of Mute.

Keep hover available. Enter or Space opens the popover and focus stays on the avatar. Expose the expanded state and describe the button with the name and status once. Dismiss on Escape, a second tap, tapping outside or tabbing away. From 232 px, close it and show the two inline lines again. If the avatar had focus, move it to the first available profile control. [Compare narrow profile details](index.html#profile-details-trial).

<a id="w23"></a>**W23 · Option B · Selected 18 December 2026.** On a touch device in desktop text chat, keep the sidebar call actions in one row. Give each action at least 44 × 44 px of tap space around a 30 px high face. Keep the first and last faces 16 px from the inside edges. Keep Leave last, the existing order with and without Invite, and V20’s two-to-one split for Listen only.

Leave 8 px between targets when space permits. With four actions below 233 px, reduce the gaps between tap areas until they meet, then extend the outer targets into the padding as needed. Keep the faces visually separate and the targets clear of each other and the resize handle. Preserve V16’s panel height and V38’s bottom alignment. Fine pointers, phone drawers and the call screen keep their own controls. [Compare call buttons](index.html#call-touch).

<a id="w24"></a>**W24 · Option B · Selected 18 December 2026.** On a desktop touch screen, tap the signal bars to open Connection details when the delay is hidden. Tap the delay itself when shown. Keep the status and room name as a separate way back to the call, including in Listen only. Give both actions at least 44 × 44 px of tap space. While connecting or reconnecting, keep Return available and the bars inactive.

Keep the bars on the 16 px line. Move both lines of status text from 40 to 44 px only when the bars are a button, so a tap on the first letter returns to the call. Keep the full accessible description and use “Lounge · mic off” for the sample Listen only line. Preserve focus across 232 px, clear the W23 tap areas and keep the panel height. Fine pointers follow V19. [Compare status and details targets](index.html#status-touch).

<a id="w25"></a>**W25 · Option A · Selected 18 December 2026.** Keep 30 px channel rows and compact section headings in the docked desktop sidebar, including on touch screens. Keep W04’s horizontal alignment and W06’s selected and unread markers. Switching the primary pointer leaves the list density unchanged. The phone drawer keeps its own target sizes.

At 560 px high with a call open, eight full channels fit in the sample, compared with five at 44 px. Check the current channel, unread badges, keyboard focus and the room count beside Go live at the minimum sidebar width. People listed under voice rooms are a separate decision. [Compare channel heights](index.html#channel-rows).

<a id="w26"></a>**W26 · Option B · Selected 18 December 2026.** On a desktop touch screen, give each person beneath a voice room a 30 px row in the docked sidebar. Match the W25 channel height. Keep the 20 px avatar and 16 px LIVE badge centred. Extend the badge’s tap area to the full 30 px row height and out to the row’s trailing edge. Keep it separate from the avatar and name, adjacent rows and the sidebar splitter.

Check a long name beside both a muted microphone and LIVE at 200 px, with the full name available to assistive technology. Preserve the speaking ring, keyboard focus, and the same target when watching or stopping. Keep the existing mouse and phone layouts. [Compare voice participant rows](index.html#people-rows).

<a id="w27"></a>**W27 · Option B · Selected 18 December 2026.** In the docked desktop sidebar, tapping a person’s name or avatar always opens their profile, including when they are streaming. Tap the separate stream badge to watch directly. When already watching, the badge stops playback and the name still opens the profile. Keep Watch in the profile when available.

Keep the W26 touch geometry. Tab from the name to the badge, let Enter and Space activate the focused button, and return focus to the name after dismissing the profile. Check touch and mouse input on the same device, the member menu, hold to move and unavailable streams. Preserve existing mouse and phone behaviour. [Try tapping a live name](index.html#live-tap).

<a id="w28"></a>**W28 · Option A · Selected 18 December 2026.** On desktop touch screens, keep LIVE at rest on the badge for another person’s available stream. Keep WATCH on hover or keyboard focus. The accessible name identifies whose stream the button will play. Tapping the name or avatar still opens Profile under W27.

Preserve W26’s 48 × 16 px badge and 56 × 30 px tap area. Check the badge beside a muted microphone at the narrowest sidebar width. The appearance during playback is a separate decision. [Compare available stream badges](index.html#stream-badge).

<a id="w29"></a>**W29 · Option C · Selected 18 December 2026.** On desktop touch screens, add a 12 px eye beside LIVE on the solid badge for each stream you’re watching. Name the pressed button “Stop watching [name]’s stream”. Tapping it stops playback only for you. The person stays live and their badge returns to W28. Tapping the name or avatar still opens Profile.

Keep the 48 × 16 px face centred in the 56 × 30 px tap area. Check both watched streams together, a muted person with a long name at 200 px, keyboard focus and the eye in forced colours. [Compare watched streams](index.html#watched-badge).

<a id="w30"></a>**W30 · Options B + C · Selected 18 December 2026.** On desktop touch screens, when you’re watching two streams, show a circled minus beside LIVE inside a thin red outline on other people’s unwatched streams. Use the normal foreground colour for both the icon and the word. Keep the two watched badges solid with an eye, and your own share solid with LIVE alone.

Keep the 48 × 16 px face and the 56 × 30 px tap area. On focus or hover, keep the minus and LIVE, and explain the two-stream limit in the accessible name. When either stream stops, restore the available badge across rooms immediately. Check forced colours, long names and the 200 px sidebar. [Compare badges at the limit](index.html#limit-badge).

<a id="w31"></a>**W31 · Option C · Selected 18 December 2026.** On a desktop touch screen, tapping a W30 badge opens a chooser anchored to the badge. Ask “Watch Ari instead?” using the actual person’s name. Offer one Replace button for each stream you are watching, including streams in other rooms, and Cancel. Leave both streams alone until you choose. Give Cancel initial keyboard focus. Dismiss with Escape, an outside tap or a second tap on the badge.

Check that the requested stream and both watched streams are still current before stopping anything. Replace only the stream you choose. Keep the other playing and never exceed two. The broadcaster’s share continues for everyone else. Check long names and 44 px controls at 200 px, focus return and changes while the chooser is open. [Compare actions at the limit](index.html#limit-action).

<a id="w32"></a>**W32 · Option C · Selected 18 December 2026.** If the stream you chose to replace has stopped and the new stream fails to connect, automatically try once to restart the previous stream. Keep the other stream playing. Tell the viewer which stream failed and whether the previous one restarted. Playback can bring sound back without another tap.

Release the failed connection first. Restore only the same broadcast, while it is still available and the slot is still free. If it ended, restarted as a different broadcast or cannot reconnect, explain what happened and leave the slot free. Keep deliberate cancellation separate from connection failure. [Compare recovery after a failed switch](index.html#switch-failure).

<a id="w33"></a>**W33 · Option A · Selected 18 December 2026.** While a replacement stream is connecting, show Cancel. A deliberate cancellation stops the pending connection and leaves the slot free. Keep the other stream playing and move focus from the removed tile to the remaining one. Tell the viewer whose connection stopped and who is still playing.

Record cancellation before releasing the slot. Ignore late results from that attempt, including errors. W32’s automatic recovery applies only to a genuine failure. The viewer can choose the previous stream again from its LIVE badge if it is still available. [Compare cancelling a switch](index.html#switch-cancel).

<a id="w34"></a>**W34 · Option B · Selected 18 December 2026.** If the device discovers it cannot play the new video after stopping the previous stream, explain why, release the unplayable stream’s slot and automatically try the previous broadcast once under W32. Keep the other stream playing. Give the reason and the outcome together, for example “This device can’t play Ari’s stream. No AV1 decoder. You’re watching Mara again.”

Check support before stopping a stream whenever possible. If the device already knows it cannot play the new video, leave both streams playing. Respect W33 cancellation and ignore late results. Preserve focus outside the failed tile. If focus was inside, move it to the restored stream or the surviving one. A video that may stutter is a separate case. [Compare unsupported playback](index.html#decode-trial).

<a id="w35"></a>**W35 · Option B · Selected 18 December 2026.** If the new 4K stream may stutter and a playable lower resolution is ready, keep both original streams playing while the viewer chooses. In the W31 chooser, offer “Watch at 1080p”, “Watch in 4K” and “Cancel”. Label the lower version with its actual resolution. Give Cancel initial focus. Dismissing the chooser leaves both streams playing.

Recheck the chosen version and both current streams before switching. If the chosen version has disappeared, explain why and keep both streams playing. Never silently substitute another resolution. Once the switch starts, use W32–W34 for failure and cancellation. [Compare resolution choices](index.html#quality-trial).

<a id="w36"></a>**W36 · Option B · Selected 18 December 2026.** If the new 4K stream may stutter and no lower resolution is available, keep both original streams playing. Warn the viewer in the W31 chooser and offer “Watch in 4K” and “Cancel”. Give Cancel initial focus. Switch only after the viewer chooses 4K. Cancelling leaves both streams playing.

Use the warning for a playable stream. If the device cannot play it, follow W34. Stutter alone does not trigger W32 recovery. [Compare the 4K-only warning](index.html#only-4k).

<a id="w37"></a>**W37 · Option B · Selected 18 December 2026.** If a playable 1080p version becomes available while the W36 warning is open, automatically add “Watch at 1080p” above “Watch in 4K” and “Cancel”. Keep both original streams playing. Leave focus where it is and announce availability once.

Allow room for the expanded chooser when placing the warning. Keep its bottom edge fixed so neither existing button moves, even near the top of the window. Show the real resolution and recheck availability on selection under W35. Ignore late updates after dismissal. [Compare a new resolution arriving](index.html#late-quality).

<a id="w38"></a>**W38 · Option B · Selected 18 December 2026.** If the viewer chooses 1080p just as it becomes unavailable, keep both original streams playing. Replace the 1080p button with an explanation in the same space. Retain the stutter warning and keep “Watch in 4K” and “Cancel” in their original positions. A second tap where 1080p was must do nothing.

Announce the reason once and move keyboard focus to Cancel. Switch only on an explicit 4K choice after rechecking availability. If 4K is gone too, explain and offer Dismiss. Apply the same rule whether the lower resolution was present from the start or arrived during the warning. [Compare unavailable resolution choices](index.html#expired-quality).

<a id="w39"></a>**W39 · Option B · Selected 18 December 2026.** On desktop touch screens, give the channel header’s compact buttons adjacent 44 × 44 px tap areas. Keep the 30 px faces. When Search shows its label, retain its full width and give it a 44 px high tap area. Keep Search directly accessible.

Centre the controls in the 51 px area above the divider in the shared 52 px header. Keep the trailing face in place and the targets clear of the Windows caption buttons and pane splitters. Apply this to text channels with a coarse primary pointer. Fine pointers, phone, voice and active search headers keep their existing layouts. [Compare header tap areas](index.html#header-trial).

<a id="w40"></a>**W40 · Option B · Selected 18 December 2026.** In desktop text channels with a coarse primary pointer, show Threads, Pins and Notifications beside Members at 520 px of usable chat width. Keep Search one tap away as a magnifying glass through 559 px. Show the Search label from 560 px. Below 520 px keep the three tools in More. The compact layout keeps the folded actions.

Measure after reserving the Windows caption area where it shares the chat header. Start the labelled Search field at 120 px. Let it grow with the available width minus 442 px, up to 210 px at 652 px. Keep W39’s targets and shared centre line. Keep focus on Search when its label changes. Transfer focus between More and the visible tools as they fold or expand. W08 still applies to fine pointers. [Compare expansion order](index.html#header-expansion).

<a id="w41"></a>**W41 · Option B · Selected 18 December 2026.** In desktop text channels with a coarse primary pointer, wait until the W40 Search label is visible. Show the topic beside the channel name when at least 96 CSS px remain for topic text, or when the whole topic fits in less space. Count the divider, gaps and padding before measuring the text space. Use an ellipsis for longer topics. Hide the divider with the topic when neither condition holds.

Give the channel name and W39 controls priority. Keep the 52 px header and shared vertical centre across the server, chat, Members and Windows caption controls. Keep the full topic available to assistive technology. [Compare topic visibility](index.html#header-topic).

<a id="w42"></a>**W42 · Option C · Selected 18 December 2026.** On desktop touch screens, tap the channel name or its visible preview to read the full topic. Include the hash in the same button. Keep the existing appearance without an extra icon, even when W41 hides the preview. Keep the target at least 44 px square, size it to the content and leave the remaining header space free. A channel with no topic gets no extra control.

Show the full name and selectable, wrapping topic in a read-only popover. Preserve the channel heading. Give the button the channel name and describe it with the topic once. Expose its expanded state. Enter and Space open it with focus on the trigger. Escape, a second tap, an outside tap or tabbing away closes it. Keep the toolbar and header height fixed. [Compare ways to open the topic](index.html#header-access).

<a id="w43"></a>**W43 · Option B · Selected 18 December 2026.** In desktop text channels in the Windows app with a coarse primary pointer, leave at least 44 CSS px of clear header space immediately before the chat tools for dragging the window. Keep this space available when the topic is hidden. Count the existing 8 px gap toward the 44 px minimum. Exclude the native caption buttons and top resize edge.

Measure the W41 preview after reserving that space. Let a long channel name shorten when necessary. Keep the W42 name and preview tappable, the W39 tools on their shared centre line and the header 52 px tall. Leave the gap unmarked in the app. Web and fine-pointer layouts stay unchanged. [Compare Windows drag space](index.html#header-drag).

<a id="w44"></a>**W44 · Option B · Selected 18 December 2026.** On a docked desktop sidebar with a coarse primary pointer, let the server menu and Invite tap areas meet without overlapping. Centre the 32 px menu face and 30 px Invite face in 44 px tall buttons on the shared 52 px header line. Keep the menu target 8 px from the leading edge and its content at 16 px. Give Invite a 44 px square target extending 8 px towards the name and 6 px towards the divider. This preserves the full name space and leaves 4 px clear for resizing. When Invite is unavailable, extend the menu to that reserve.

Keep W43’s drag space before the chat tools. Leave fine pointers, drawers and phones unchanged. Check both sides of the seam, keyboard focus and the Windows resize edge. [Compare server controls](index.html#header-server-trial).

<a id="w45"></a>**W45 · Option C · Selected 18 December 2026.** Below 232 CSS px in a docked desktop sidebar with a coarse primary pointer, hide the repeated server icon in the header. Keep the icon in the rail and keep Invite beside the name whenever permitted. Restore the header icon at 232 px, including the compact preset. Use the same width boundary as the profile strip. Preserve W44’s tap areas and W43’s drag space.

Let the full name wrap in the server menu. Keep the accessible name intact as the icon changes. At 200 px with Invite, hiding the icon gives the name 106 px instead of 80 px. Check both sides of 232 px, with and without Invite and the optional icon. Leave fine pointers, drawers and phones unchanged. [Compare server names](index.html#header-name-fit).

<a id="w46"></a>**W46 · Option B · Selected 19 December 2026.** On a docked desktop sidebar with a coarse primary pointer, keep the 32 px Search or jump to field in a 44 px tall button. Extend the tap area 8 px above the face and 4 px below it. The field stays centred at y = 78 px with the first Members label or active search query. The target starts at y = 54 px and ends at the channel list’s clipping edge at y = 98 px. Keep the first unscrolled row at y = 104 px.

Use W04’s 8 px side insets, 16 px icon start and 40 px label start. Draw focus and pressed states on the field. Check taps on either side of the scrolling boundary, with shortcut hints on and off, and preserve focus when the primary pointer changes. Keep the fine-pointer field, drawers and phone controls unchanged. [Compare Jump tap areas](index.html#header-jump).

<a id="w47"></a>**W47 · Option B · Selected 19 December 2026.** In the docked desktop sidebar, keep “Search or jump to…” intact on touch and mouse. When shortcut hints are enabled, show the current shortcut only if the full label, gap and shortcut fit together. Hide the hint as a whole when space runs short and restore it as soon as it fits. Measure the actual text after a resize, shortcut change or font change. Keep the hint absent when disabled or unassigned.

Keep the shortcut active when its hint is hidden for space. Preserve the button’s accessible name, focus, W04 text start and W46 target. Expose the assigned keys through `aria-keyshortcuts` and hide the visual hint from assistive technology to avoid repetition. Check Ctrl K, a longer binding, an unassigned shortcut and pointer changes. [Compare Jump hints](index.html#header-hint-fit).

<a id="w48"></a>**W48 · Option B · Selected 19 December 2026.** In the docked desktop sidebar, centre the 20 px server icon on the same 24 px axis as the smaller Jump and channel icons. Start the server icon at 14 px, the exception to W04 and W44’s 16 px content inset. Keep the 6 px icon-to-label gap so the server name starts at 40 px, aligned with the Jump label and channel names. Without an icon, start the name at 16 px. This includes W45’s touch layout below 232 px.

Keep the button edges, the gap before the chevron and the shared header centre unchanged. Apply this to mouse and touch. Check long names and Invite permissions with and without a server image. Keep the drawers and phone layout separate. [Compare server icon alignment](index.html#header-mark-align).

<a id="w49"></a>**W49 · Option B · Selected 19 December 2026.** In the docked desktop sidebar, align the left edge of each participant’s 20 px avatar with the start of the voice room name at 40 px. Use a 32 px indent inside the channel surface, which starts at 8 px. Keep an 8 px gap after the avatar so the participant’s name starts at 68 px. Align any room subtitle with the room name.

Measure from the inside edge of the sidebar to the avatar box, excluding the speaking ring. Keep the 28 px mouse rows and W26’s 30 px touch rows, separate profile and LIVE targets, and centred mute and stream indicators. Check the narrowest sidebar with a long name, a muted microphone and a stream. The phone drawer keeps its own spacing. [Compare participant alignment](index.html#people-indent).

<a id="w50"></a>**W50 · Option C · Selected 19 December 2026.** Below 232 CSS px in the docked desktop sidebar, put the crossed microphone before the participant’s avatar. Centre the 14 px icon on the channel icon column, 24 px from the inside edge. Use that position for muted people with and without a stream, on both mouse and touch. Keep the icon vertically centred in the row.

The mic indicates status. It adds no action or tab stop. Keep the mute state in the profile button’s accessible name, W49’s 40 px avatar and 68 px name starts, and the separate LIVE target. At 200 px, a muted streamer has 49 px for their name. Check 231 and 232 px, keyboard focus and the watched and viewing-limit badges. [Compare narrow sidebar mute icons](index.html#people-mute).

<a id="w51"></a>**W51 · Option B · Selected 19 December 2026.** Keep the crossed microphone before the avatar at every docked desktop sidebar width. Extend W50’s 24 px centre line through the compact and default widths and up to 380 px. Use the same column for muted participants with and without a stream. Keep LIVE at the trailing edge.

Widening the sidebar must never shorten the name or move the mic across the row. At 232 px a muted streamer has 81 px for their name, and at 264 px they have 113 px. Check both row heights, focus during resize, a busy room and all three stream badge states. [Compare mute positions across widths](index.html#people-mute-wide).

<a id="w52"></a>**W52 · Option A · Selected 19 December 2026.** In the docked desktop voice list, show a moderator mute as a red crossed mic with a small shield over its lower right corner. Centre the 14 px mic on W51’s 24 px axis. Use a 9 px shield badge with 1 px padding. Let the badge extend 5 px to the right and 4 px below the mic, with its background matching the row at rest, on hover and during a press.

Keep the avatar, name and LIVE target in place. The shield costs no name space. Keep “Muted by a moderator” in the tooltip, the profile and the profile button’s accessible name. The mark is informational and adds no tab stop. Show it ahead of an ordinary mute when both apply. Check legibility at actual size, in forced colours and at 1.25× and 1.5×. [Compare moderator mute marks](index.html#people-moderator).

<a id="w53"></a>**W53 · Option B · Selected 19 December 2026.** In the docked desktop voice list, leave the space before another participant’s avatar blank when Noise has neither a mic track nor a mute report for them. A missing track alone cannot tell us whether they chose Listen only or muted themselves. Keep “Mic status unknown” in the profile and the profile button’s accessible name.

Keep the avatar and name at 40 and 68 px as the status changes. Show a confirmed mute on W51’s 24 px axis, with W52’s shield when a moderator muted the person. A blank space makes no claim that the mic is on. [Compare unknown mic states](index.html#people-no-mic).

<a id="w54"></a>**W54 · Option C · Selected 19 December 2026.** In Listen only, show neutral headphones before your own avatar in the docked desktop voice list. Centre the 14 px headphones in the row on W51’s 24 px axis. Keep the avatar, name and LIVE badge in place. Say “Listening only · Mic off” in your profile and tooltip and include the state in the profile button’s accessible name.

The headphones are informational. Keep V21’s crossed mic on the profile control that turns on the microphone. Show one mark at a time, giving W52’s moderator mute first priority and crossed headphones for deafen next. Return to plain headphones when those restrictions clear and you’re still listening only. Use this symbol only for your own known state. Keep W53 for unknown remote states. [Compare Listen only rows](index.html#people-listener).

<a id="w55"></a>**W55 · Option B · Selected 19 December 2026.** In the docked desktop sidebar, show a neutral 14 px monitor before the avatar of someone streaming in a room without joining its voice call. Centre it on W51’s 24 px axis. Keep the 40 px avatar and 68 px name starts and the separate LIVE button. List these people after the voice participants, without a new heading. The count includes only people in voice.

Use the monitor when the host supplies a separate voice list and the publisher of an original video track is absent from it. A missing microphone or a combined member list alone cannot establish this. Keep the monitor informational. Explain “Streaming without joining the call” in the tooltip and accessible name. Include the room in the profile and keep Watch available there. [Compare streaming outside voice](index.html#people-share-only).

<a id="w56"></a>**W56 · Option C · Selected 19 December 2026.** In the docked desktop Members pane, give people who stream without joining voice a separate “Streaming only” group after the voice rooms and before Online. Hide the group when empty. Count its members once and keep each room’s voice count consistent with W55. Show each person once in the Members total.

Use the existing 36 px group heading and 44 px member row. Keep avatars at 16 px and names and activity at 58 px. Show a 12 px monitor with “Streaming · Lounge” using the room’s actual name. Give the full activity in the profile and accessible name. The row opens the profile, where Watch remains available. [Compare Members groups](index.html#member-streams).

<a id="w57"></a>**W57 · Same-channel rule · Clarified 19 December 2026.** A person who is both in a voice call and broadcasting a stream must do both in the same channel. Show them once in that voice group. Keep W55 and W56 for someone streaming without a call. Watching another person’s stream is a separate activity.

<a id="w58"></a>**W58 · Option A · Selected 19 December 2026.** In docked desktop Members, keep “Streaming in Lounge” under the name of a person streaming in their voice channel, using the actual room name. Keep the 44 px row and show the mute only in the profile. Give the profile status in full for both visual and screen reader access. Say “Muted” for a confirmed mute and “Muted by a moderator” when applicable. A missing microphone alone does not establish a mute.

Keep W51 and W52’s sidebar marks, W56’s Streaming only group and the profile’s Watch action. [Compare mute details in Members](index.html#member-streams).

<a id="w59"></a>**W59 · Option B · Selected 19 December 2026.** In a desktop profile, let the full streaming activity and room name wrap beside the avatar. Show a confirmed mute on a separate line below the activity, aligned with the name. Use the secondary text colour and the same type size as the activity. Keep “Muted by a moderator” together whenever it fits. When no mute is confirmed, omit the mute text. Keep both lines available to screen readers.

[Compare desktop profile status layouts](index.html#profile-activity).

<a id="w60"></a>**W60 · Option B · Selected 19 December 2026.** When a streamer mutes or unmutes in an open desktop profile, hold the bottom edge still. Grow or shrink the card above the volume slider and actions so those controls stay under the pointer. Keep W59’s whole mute line visible. If the upper edge reaches the available window boundary, including the Windows caption, move the controls down only by the remaining distance needed.

Update the status in place. Preserve focus, the current volume and any slider drag. [Compare profile positions](index.html#profile-update).

<a id="w61"></a>**W61 · Option B · Selected 19 December 2026.** In another person’s desktop profile, keep Message on the left and first in the action row’s keyboard order. Show Watch on the right while a stream is available, before the moderation shield when present. Keep at least the standard 8 px gap. When Watch appears or disappears, keep Message and moderation in place and preserve W60’s vertical alignment.

Track focus by action. If Watch vanishes while focused, return focus to Message. [Compare profile actions](index.html#profile-actions).

<a id="w62"></a>**W62 · Option C · Selected 19 December 2026.** When you can invite someone to your voice call from their desktop profile, put an add-person button between Message and Watch in the W61 row. Give it the accessible name “Show voice invitation”. The first activation reveals a full-width button above the row, such as “Invite to Studio”. Wrap the full room name. Only a separate activation of that named button sends the invitation.

Expose the expanded state, focus the revealed button and ignore held Enter repeats. Escape or another press on the icon closes the invitation and returns focus to the icon without sending. Keep Message left, Watch right and the optional moderation shield last. [Compare invitation layouts](index.html#profile-invite).

<a id="w63"></a>**W63 · Option B · Selected 19 December 2026.** If a moderator moves you to another call while the W62 invitation is open, replace the named button with plain text in the same space, such as “Now in Workshop · No invite sent”. Keep that spot free of controls so a tap already in progress cannot send or change the volume. Keep the note until you reopen Invite or close the profile. Let a long room name wrap upward with the W61 action row in place.

Mark the invitation collapsed. If the old button had focus, return it to the add-person icon. Ignore repeated Enter presses. When you reopen Invite, show the new room and require a separate press to send. Recheck the connected room ID and the recipient’s eligibility before sending. [Compare call changes](index.html#profile-move).

<a id="w64"></a>**W64 · Option B · Selected 19 December 2026.** In desktop profiles, group the add-person icon with Message on the left. Leave the standard 8 px gap between the two controls. Keep Watch and the optional moderation shield on the right, with the flexible space between groups. The icon stays put when a stream starts or stops, including when neither right-hand control is present.

Keep keyboard order consistent with the visible controls. When streaming changes, preserve an open invitation or W63’s note. Keep focus on the icon or the named button if it was there. If Watch disappears while focused, return focus to Message. [Compare Invite and Watch positions](index.html#profile-watch).

<a id="w65"></a>**W65 · Option B · Selected 19 December 2026.** On desktop with a coarse primary pointer, keep the 28 px faces for Message, Invite, Watch and moderation. Centre each in a tap area at least 44 × 44 px. Leave at least 8 px between tap areas. Keep Invite beside Message on the left through changes to Watch and moderation. Use the 8 px above and below the row so the closed profile keeps its height and the buttons stay on the same centre line as in W64.

Give the revealed invitation and W63’s replacement note at least 44 px of height. Leave 8 px clear above the bottom targets. Grow the card upward when space permits. Draw keyboard focus on the compact face. Keep the mouse layout and phone rules unchanged. [Compare desktop profile tap areas](index.html#profile-taps).

<a id="w66"></a>**W66 · Option B · Selected 19 December 2026.** In another person’s desktop profile on a touch screen, keep the volume reading, Reset and mute in a 44 px row. Put the full-width slider in a second 44 px row, with 8 px between rows. Keep Reset and mute at least 44 × 44 px with an 8 px gap. Align the slider with the profile content edges and leave the W65 actions below it.

Keep the slider and mute in place as Reset disappears at 100% and returns at other values. Preserve the 0–200% range, 5% steps, mute and restore. When Reset hides after activation, return keyboard focus to the slider. Keep the compact mouse layout. [Compare volume layouts](index.html#profile-volume).

<a id="w67"></a>**W67 · Option B · Selected 19 December 2026.** On a desktop touch screen, use a 20 px round handle for the member profile volume slider. Centre it on the 4 px track inside W66’s full-width, 44 px tall input. Keep the 2 px ring inside the handle and the size steady during hover and drag. Preserve the 0–200% range and 5% steps. Use the native slider in forced colours and keep the 12 px handle for a mouse. [Compare handle sizes](index.html#profile-thumb).

<a id="w68"></a>**W68 · Option B · Selected 19 December 2026.** In Voice & audio on a desktop touch screen, keep the Voice, Microphone and Soundboard volume sliders beside their labels in the 240 px control column. Use W67’s 20 px round handle on a 4 px track inside a 44 px tall input. Keep the existing row height. Align the right edge of each percentage with the controls above and reserve four characters so the track stays still. Preserve V10’s placement and V11’s scales, the 12 px mouse handle, native forced colours and the phone layout. [Compare settings sliders](index.html#settings-volume-touch).

<a id="w69"></a>**W69 · Option B · Selected 19 December 2026.** On a desktop touch screen while watching one stream, keep the 28 px volume bar and use a 20 px round handle. Give the speaker a 44 × 44 px tap area and the slider a 44 px high input with 8 px between them. Keep the range at 0–100% in 1% steps. Centre the bar on the same line as the video actions when they sit side by side.

Use a 120 px slider when space allows. In the trial it grows from 90 px at a 510 px picture width to 120 px at 540 px. Below 510 px the volume button opens the bar above the controls, with at least 8 px between tap areas. For narrow pictures, apply [W74](index.html#stream-width-touch) to the expanded bar. Escape closes it and returns focus to the button. Preserve mouse, phone and two-stream layouts. [Compare stream volume bars](index.html#stream-volume-touch).

<a id="w70"></a>**W70 · Option A · Selected 19 December 2026.** In Focus on a desktop touch screen with one stream, keep the 32 × 28 px icon buttons at the bottom right and give each an adjacent 44 × 44 px tap area. Leave 12 px between the visible buttons. Give the labelled Stop watching button the same 44 px tap height and enough width for its text. Keep the controls centred 26 px above the picture edge, in line with W69’s volume bar, and the Fullscreen button face 12 px from the right edge.

When volume opens above the row, leave 8 px clear between the tap areas. Keep the existing action order. Preserve the mouse, phone, Grid and two-stream layouts. [Compare action spacing](index.html#stream-action-touch).

<a id="w71"></a>**W71 · Option B · Selected 19 December 2026.** On a desktop touch screen while watching one stream, shorten “Stop watching” to “Stop” when the picture gets narrow. Keep the × beside the text and show it alone only when the short label no longer fits. Keep the accessible name “Stop watching” throughout. This action stops playback only for the viewer. Keep W69’s slider, W70’s adjacent targets and keyboard focus in place as the label changes.

In the English example with audio and Pop out, the full label fits from 559 px and “Stop” from 313 px. Measure the available space and actual text for other fonts, languages and action sets. [Compare Stop labels](index.html#stream-stop-touch).

<a id="w72"></a>**W72 · Option B · Selected 19 December 2026.** In Focus with one stream on a desktop touch screen, keep the bottom row over the picture. When the available actions no longer fit, show Stop watching, More, Volume (with audio) and Fullscreen. Put Stats, Pop out (when available) and Theater under More, in that order. Keep the 44 px tap areas and the 26 px centre line. Escape closes More and returns focus to its button.

Allow 6 px clear at each end. Six icon targets need 276 px of picture width, five need 232 px and four need 188 px. Count the available actions before folding them. Keep W71’s accessible name on the ×. Preserve mouse, phone, Grid and two-stream layouts. [Compare short windows](index.html#stream-overflow-touch).

<a id="w73"></a>**W73 · Option A · Selected 19 December 2026.** In Focus with one stream on a desktop touch screen, keep the playback buttons in place when Volume opens. If the bar’s tap area would leave less than 8 px below the top labels, temporarily hide LIVE, the streamer’s name and the quality label together. Keep the stream’s accessible name available. Restore all three labels when Volume closes, including on Escape, and return keyboard focus to Volume on Escape.

In the example the labels end 40 px below the picture’s top edge and the open bar’s tap area reaches 100 px above its bottom edge. Hide the labels below 148 px of picture height and keep them at 148 px or taller. Preserve the 8 px gap above the playback buttons. [Compare volume layouts](index.html#stream-sound-touch).

<a id="w74"></a>**W74 · Option B · Selected 19 December 2026.** In Focus with one stream on a desktop touch screen, keep the expanded volume bar on the video. Align its right edge with Fullscreen, 12 px inside the picture, and leave at least 12 px clear on the left. When space runs out, hide the percentage first. Shorten the slider only after the remaining controls no longer fit. Keep the 20 px handle, the 44 px tap height, the 8 px gap to the speaker and the accessible value in 1% steps.

In the example, show the percentage from 246 px of picture width. Below that, keep the full 120 px slider down to 208 px, then shorten it by 1 px per pixel of lost width. At 188 px it measures 100 px. This refines W69’s expanded bar and preserves W72’s playback buttons and W73’s label behaviour. [Compare narrow volume bars](index.html#stream-width-touch).

While Volume is open, a resize keeps its value and focus. During a drag, hold the slider’s position, width and percentage layout until release or cancellation, then fit the bar to the new picture. Resizing alone must never change the volume.

<a id="w75"></a>**W75 · Option C · Selected 19 December 2026.** On a desktop touch screen with one stream in Focus, when W74 hides the percentage, briefly show the exact level in place of the speaker icon beside the slider. Keep the speaker’s mute action, accessible name and 44 px tap area unchanged. Keep the slider and playback buttons still. The slider announces the value once, so hide the temporary digits from assistive technology.

Show the number during a drag or keyboard adjustment. In the example the speaker icon returns about 800 ms after release or the last key change. Restore it immediately on blur, Escape or mute. When the regular percentage fits, keep the icon visible throughout. [Compare adjustment feedback](index.html#stream-level-touch).

<a id="w76"></a>**W76 · Option B · Selected 19 December 2026.** In Focus with one stream on a desktop touch screen, when the picture is too short to show several readings between the labels and playback buttons, hide LIVE, the streamer’s name and the quality label while Stats is open. Below 184 CSS px of picture height, use that space for a scrollable Stats panel inside the picture. Keep the stream’s accessible name, participant strip and playback buttons in place.

Inset the panel 12 px from the top and sides. Leave 8 px above the bottom tap areas. Scroll the readings independently and keep the scroll position on resize. Stats and Volume close each other. Restore the labels when Stats closes unless W73 hides them for Volume. Escape returns focus to the opener, including More when opened through its menu. [Compare Stats panels](index.html#stream-stats-touch).

<a id="w77"></a>**W77 · Option B · Selected 19 December 2026.** On desktop touch with one stream in Focus, when Stats is under More, replace More with a highlighted Stats button while the panel is open. Keep the same 44 px tap area and centre line. Expose Stats as pressed and connect it to the panel. Tap it once to close Stats and restore More in the same spot. Pop out and Theater are available again once Stats closes.

Keep focus in the scrollable readings on open. Escape returns focus to the restored opener. If the picture now fits the full row, use the direct Stats button in place of More. Opening Volume also restores More and moves focus to the slider. [Compare ways to close Stats](index.html#stream-close-touch).

<a id="w78"></a>**W78 · Option A · Selected 19 December 2026.** On desktop touch with one stream in Focus, tapping the video quality reading always opens Stats in one tap, including when the chart is already in the playback row. Keep Stats accessible through the row or More as well. Give the quality button a 44 px minimum tap height and width. Align its 28 px face with Fullscreen, 12 px inside the right edge, and centre it 26 px below the top edge.

Keep the full reading and “Open stats” in the button’s accessible name. Opening Stats moves focus to the readings. When W76 hides the top labels, use the highlighted chart to close Stats. Escape restores the labels before returning focus to the quality button if it opened Stats. [Compare quality shortcuts](index.html#stream-quality-touch).

<a id="w79"></a>**W79 · Option A · Selected 19 December 2026.** On desktop touch with one stream in Focus, drop the codec first when the quality reading crowds the streamer’s name. If the name still needs space, drop the frame rate and keep the resolution. Preserve a measured **0 fps** in text, even when it must replace the resolution. Keep LIVE, the name and the quality button on the same line. The button keeps W78’s tap area, full accessible reading and one-tap access to Stats.

Measure the available space against the actual text. The example keeps the full name or at least 44 px of longer names when possible. A reading can step from H264 · 1440p144 to 1440p144 to 1440p. Truncate a long name with an ellipsis and keep the full name accessible. [Compare name and quality fit](index.html#stream-fit-touch).

<a id="w80"></a>**W80 · Option A · Selected 19 December 2026.** On desktop touch with one stream in Focus, show a chart icon in the quality button while the video connects, even when the sender has announced a codec. Keep the 28 px face, right alignment and 44 px tap area from W78. Give it the accessible name “Open stats · No reading yet”. Omit the status dot until the decode state is known.

Opening Stats shows “Waiting for video” and labels any sender-provided codec as advertised. Replace the chart with the first available reading in place. For example, show 720p when the decoded size arrives and add the frame rate when measured. Preserve an open panel, keyboard focus and the button’s right edge. A measured 0 fps stays visible under W79. [Compare connecting states](index.html#stream-start-touch).

<a id="w81"></a>**W81 · Option B · Selected 19 December 2026.** On desktop touch with two equal streams, show Volume on the picture whose game audio you are listening to. Keep the sound switch on each picture that has game audio. Only one stream plays game audio at a time. Leave voice volume alone.

Place Volume immediately before Fullscreen. Open its slider above the playback row, keeping the buttons centred 26 px from the bottom and 8 px clear of the slider’s tap area. Escape closes the slider and returns focus to Volume. Switching sound closes the old slider and recalls the other streamer’s saved level. Muting leaves both streams silent. [Compare volume placement](index.html#duo-volume-touch).

<a id="w82"></a>**W82 · Option B · Selected 19 December 2026.** On desktop touch with two equal streams, shorten both sound switches together. Start with “Game audio on · Mute” and “Listen to game”. When either label runs out of room, use “Mute” and “Listen” on the same step. If either short label still cannot fit, use icons on both pictures. Apply the same rule side by side or stacked.

Measure the actual text against each picture’s controls, including Volume on the audible stream. If only one stream has game audio, fit that switch on its own. Preserve each 44 px tap area, the 26 px centre line, the accessible name and the pressed state. At the 232 px minimum in the browser, the icon tap areas may meet without overlapping. [Compare sound labels](index.html#duo-switch-touch).

<a id="w83"></a>**W83 · Option B · Selected 19 December 2026.** On desktop touch with two equal streams, use the sliders icon on the audible stream’s Volume button beside Fullscreen so it stays distinct from the speaker on the left sound switch when W82 shortens labels to icons. Keep the sliders icon across two-stream widths.

Preserve the 32 × 28 px face centred inside W81’s 44 px tap area on the 26 px centre line, its accessible opener label and expanded state, the slider above the row, and the mute speaker inside the bar. Keep single-stream and phone controls separate. [Compare Volume icons](index.html#duo-volume-icon).

<a id="w84"></a>**W84 · Option B · Selected 19 December 2026.** On desktop touch with two equal streams, return the quality reading to the top line beside LIVE and the streamer’s name (fitted by W79, retiring the 48 px drop on touch). Tapping the reading opens Stats in place on that picture and replaces the reading with a highlighted chart button in the same top-right 44 px tap area (`right: 6px; top: 4px`, 32 × 28 px face at 12 px inset) so one tap closes Stats. Enable the `S` shortcut in two streams as well.

Below 184 px of picture height (328 px wide at 16:9), hide LIVE and the streamer’s name while Stats is open and inset the scrollable panel 12 px from the top and left, 58 px from the right (8 px clear of the close button) and 56 px from the bottom (8 px clear of the playback row). From 184 px tall, keep LIVE, the name and the highlighted chart visible above a full-width panel (`top: 56px; bottom: 56px`). Both streams can hold Stats open at once, or Stats on one and Volume on the other; opening Volume closes Stats on that picture only. When Volume opens on a picture shorter than 156 px (278 px wide), hide the top row and quality button so top and bottom 44 px targets stay at least 8 px apart. Tapping or scrolling inside Stats or Volume never leads the stream; Escape closes only the active panel and returns focus to that stream’s quality button. Keep forced-colour borders on the status dot and pressed close button. [Compare quality actions](index.html#duo-stats-touch).

<a id="w85"></a>**W85 · Option B · Selected 19 December 2026.** On desktop touch in 3:1 Focus with two streams, the lead picture inherits W69–W80 by picture width and shows W81’s Listen switch without a slider whenever the smaller stream holds game audio. Keep visual and DOM order aligned with the lead first. On the smaller stream, tapping the picture swaps it into the lead while keeping game audio on the same stream; show only two 44 × 44 px targets centred 26 px from the bottom with an 8 px gap — Stop ×, then a Listen/Mute switch (with pressed state) when the stream has game audio. Stats, Pop out, Theater, Fullscreen and the level slider stay on the lead.

Below 96 px of picture height (such as `126 × 71` in an 820 × 560 stacked stage), hide LIVE and the name on the smaller picture while keeping the full accessible name on the tile so top labels never collide with the bottom targets. Stopping the smaller stream leaves single-stream Focus without switching sound; tapping Stop or Sound never swaps the lead. Keep forced-colour borders and pressed outlines on both targets. [Compare smaller-stream controls](index.html#focus-secondary-touch).

<a id="w86"></a>**W86 · Option B · Selected 19 December 2026.** On desktop touch, keep a one-tap two-segment layout switcher (`Grid | Focus`) in the voice stage header at every width instead of folding it into a `⋯` Layout menu below 1100 px. From 820 to 1099 px (`compact`), render the two segments icon-only at `44 × 44 px` each inside a `34 px` visual track; from 1100 px (`regular`), show icons and labels with `44 px` tap height. Keep every header button at least `44 × 44 px` inside the `52 px` header, `>= 8 px` apart between tool groups, and at least `8 px` clear of the `138 px` Windows caption reserve (`app-region: no-drag`). Tapping the lead picture in 3:1 Focus does nothing.

Returning to two equal streams must preserve game audio, open Stats and the previous lead on their streams, and must not change what a single surviving stream does: if one of the two streams stops later, the remaining stream stays in Focus rather than dropping into the participant grid. Keep forced-colour borders and active segment outlines. [Compare Focus return controls](index.html#focus-return-touch).

<a id="w87"></a>**W87 · Option B · Selected 19 December 2026.** On desktop touch, the left segment of the W86 B stage switcher follows the stream count: show `Grid` with the 2×2 icon (`aria-label="Participant grid"`) when one watched stream can switch to the participant grid, and `Equal` with a two-pane icon (two separate equal rounded rectangles with a clear gap, distinct from Theater’s `panel` sidebar, `aria-label="Equal streams"`) when two or more tiles are on stage. Keep `Focus`, segment position, and size fixed; reserve a `78 px` minimum segment width at 1100+ px so relabelling between `Grid` and `Equal` causes `0 px` header shift, and update the button in place so keyboard focus stays on the segment.

Hide the switcher completely when only one layout exists (`0` streams, or own preview only) so touch never shows a disabled or no-op segment. Leaving Focus ends Theater without restoring it on return. Starting and stopping your own share while watching must keep the surviving watched stream in Focus rather than dropping it into the participant grid. Mouse layout menus reuse the same `Grid` / `Equal` names. [Compare switcher labels](index.html#stage-switcher-label).

<a id="w88"></a>**W88 · Option B · Selected 19 December 2026.** When sharing your screen while watching two remote streams (desktop mouse and touch), move your own share preview into your existing `"You"` participant strip tile (`124–184 × 104 px`, LIVE badge, `"Preview paused"` overlay on blur) so the stage never exceeds two watched streams and W81–W87 apply unchanged at full picture size (`566 × 318` Equal, `850 × 478` Focus lead at 1240×800). Tapping or activating the strip self-view opens the Sharing menu (`>= 44 px` rows; Escape closes and returns focus to the self-view). Your own preview cannot lead when two remote streams are watched.

Keep watched streams in watch order with visual and DOM order matching (lead first in Focus). Starting your own share while two watched streams are in Focus keeps Focus and the current lead. When one of the two watched streams stops, return your own preview cleanly to the stage alongside the surviving watched stream. With zero or one watched stream, your own preview remains a stage tile as today. [Compare 3-tile own preview](index.html#three-tile-own-preview).

<a id="w89"></a>**W89 · Option C · Selected 19 December 2026.** When your own share preview is a stage tile (alone, Equal, smaller or lead), preserve W85/W86 picture-tap semantics (Equal leads, smaller swaps, alone/lead is a no-op) and apply the fitting rules to both touch and mouse pointers. Move the quality reading to a single `44 × 44 px` button top-right (W78 position, `28 px` face), fitted by W79 and collapsing to status dot + chart icon below `260 px` (W80), with the full reading and limit reason in its accessible name. One tap opens the Sharing menu with a sender-health block at the top (full reading, limit reason in words, target and grant) directly above Change source, Quality, Hide preview and Stop sharing (`>= 44 px` rows; Escape returns focus to the quality button).

Clamp the top-left title so the viewer count never overflows off-tile; hide LIVE, title and viewer count below `96 px` height (`126 × 71`) while keeping the `44 px` quality button. Keep the bottom-left constraint sentence from `510 px` wide (now clear with no bottom-right chip). Use a neutral status dot for non-fault states (`Waiting for viewers`, `Measuring upload…`) and set `pointer-events: none` on native preview iframes so picture taps reach the tile. Keep forced-colour borders on the dot and expanded quality button. [Compare own preview controls](index.html#own-preview-touch).

<a id="w90"></a>**W90 · Option B · Selected 19 December 2026.** On desktop (mouse and touch) from `820` to `1099 px`, dock room chat beside the voice stage at a fixed `280 px` (the existing splitter minimum) and re-fit the stage beside it so watching and chatting work together down to the `820 × 560` minimum window with zero occlusion of W69–W89 controls. At `700–819 px` (`narrow`), open room chat as a modal drawer with a scrim, outside-tap dismissal, inert stage controls, and an unread dot on the Chat toggle so the stage reserve and chat panel do not starve each other; from `1100 px` (`regular`) keep the existing `340 px` resizable dock.

Suppress composer auto-focus when opening chat via coarse-pointer tap so the software keyboard never pops up unasked. Pressing Escape closes chat and returns focus to the Chat toggle; playback, game audio, lead, open Stats, drafts, and scroll position survive toggling chat and crossing the `819/820` and `1099/1100` boundaries. Include `.chat-panel` in native Windows video cutout regions when displayed over native playback. [Compare room chat placement](index.html#room-chat-compact).

<a id="w91"></a>**W91 · Option C · Selected 19 December 2026.** In the Go live and Change source sheets, pin the header and footer so `Cancel` and footer `Go live` stay visible at `scrollTop = 0` from `820 × 560` to `1240 × 800`. Compact the settings into a `46 px` four-segment Quality row (`720p30`, `1080p60`, `1440p60`, `Custom`) and a single `44 px` row combining the Audio selector, `Show cursor`, and `HDR` with a single-line audio hint, targeting `<= 520 px` total height so default framed (`268 px` Windows picker iframe) and unframed sheets fit inside `820 × 560` with `0 px` scroll and an unobscured `>= 98%` picker frame (falling back to a single body scroll only when Custom or header notices expand).

Key touch sizing on `pointer: coarse` and `body[data-layout="phone"]` (fixing the `600 px` cutoff) so every host target (`Close`, tabs, quality segments, selects, checkbox labels, `Cancel`, `Go live`) is at least `44 px`. On `body[data-chrome="custom"]` below `1052 px` wide, offset the sheet header’s right edge so `Close` stays at least `8 px` clear of the `138 px` Windows caption reserve. Add forced-colour selection borders on source cards, tabs, and quality segments. In-frame native picker targets (`Go live`, tabs) remain a separate Windows app release item. [Compare Go live sheet layouts](index.html#golive-sheet-touch).

During a Windows share, reuse this sheet to change sound independently of the picture. Selecting Another app enables the native window picker. Keep Cancel and Apply in that frame. A trusted press on Apply after a valid selection authorizes the change. Moving focus, picking a window, or closing the sheet cannot change the captured audio. [Compare the two sound sources at 820 × 560](quickfire/alerts.html#app-sound).

<a id="w92"></a>**W92 · Option A · Selected 19 December 2026.** On a phone turned sideways while watching a stream in a call (`body[data-layout="phone"][data-call="on"][data-stream-fill="true"]`), keep the filled picture and add one `44 × 44 px` mic toggle (`.glass.ibtn.stream-mic`) as the first button of `.stream-actions` immediately before Volume (hidden when not in a call). Use `#i-mic` at rest and `#i-micoff` with `--on-media-red` over `--media-red-soft` + `--glass-strong` when muted (`>= 9.74:1` contrast, `aria-pressed="true"`, matching dock mute/deafen rules), leaving `>= 221 px` clear of Stop even with two streams at `568 × 320`. Fix the `600 px` cutoff in `streaming.css:178` so landscape decode-warning buttons also stay `>= 44 px` tall. [Compare phone landscape watching](index.html#phone-landscape-watch).

<a id="w93"></a>**W93 · Option A · Selected 20 December 2026.** On portrait phones watching two streams, hide the pager arrows and page indicator while Stats or Volume is open. Keep swipe navigation available. When the pager is visible, use a speaker on the dot for the audible stream. [Compare the phone pager](quickfire/mobile-updates.html#W93).

<a id="w94"></a>**W94 · Option A · Selected 20 December 2026.** On phones up to 700 CSS px tall while watching a stream in portrait, keep the picture, people strip and call controls in view. Give chat more room with a single composer row containing +, the message field and Send. Put attachments, emoji and GIFs under +. [Compare the 320 × 568 layouts](quickfire/short-phone.html).

<a id="w95"></a>**W95 · Option A · Selected 20 December 2026.** In phone search, place 44 px previous and next buttons around the result position. Keep Results available as an icon at 320 px. Replace Back with an × named “Close search”. [Compare Search, Threads, Pinned and updates](quickfire/mobile-updates.html#W95).

<a id="w96"></a>**W96 · Option B · Selected 20 December 2026.** Open Threads and Pinned in bottom sheets on phones. Closing a thread opened from the list returns to that list. Offer Undo after unpinning.

<a id="w97"></a>**W97 · Option A · Selected 20 December 2026.** In the update dialog, Later and Escape dismiss until the next launch. “Skip this version” persists for that version. Keep a quiet update dot in Settings. Use the same in-app installation flow from the launcher, Settings and the dialog. For host-only releases and versions without a supported verified installer, offer the manual download instead.

<a id="w98"></a>**W98 · Option A · Selected 20 December 2026.** Reset all keys and Delete theme take effect immediately. Give each a visible Undo action that restores the prior bindings or the deleted theme and its previous selection.

<a id="w99"></a>**W99 · Option A · Selected 20 December 2026.** On phones, keep Keybinds, shortcut hints and the shortcut sheet hidden until the first physical keypress. Typing with the on-screen keyboard should leave these tools hidden.

<a id="w100"></a>**W100 · Option A · Selected 20 December 2026.** Keep the expired invite notice and any known inviter and server details on the card. Offer “Use another invite link” and “Sign in to {server}”. A server key mismatch remains a separate blocked state.

<a id="w101"></a>**W101 · Option A · Selected 20 December 2026.** Show the host in the sign-in header on every route. When arriving from a verified invite, include the server mark, server name and matching key status. [Compare preferences and account access](quickfire/settings-entry.html).

<a id="w102"></a>**W102 · Option A · Selected 20 December 2026.** When a session expires, keep the workspace read-only behind an in-place sign-in dialog. Show the W101 server identity and the current username. Ask for the password only. On successful sign-in to the same account, restore the drafts and reading position. Offer “Use a different account” without carrying drafts into another account. Guests get “Join again with an invite”.

<a id="w103"></a>**W103 · Option A · Selected 20 December 2026.** Save each role edit automatically. Save the name on Enter or when the field loses focus. Preserve pending edits through refreshes and save failures. Before granting Administrator to a role or moderation permissions to `@everyone`, ask for confirmation. Cancelling leaves the grant unchanged.

<a id="w104"></a>**W104 · Option A · Selected 20 December 2026.** Focus Cancel when an irreversible confirmation opens. Enter on that initial focus cancels. Put the destructive action after Cancel in the tab order and require explicit activation. Keep Enter available for text entry in multiline fields. [Compare sessions, roles and deletion](quickfire/session-roles.html).

<a id="w105"></a>**W105 · Option A · Selected 20 December 2026.** Give server owners a separate, initially collapsed “Stream diagnostics” card below the Health chart. Stack transport readings and client reports in rows. Distinguish no recent streams from an active stream with no client reports. Explain that reporting is optional. When the host cannot supply diagnostics, say they are unavailable.

<a id="w106"></a>**W106 · Option B · Selected 20 December 2026.** When Close sends Noise to the Windows tray, keep the call connected. On the first such close, explain that Noise is still running and show the actual call and mic state. Keep the tray icon updated for live mic, muted, deafened, sharing and unread states. Preserve the existing exit preference and explicit Quit action.

<a id="w107"></a>**W107 · Option B · Selected 20 December 2026.** Replace Windows app downloads on phones with an “Install Noise” page. Offer the browser’s install action when available and show Share → Add to Home Screen instructions on iPhone. Hide unsupported notification controls until Noise can deliver those notifications. [W237](#w237) adds delivery in the installed app and supported Android browsers. [Compare Health, Windows and phone installation](quickfire/health-install.html).

<a id="w108"></a>**W108 · Option A · Selected 20 December 2026.** On web browser sign-in (`#login`) and in-place re-authentication (`#reauth`) for registered accounts, offer an unchecked `label.auth-remember` checkbox (“Remember this device for 7 days”) immediately after Password and before the primary “Sign in” button. Keep it off by default so shared browsers stay tab-scoped unless explicitly opted in. W120 sets the same seven-day server deadline for both choices. Remember controls whether the browser can restore the session after the tab closes. Omit the checkbox for guest invite sign-in and in the Windows desktop app, where native sign-in storage stays separate. A fresh unchecked sign-in clears the previous remembered browser session. Signing out clears the matching credential and leaves a different account’s remembered session alone.

Use the shared roles in `src/browser/client.css`: a 16 px (`--sp-8`) native checkbox with `--amber` accent, `--action-gap` (8 px) before its `--fg2` (`--fs-6`, weight 500) label, 2 px `--focus` outline on keyboard focus, and a `--tap` (44 px) minimum row height on phones and coarse pointers. Unselected alternatives stay in the library: Option B remembers every registered browser sign-in automatically for 7 days (shorter form, but persists sessions on shared computers without consent), and Option C uses a duration selector (adds choice and height to both `#login` and `#reauth` and extends beyond the 7-day cap). [Compare browser remembering and session lock](index.html#session-remember-lock).

<a id="w109"></a>**W109 · Option A · Selected 20 December 2026.** When a session ends and locks a workspace (W102), keep immediate local teardown of microphone capture, voice and screen sharing, and state what ended in both `#session-banner` (`#session-banner-text` inside `.superseded-banner`, `role="alert"`) and `#reauth-note` (`.auth-note`, linked via `aria-describedby`):

- Idle lock: “Your session ended. Saved public messages are read only.” (or “Your 7-day sign-in on this browser ended. Saved public messages are read only.” with matching reauth note when a remembered 7-day browser session expires).
- Voice call ended: “Your session ended and disconnected your voice call. Saved public messages are read only.” Reauth note: “Your voice call was disconnected. Signing in won’t rejoin or turn your microphone back on.” (or “Signing in won’t rejoin the call.” for Listen only).
- Screen share ended: “Your session ended and stopped your screen share. Saved public messages are read only.” Reauth note: “Your screen share was stopped. Signing in won’t restart capture.”
- Both ended: “Your session ended, disconnected your voice call, and stopped your screen share. Saved public messages are read only.” Reauth note: “Your voice call and screen share were stopped. Signing in won’t rejoin or restart capture.”

Keep “Sign in again” (`.chrome-btn.is-active`) beside the banner text, hide `#session-banner` while `#reauth` is open so reading position stays steady, and report after re-signing in that voice and/or screen sharing stay off until restarted. Reuse `--red-soft`, `--red-line`, `--fg`, `--action-gap`, `--panel-pad`, `--tap` on phones and `--caption-reserve` on Windows custom chrome so the banner clears caption buttons and wraps cleanly at 320 px. Unselected alternatives stay in the library: Option B keeps only the generic read-only message (shorter copy, but leaves active callers or broadcasters guessing why audio or video dropped), and Option C stacks a separate call-ended modal before `#reauth` (adds an extra dismissal step before sign-in). [Compare browser remembering and session lock](index.html#session-remember-lock).

<a id="w110"></a>**W110 · Option B · Selected 21 December 2026.** Give the workspace one continuous background. Pane edges, the composer and readable overlays use the shared surface roles. No pane restarts the gradient. Keep Dusk and Ocean still. Aurora and Afterglow move together, with animation suspended during video and under reduced motion. Keep solid themes and forced colours usable without a gradient.

<a id="w111"></a>**W111 · Option B · Selected 21 December 2026.** Use the theme accent for the Noise mark at the top of the rail. Keep the resting mark free of a tile. Centre its 44 px target in the 52 px header and align the divider with the sidebar on desktop and in the phone drawer. Keep “Direct messages” as the accessible name, with the unread count when present.

<a id="w112"></a>**W112 · Option A · Selected 21 December 2026.** The Noise mark opens an inbox in place of the channel list. Keep the current conversation and call controls in place until the user chooses a conversation. On phones use the existing navigation drawer. Keep DMs out of the server channel list. A server name or display name alone never establishes that two accounts are the same person. [Compare the workspace, rail and inbox](quickfire/workspace.html).

<a id="w113"></a>**W113 · Option A · Selected 21 December 2026.** Both people agree on one shared server for new direct messages. Show its name before confirmation. Keep earlier messages on each original server and a way to open that history. Never copy history, send to a fallback server, or treat a matching nickname as consent. Opening a conversation does not grant access to a different server.

<a id="w114"></a>**W114 · Option A · Selected 21 December 2026.** Create the portable Noise ID locally as part of identity setup. Linking an account is opt-in per server. Show the ID only to the account owner and their DM contacts there. Preview a shortened fingerprint with an action to copy the full ID. Explain that linked servers can correlate accounts. Keep the per-server nickname independent. Require a fresh confirmation if an ID changes.

<a id="w115"></a>**W115 · Option A · Selected 21 December 2026.** Offer a passphrase-protected backup file in the local Noise launcher. Restore requires the file and passphrase. Keep passphrases and private keys out of server pages. Make clear that this recovers the ID only. Account access and message history remain on each server. [Compare conversation, identity and recovery choices](quickfire/noise-id.html). [Read the identity design](../noise-id.md).

<a id="w116"></a>**W116 · Option A · Selected 21 December 2026.** Default to Clear for notification sounds. Keep Bell and Classic available in Settings → Notifications with explicit previews. Preserve volume, individual cue choices and mute settings. A voice invitation gets one alert. Its DM record must not suppress a real message that follows. Hide stream activity in chat by default and let the reader enable it in Appearance. Those activity records never count towards unread chat.

<a id="w117"></a>**W117 · Option A · Selected 21 December 2026.** While browsing the inbox, highlight only the Noise mark on the rail. The chat header identifies the open conversation. Leave server unread badges visible. [Compare active views and play the sound options](quickfire/alerts.html).

<a id="w118"></a>**W118 · Option A · Selected 21 December 2026.** On a linked server a DM contact qualifies only after both people have sent each other an ordinary message on that server. Opening a DM, receiving a one-way message or sending a voice invitation does not qualify. Apply the same rule to the profile, the contact’s ID and the DM linking controls. [Compare contact visibility](quickfire/noise-id.html#W118).

<a id="w119"></a>**W119 · Automatic previews · Selected 21 December 2026.** Keep linked images, GIFs and video thumbnails automatic by default. In Appearance, turning off External previews leaves the links readable and stops loading these previews in chat, threads, title thumbnails and the Seen GIF list. The setting is local to this server and browser profile. Explain that external sites can see the viewer’s IP address. Leave uploaded Noise attachments inline. [Compare the alternatives](quickfire/external-previews.html#W119).

<a id="w120"></a>**W120 · Option A · Selected 21 December 2026.** A new password sign-in expires on the server seven days after sign-in, even when the browser tab stays open with Remember off. Activity never restarts the clock. An unchecked browser sign-in stays in that tab. A remembered browser or a Windows client can restore its protected credential until the same deadline. Guest invitations and existing sessions without a deadline keep their previous behavior. [Compare the three time limits](quickfire/sign-in-duration.html#W120).

### 2.1 · Settings and device profiles

W121–W144 are the selected designs for 2.1. The [interactive examples](quickfire/foundations.html) simulate these choices with synthetic data. Track implementation and product verification in the [2.1 checklist](../../ROADMAP.md#21-implementation-checklist).

<a id="w121"></a>**W121 · Option B · Selected 21 December 2026.** Put routine explanations behind an information button beside the setting. Keep permissions, warnings, failures and recovery steps visible. Apply the same rule across settings. Make the button usable by keyboard and touch, name the setting in its accessible label and expose the expanded state. [Compare help text](quickfire/foundations.html#W121).

<a id="w122"></a>**W122 · Option B · Selected 21 December 2026.** Pair the waveform and play icons with “Test” for Microphone and Output respectively. Keep the two actions distinguishable by accessible name. Retain V12 alignment and stable sizing through state changes. The 2.1 desktop trial fits 256 px selectors and 80 px actions with the same 8 px gap. Allow wider actions or stacking for translations. Keep V13’s additional output chooser separate. [Compare test controls](quickfire/foundations.html#W122).

<a id="w123"></a>**W123 · Option C · Selected 21 December 2026.** Restore a saved headset setup on reconnect only after explicit opt-in for that headset. Identify what changed and offer Undo to return to the preceding setup. Never start capture, unmute or override Listen only through restore or Undo. W127 covers a lost active mic. [Compare reconnect behaviour](quickfire/foundations.html#W123).

<a id="w124"></a>**W124 · Option A · Selected 21 December 2026.** Place “Restore on reconnect” beside Output for the selected headset. Start off for each new headset. Identify the headset next to the switch and in its accessible name. Keep the V12 test and V13 chooser available independently. [Compare opt-in controls](quickfire/foundations.html#W124).

<a id="w125"></a>**W125 · Option B · Selected 21 December 2026.** Save the input, output and mic processing preferences such as noise suppression and echo cancellation locally per headset. Keep listening levels shared. W123 applies to both restore and Undo. A saved input is a preference and never authorizes capture. [Compare saved settings](quickfire/foundations.html#W125).

<a id="w126"></a>**W126 · Option B · Selected 21 December 2026.** When a headset disconnects during a call and Noise controls playback, stay connected and pause sound. Offer the last speakers by name in one tap if still available. Keep “Choose output” available when supported. Never send audio to speakers automatically. Where the operating system controls routing, describe the actual state and direct the user to its output picker. [Compare output recovery](quickfire/foundations.html#W126).

<a id="w127"></a>**W127 · Option B · Selected 21 December 2026.** If the active desktop mic disconnects, enter Listen only. Replace automatic fallback, including previous opt-ins, with “Turn on [device name]” beside “Choose input”. Offer the shortcut only when the default mic is identifiable and available. Recheck that exact device on activation and respect permissions. If it changed, keep the mic off and refresh the choices. Selecting an input alone never starts capture. Retain V33 on phones. [Compare mic recovery](quickfire/foundations.html#W127).

<a id="w128"></a>**W128 · Option B · Selected 21 December 2026.** When only an opted-in headset’s output returns, restore playback immediately, show the missing mic and offer Undo and “Choose input”. Keep the mic off even if it reconnects later. Preserve the saved input and processing while absent. Undo returns to the previous output or paused state. If that output disappeared, use W126. [Compare partial reconnects](quickfire/foundations.html#W128).

<a id="w129"></a>**W129 · Option A · Selected 21 December 2026.** Save deliberate mic processing changes to the active headset’s local setup automatically, including during calls. Name the affected headset and offer Undo to restore both the active and saved value. Keep recovery, device loss and automatic fallback changes out of the saved setup. Only report success after saving. [Compare setup updates](quickfire/foundations.html#W129).

<a id="w130"></a>**W130 · Option B · Selected 21 December 2026.** If another headset with restore enabled reconnects while listening on a working opted-in headset, keep the current route. Offer a one-tap switch naming the returning headset. Dismissing the offer keeps the current setup. This takes precedence over automatic playback restore in W123 and W128. [Compare two headsets](quickfire/foundations.html#W130).

<a id="w131"></a>**W131 · Option B · Selected 21 December 2026.** If a newly selected device matches a saved headset by name alone, ask whether it is the same headset before moving the local setup and its restore preference. Keeping them separate leaves the original intact and starts the new device with restore off. Never infer identity from a name or start capture when linking. [Compare uncertain matches](quickfire/foundations.html#W131).

<a id="w132"></a>**W132 · Option B · Selected 21 December 2026.** In Voice &amp; audio, keep disconnected headsets in a collapsed Saved setups section. Expand it in place with Manage. Identify each device by name, offer Forget with Undo, and leave the current audio route alone. Keep W124’s active headset switch beside Output. [Compare saved setups](quickfire/foundations.html#W132).

<a id="w133"></a>**W133 · Option B · Selected 21 December 2026.** Show the current output name under the room heading in the join prompt, above both voice modes. Update it after a device check. When the destination is unknown, describe system routing without guessing a device name. Keep the mic disclosure and room memory controls separate. [Compare output placement](quickfire/foundations.html#W133).

<a id="w134"></a>**W134 · Option B · Selected 21 December 2026.** Inside Check devices, give Microphone and Output separate selectors beside their W122 Test buttons where selection is supported. Show the actual route and any necessary system instructions otherwise. Selecting a device never starts a test or joins a call. Done or Escape stops tests and restores the V05 prompt with the chosen devices, pending room choices and focus intact. [Compare device checks](quickfire/foundations.html#W134).

<a id="w135"></a>**W135 · Option C · Selected 21 December 2026.** On desktop, if an explicit join would skip confirmation under V04 but the saved mic is missing, pause before joining. Offer “Join with [device name]” for the known default mic, “Listen only” and Cancel. Follow W127’s device and permission checks. If no named replacement is available, offer input selection when possible. Never silently substitute another mic. Preserve room-switch confirmation and the saved room mode. [Compare missing microphones](quickfire/foundations.html#W135).

<a id="w136"></a>**W136 · Option B · Selected 21 December 2026.** Changes in Check devices apply to this call only unless the user ticks “Use as my defaults”. Start unchecked and save the selected devices locally only after a successful join. Cancel and failed joins leave defaults alone. Keep this choice separate from remembering the room mode, W124 reconnect opt-in and W129 processing changes. [Compare device defaults](quickfire/foundations.html#W136).

<a id="w137"></a>**W137 · Option B · Selected 21 December 2026.** When a newly selected output has a known matching mic, keep the preselected input and offer one tap to select the matching mic by name. Respect an explicit input choice. Omit the suggestion when the match is uncertain or already selected. Never start a test or capture through device selection. [Compare paired devices](quickfire/foundations.html#W137).

<a id="w138"></a>**W138 · Option B · Selected 21 December 2026.** When an existing room can hear the user during Check devices, name the room and offer “Mute &amp; test”. Explain that the call stays muted afterwards. Ensure transmission has stopped before starting the private test. If muting fails, show the error and keep the test stopped. Ending the test, leaving the tester or a test failure never unmutes the call. Keep V05 room choices and the existing call intact until the user confirms a transfer. [Compare testing while live](quickfire/foundations.html#W138).

<a id="w139"></a>**W139 · Option B · Selected 21 December 2026.** In the Go live quality row, show Data saver above 720p30, Balanced above 1080p60 and High above 1440p60. Keep Custom, the existing targets, adaptive behaviour and selected preset unchanged. Include both lines in the accessible name. Retain the W91 dimensions and pinned actions. [Compare quality labels](quickfire/foundations.html#W139).

<a id="w140"></a>**W140 · Option A · Selected 21 December 2026.** When All PC audio is selected in the Windows app, keep the visible warning that viewers hear all apps and notifications except Noise. Keep the existing Go live button and audience notice. No extra confirmation checkbox. Never expand app audio to all PC audio automatically. [Compare audio disclosure](quickfire/foundations.html#W140).

<a id="w141"></a>**W141 · Option B · Selected 21 December 2026.** Add a separate, labelled “Mute stream audio” action directly below Audio in Sharing. Use the same 44 px minimum target as other W89 rows. One activation mutes outgoing stream sound while the picture, local listening and call microphone continue unchanged. Keep Audio available for source selection. A deliberate mute survives a game switch. Distinguish it from a source interruption. [Compare stream mute controls](quickfire/foundations.html#W141).

<a id="w142"></a>**W142 · Option C · Selected 21 December 2026.** If the Windows app follows a muted launcher's picture into a game, keep shared app audio muted and show a temporary notice naming the game. “Share game audio” starts only that game's sound in one tap. Dismissing or missing the notice leaves sound off and Audio available in Sharing. Retire the action if the source changes or the share ends. Recheck the target before sharing. Leave separately selected audio sources alone. [Compare game handoffs](quickfire/foundations.html#W142).

<a id="w143"></a>**W143 · Option C · Selected 21 December 2026.** After muting All PC audio while still sharing the same game on Windows, offer “Share [game] audio only” and “Resume all PC audio” separately in Sharing. Show the W140 warning next to the all-PC action. Offer game-only sound only when the current game can be identified and captured. Never substitute all PC audio if game capture fails. [Compare resume controls](quickfire/foundations.html#W143).

<a id="w144"></a>**W144 · Option B · Selected 21 December 2026.** When a browser source change omits requested audio, keep the picture running and show “Sharing video only” with the reason, Change source and Dismiss. Keep the notice until dismissed, the source changes or the share ends. Cancelling the picker leaves the original warning in place. Recheck the replacement source and report any new failure. Never warn for a deliberate mute or Off. [Compare missing sound notices](quickfire/foundations.html#W144).

### 2.2 · Voice and personal mixer

All 18 design choices are settled. Compare [mic cleanup and mixer access](quickfire/voice.html), [playback levels](quickfire/voice.html#W148), [mixer controls](quickfire/voice.html#W151), [private mic tests](quickfire/voice.html#W154), [mic recovery](quickfire/voice.html#W157) and [saving levels, muted sounds and peak feedback](quickfire/voice.html#W160) in Windows and phone layouts. The examples use synthetic data and do not capture or play audio.

<a id="w145"></a>**W145 · Option A · Selected 22 December 2026.** Group noise suppression, echo cancellation and automatic gain control in Voice & audio. Keep each independently adjustable. Preserve existing settings and saved headset setups.

<a id="w146"></a>**W146 · Option B · Selected 22 December 2026.** Let the user record one five-second mic test explicitly and replay the same take with and without processing. Match playback loudness and require Play. Keep the sample in memory on this device, discard it on close and never send it to the call or server. Follow W138 when already speaking and stay muted afterward. Only label a signal original if the capture path supplies unprocessed audio.

<a id="w147"></a>**W147 · Option A · Selected 22 December 2026.** Open the personal mixer from Output via the desktop headphone arrow or the phone gear. Keep volume available even when the browser controls output selection. Only local listening levels change. The stream’s game sound is one source. Keep outgoing audio and Windows volume changes for other apps separate.

<a id="w148"></a>**W148 · Option A · Selected 22 December 2026.** Keep default stream volume in Settings. Output names and adjusts only the stream you hear, in sync with its on-picture control. Use the default when the streamer has no saved level. When no stream is audible, show “No stream audio” and keep the default in Settings.

<a id="w149"></a>**W149 · Option A · Selected 22 December 2026.** Expand People inline below the overall Voice slider. Keep Voice visible and scroll long lists inside Output. Individual levels use the same 0–200% values as profiles and context menus, applied relative to Voice at 0–100%. Changing a person’s voice leaves their stream volume alone.

<a id="w150"></a>**W150 · Option B · Selected 22 December 2026.** When speech temporarily lowers stream audio, leave the slider and its reading at the saved level. Show the effective level beneath it, for example “Playing at 48%” for an 80% level lowered by 40%. Reserve that line when lowering is enabled so the controls stay still. Keep this feedback separate from the Windows option to lower other apps.

<a id="w151"></a>**W151 · Option C · Selected 22 December 2026.** In the mixer, sort People alphabetically by display name. Add search at eight or more adjustable people. Mark speakers in place. Keep the existing room roster order outside the mixer.

<a id="w152"></a>**W152 · Option A · Selected 22 December 2026.** When the audible streamer has a saved level, show “Use default · 60%” beside the stream using the actual current default. Keep the action even if the two values happen to match. One tap removes the override, updates playback and both sliders, and follows future changes to the default. Return focus to the slider if the button had focus.

<a id="w153"></a>**W153 · Option B · Selected 22 December 2026.** Show the current choice beside “Lower stream audio” in Output. Expand it to choose Off, A little (40% reduction) or A lot (75% reduction). Use the same setting as Voice & audio and fold the choices away after selection. W150 shows the temporary playback level during speech in a call.

<a id="w154"></a>**W154 · Option A · Selected 22 December 2026.** Start with the live mic meter. Only “Record 5 seconds” starts the private recording. Explain that it stays on this device and is discarded on close. Follow W138 and W146 for an active call, including on failure or cancellation.

<a id="w155"></a>**W155 · Option A · Selected 22 December 2026.** If the device or browser has already applied processing, state which effects are common to both versions when known. Compare “Without Strong” and “With Strong” on the same take only if Noise can actually run and isolate Strong. Otherwise keep the live meter only. Never describe a processed signal as original.

<a id="w156"></a>**W156 · Option B · Selected 22 December 2026.** Require Play. Let the listener switch between time-aligned, loudness-matched versions of the same take at the current playback position. Keep the selected version visible and accessible. Switching while stopped never starts playback.

<a id="w157"></a>**W157 · Option A · Selected 22 December 2026.** Keep a completed, very quiet five-second take available. Warn that the recording is quiet and give Play and Record again equal visual weight. Keep the warning visible during playback. Never play, discard or restart a quiet take solely on the strength of the meter reading.

<a id="w158"></a>**W158 · Option B · Selected 22 December 2026.** When the live meter stays loud, offer “Adjust level” next to the warning. Open a Microphone volume slider beside the test. Keep the meter visible while adjusting, with the existing 0–200% range and 5% steps. Preview the level privately until W160’s explicit save. A high level alone does not establish that the microphone is distorting.

<a id="w159"></a>**W159 · Option B · Selected 22 December 2026.** If the test mic disconnects during recording, discard the partial take and keep the call muted. Offer “Test with [named default mic]” and Choose input. Apply W127’s exact-device recheck and hide the shortcut if the mic cannot be identified. The shortcut starts only the private meter. Selecting a mic alone never starts capture. W154 still requires Record and W136 protects the saved defaults.

<a id="w160"></a>**W160 · Option B · Selected 22 December 2026.** Changes inside the private test affect only its preview. Show the saved volume alongside “Use this level”. Only that action applies the preview to calls and saves the shared microphone volume on this device. Closing without applying leaves the previous level intact. Keep this separate from W129’s headset processing preferences and W136’s device defaults. Applying never unmutes a call.

<a id="w161"></a>**W161 · Option B · Selected 22 December 2026.** When notification sounds are disabled, keep Notifications in Output. Show Off, the saved percentage and “Turn on”. One tap enables the existing local notification sounds setting at its saved level, including 0%. Keep Output and Settings in sync. Preserve individual cue preferences, channel mutes, desktop notifications, voice and soundboard levels.

<a id="w162"></a>**W162 · Option B · Selected 22 December 2026.** Briefly show “Loud peak reduced” beneath the test meter only when the mic processor reports actual peak reduction. Keep the meter and saved level steady. Coalesce repeated events. Omit the status where reduction cannot be confirmed. Neither a high meter reading nor a playback limiter qualifies. Keep W158’s sustained high-level warning available.

Apply W126 to private playback when the output disconnects. Pause where Noise controls routing. Never switch to speakers automatically. Keep the completed take in memory until close, and require Play to resume. Explain system-controlled routing where applicable.

Check devices, Settings and the in-call controls share one private test. Mute before capture and stay muted on every exit, including a pending move to another room. Verify from a second client during metering, recording and playback. Changing the output pauses playback and keeps the take. Changing the test input discards it.

Check the capture path before labelling a comparison. Ask the browser to disable its own suppression for the test. Some browsers keep the live call’s processing on a second track from the same microphone. If suppression stays on, use the W155 meter fallback. Do not stack Strong on top of it. Describe requested but unconfirmed effects separately from confirmed ones.

### Noise 2.3 · Mac menu bar

[Compare the Mac call controls](quickfire/mac.html).

<a id="w163"></a>**W163 · Option E · Selected 23 December 2026.** Keep the Noise mark in the Mac menu bar. During a call show a hollow badge for an open but quiet mic and green while speaking. Use red with a slash for muted and orange with two bars for deafened. Deafen takes precedence over mute and both override speaking. Show the state in words in the menu and accessible label. Outside a call use the plain mark.

<a id="w164"></a>**W164 · Option A · Selected 23 December 2026.** Clicking the Noise menu bar item during a call opens a native Mac menu with labelled actions. Name the room and current mic state in text. Keep Mute or Unmute, Deafen or Undeafen, Audio devices, Sharing, Leave call and Open Noise reachable by keyboard. Respect the existing microphone and mute guards.

<a id="w165"></a>**W165 · Option A · Selected 23 December 2026.** Closing the Mac window keeps the call connected and leaves the microphone as it was. On the first close during a call, say the call continues and show the actual mic state. Mention any ongoing screen share. Closing never starts capture. Quit Noise disconnects and ends capture.

<a id="w166"></a>**W166 · Option B · Selected 23 December 2026.** While sharing on Mac, put Stop sharing immediately below the Sharing submenu in the menu bar. Keep Leave call in a separate group. Stop sharing ends the picture and stream audio without changing the call or microphone.

<a id="w167"></a>**W167 · Option B · Selected 23 December 2026.** When assigning the Mac mute and unmute shortcut, let the user choose Noise only or Any app during calls. Never enable background use without that choice. Respect the existing mic guards in both cases.

### Noise 2.3 · Mac screen sharing

[Compare Mac sharing choices](quickfire/mac.html#W168).

<a id="w168"></a>**W168 · Option A · Selected 23 December 2026.** Open the macOS picker immediately when starting a share. Return to Noise to review the source, audience, audio and quality. Send no picture or stream audio to viewers until the user chooses Go live. Cancelling leaves the call alone.

<a id="w169"></a>**W169 · Option B · Selected 23 December 2026.** On the first window share for each app, ask whether to include that app’s audio. Remember the choice for that app on this Mac. Show the choice and explain that sound can include other windows and tabs of the same app before every share. Let the user change it. Never silently broaden capture to other apps. Keep the call microphone separate.

<a id="w170"></a>**W170 · Option B · Selected 23 December 2026.** Minimising a shared Mac window pauses the picture and stream audio. Keep viewers connected without showing the last frame. Restoring the window alone never resumes the share. Require Resume on the same restored window and preserve any stream mute. Leave the call and microphone unchanged.

<a id="w171"></a>**W171 · Option B · Selected 23 December 2026.** While a Mac window share is paused, show viewers the sharer’s avatar, display name and a paused message in place of the picture. Keep Stop watching available. Keep the last frame, window title and app name out of the placeholder. [Compare viewer states](quickfire/mac.html#W171).

<a id="w172"></a>**W172 · Option B · Selected 23 December 2026.** After the same window is restored, offer Resume with the source name in the main Noise menu in the Mac menu bar, above Sharing. Keep W164’s call controls, W166’s Stop sharing and the controls inside Noise. Verify the source is still available when Resume is chosen.

<a id="w173"></a>**W173 · Option A · Selected 23 December 2026.** Closing the shared window ends the stream immediately for everyone. Stop picture and stream audio, leave the call and microphone unchanged, and never pick a replacement automatically. A new share starts at W168. Minimising an existing window still follows W170.

### Noise 2.3 · Mac notifications

[Compare Mac notification options](quickfire/mac.html#W174). Keep W116’s one-alert rule and existing notification and mute preferences.

<a id="w174"></a>**W174 · Option A · Selected 23 December 2026.** Offer desktop notifications once after the first successful sign-in on this Mac, as on Windows. Request macOS permission only after the user chooses Enable. Keep Not now available and allow changes in Settings.

<a id="w175"></a>**W175 · Option B · Selected 23 December 2026.** When the user is not sharing, default Mac DM notifications to the sender and server without message text. Respect any stricter macOS preview settings.

<a id="w176"></a>**W176 · Option A · Selected 23 December 2026.** While Noise shares a whole screen on Mac, suppress Noise’s DM and voice invite banners. Keep unread messages and invitations accessible in Noise. Preserve the user’s sound preferences. This decision covers Noise’s own banners only.

### Noise 2.3 · Getting and updating the Mac app

[Compare desktop downloads and updates](quickfire/mac.html#W177). Keep W97’s Later, Escape and Skip this version behaviour, Settings dot and shared installation flow.

<a id="w177"></a>**W177 · Option B · Selected 23 December 2026.** In a browser on Mac, offer the Apple Silicon app once when the user first opens Go live. Keep sharing in the browser available without installing anything. Keep the download in Settings.

<a id="w178"></a>**W178 · Option B · Selected 23 December 2026.** If the Mac app discovers an update during a call or share, wait until both have ended. Show a quiet reminder with Review that opens the usual dialog. Keep the conversation and keyboard focus intact.

<a id="w179"></a>**W179 · Option A · Selected 23 December 2026.** Offer “Update and restart” as the only installation action for a verified Mac update. Neither closing the window nor quitting queues an update. Recheck that calls and shares have ended before restarting.

### Noise 2.3 · Mac audio devices

[Compare Mac audio controls](quickfire/mac.html#W180).

<a id="w180"></a>**W180 · Option A · Selected 23 December 2026.** In the Mac menu bar, Audio devices opens one list with separate Microphone and Output groups. Mark the current device in each group and keep Voice & audio available.

<a id="w181"></a>**W181 · Option A · Selected 23 December 2026.** When a working microphone is already live, offer “Switch live to [mic name]”. This explicit command switches immediately without another confirmation. Recheck the live state, target and permissions at activation. Never start or resume capture through an ordinary selection, a stale command, a reconnect or a lost-mic fallback. Preserve mute, deafen, moderator restrictions, push-to-talk and Listen only.

<a id="w182"></a>**W182 · Option A · Selected 23 December 2026.** In Check devices, when using a Bluetooth headset’s microphone may reduce playback quality, explain it directly under Microphone. Let the user choose a different input from the existing list. Keep the output unchanged. No additional prompt or automatic switch.

### Noise 2.3 · Mac sign-in

[Compare sign-in and recovery](quickfire/mac.html#W183). Keep the W101 host identity, W102 account boundaries and W120 server deadline.

<a id="w183"></a>**W183 · Option A · Selected 23 December 2026.** Automatically remember a registered account on Mac as on Windows. Store the session credential in Keychain, never the password. Restore only for the matching server and account until the original seven-day deadline. Signing out clears that account’s credential. Keep the browser opt-in and guest rules unchanged.

<a id="w184"></a>**W184 · Option A · Selected 23 December 2026.** When Keychain is temporarily unreadable, show the password field first. Put Retry Keychain and Use a different account under More options. A password sign-in during this outage lasts for this launch at most. Keep the unreadable entry untouched and never fall back to unprotected storage.

<a id="w185"></a>**W185 · Option A · Selected 23 December 2026.** If the session on another Mac server expires with no active call or share there, show a lock on that server icon and include the sign-in requirement in its accessible name. Keep the current server and focus unchanged. Selecting the locked server opens sign-in. W109 still applies if expiry stops capture.

### Noise 2.3 · Mac share sources and audio

[Compare screen audio and source changes](quickfire/mac.html#W186). Keep the call microphone independent of outgoing stream audio.

<a id="w186"></a>**W186 · Option C · Selected 23 December 2026.** Start each whole-screen share with audio Off. Offer One app and All Mac audio where supported. Explain that one app can include all its windows and tabs. Warn visibly that All Mac audio includes other apps and notification sounds. Exclude Noise itself and withhold the all-audio choice if that exclusion cannot be guaranteed. Never broaden capture on failure. W169’s saved per-app choice applies to window shares only.

<a id="w187"></a>**W187 · Option B · Selected 23 December 2026.** When changing from one live Mac window to another, pause picture and stream audio before opening the picker. Use W171’s viewer placeholder. Review the new source and audio before sending either. Preserve a deliberate mute. Cancelling leaves viewers connected and the original share paused until explicit Resume on the same available window. W173 still ends the stream if the original window closes before the switch.

<a id="w188"></a>**W188 · Option A · Selected 23 December 2026.** If the user presses Go live and the picture is ready but requested audio fails to start, start video immediately. Keep a Sharing video only warning with the reason, Change audio and Dismiss until dismissed, audio is restored, the source changes or sharing ends. Cancelling the audio picker keeps the warning. Silence, Off and deliberate mute never trigger it. Do not retry with a different source. Keep the saved per-app audio preference unchanged.

### Noise 2.3 · Mac sharing recovery

[Compare permissions, game audio and encoder changes](quickfire/mac.html#W189).

<a id="w189"></a>**W189 · Option B · Selected 23 December 2026.** If the user went to System Settings for screen recording access, recheck access when they return to the pending share. Show Choose source when ready. Keep recovery instructions visible if still blocked. Don’t automatically reopen the picker or resume a cancelled request. W168’s source review and Go live action still apply.

<a id="w190"></a>**W190 · Option B · Selected 23 December 2026.** During a whole-screen share with audio from one app, keep the picture live if that app quits. Stop its sound and show the video-only notice with Change audio. When the same app is verified again, offer Share [app] audio in one tap, with the reminder about other windows. Never restart audio automatically. Recheck the app and current share at activation. Retire the offer on dismissal, deliberate mute, source change or end of sharing. Never fall back to all Mac audio. Closing a shared window still follows W173.

<a id="w191"></a>**W191 · Option B · Selected 23 December 2026.** If hardware encoding gives way to software during a Mac stream and quality holds steady, show the change and possible higher CPU use beside quality in Sharing. Keep W89’s sender health information and the selected preset. No separate alert. Show the actual current encoder and remove the notice when hardware encoding returns.

### Noise 2.3 · Mac lock and sleep

[Compare locking and waking the Mac](quickfire/mac.html#W192). These choices apply to a valid session. If the session ends, W109 stops the call and share and sign-in never restarts either.

<a id="w192"></a>**W192 · Option A · Selected 23 December 2026.** Locking an awake Mac leaves an active call’s microphone and listening state unchanged. A live mic can still transmit while locked. Preserve mute, deafen and Listen only through unlock. Device loss and permission changes still apply. Unlocking alone never opens a mic.

<a id="w193"></a>**W193 · Option B · Selected 23 December 2026.** At lock, stop sending the shared picture and stream audio immediately, including for whole-screen shares. Keep viewers connected with the W171 paused view. Never show the lock screen or the last frame. No lock timer. After unlock, offer Resume for the same verified source in the W172 menu and in Noise. Require explicit Resume, preserve any stream mute and keep Stop sharing available. Closing the source window still ends the stream under W173. W192 governs call audio independently.

<a id="w194"></a>**W194 · Option B · Selected 23 December 2026.** After unlock, if sleep ended a call, offer Dismiss and one-click Rejoin muted for the named room with the current output shown. Recheck the account, room, access and output before rejoining. Respect device-loss safeguards. Dismiss leaves the user disconnected. Never reconnect automatically, open the mic or restart a share. A surviving call needs no rejoin offer.

<a id="w195"></a>**W195 · Option B · Selected 25 December 2026.** On a desktop touch screen, give each reaction and quoted reply a 44 px tap area, as on a phone. Keep the 26 px reaction face. Messages with reactions or a quote become about 15 to 20 px taller. Wrapped reaction rows never overlap. Mouse spacing does not change. Option A kept the compact spacing with 30 px targets.

<a id="w196"></a>**W196 · Maintainer’s choice · Selected 26 December 2026.** For all interface work and new features: people reach their goal with the fewest clicks and the least pointer travel, familiar icons need no explaining text, routine help sits behind the information button, and advanced settings stay folded away. The app and the server work out of the box with the best defaults. Accessibility settings are complete and easy to find, without being put in front of everyone. Stay close to popular apps and do better. What works now keeps working.

<a id="w197"></a>**W197 · Maintainer’s choice · Selected 26 December 2026.** The Mac app offers the W181 command inside the window too, as Windows and browsers do. The menu bar keeps its own.

<a id="w198"></a>**W198 · Maintainer’s choice · Selected 26 December 2026.** In the Windows and Mac apps, Ctrl or Cmd with +, − and 0 changes the size of the interface, as in a browser, and the app remembers it. There is no extra setting. Window buttons stay aligned at every size.

<a id="w199"></a>**W199 · Maintainer’s choice · Selected 26 December 2026.** Right-click in a text field opens the system’s own text menu, with spelling suggestions and Paste. Noise menus stay on messages, people, channels and streams. The browser’s page menu, with Back, Reload and Inspect, stays hidden in the apps.

<a id="w200"></a>**W200 · Maintainer’s choice · Selected 26 December 2026.** The W30 mark and the W31 chooser also work with a mouse. Watching a third stream asks which of the two to replace, and no Watch control is disabled only because of the limit.

<a id="w201"></a>**W201 · Maintainer’s choice · Selected 26 December 2026.** The installed web app remembers a registered account without asking and shows no checkbox. Browser tabs keep W108.

<a id="w202"></a>**W202 · Maintainer’s choice · Selected 26 December 2026.** The Mac app gets the overlay that the Windows app has, with the same content and the same switch.

<a id="w203"></a>**W203 · Maintainer’s choice · Selected 26 December 2026.** When a shared launcher starts a game, the Mac app moves the share to the game under the same conditions as the Windows app.

<a id="w204"></a>**W204 · Maintainer’s choice · Selected 26 December 2026.** On both desktop apps, keep a recognised game live when it minimises, including on Alt+Tab. Other windows follow W170 and lock still pauses every source under W193. On Mac the exemption and following a launcher into its game and back (W203) need existing Screen Recording permission. Never ask for it to follow a game. Hide the W202 overlay throughout review and sharing of an entire display, including pauses.

<a id="w205"></a>**W205 · Maintainer’s choice · Selected 26 December 2026.** A speaker toggles this person or stream for this listener. Restore the last audible level. The slider remains beside it where it fits, in the long-press or context menu and in the mixer. On small pictures the sliders icon opens Volume.

<a id="w206"></a>**W206 · Maintainer’s choice · Selected 26 December 2026.** In a connected mic call the mic button first clears deafen and unmutes. Pressing the headphones alone still restores the prior mute. A moderator mute, a hidden page, a missing device and Listen only retain their guards. This refines V25 without changing join consent.

<a id="w207"></a>**W207 · Maintainer’s choice · Selected 26 December 2026.** Use a crossed bell for muted channels in the list and the wide header. Show the usual actions first, with mute durations, notification levels and Move one level down. Mark the default level on its row. Edit channel leads to name, topic, icon and permissions. Search leads phone More when folded. Voice keeps its Join prompt and offers Invite.

<a id="w208"></a>**W208 · Maintainer’s choice · Selected 26 December 2026.** Use Input mode, Microphone volume, Output and Voice volume throughout. Put sensitivity and echo cancellation under Advanced and open it for manual sensitivity. Keep test status during a test. Keep People and lowering controls folded and omit absent stream audio.

<a id="w209"></a>**W209 · Maintainer’s choice · Selected 26 December 2026.** On a member’s own message, show the pencil where other people’s messages show Reply. Reply stays in More. Put React, Reply, Edit and Thread before Copy, Pin and Delete. Keep the existing confirmation.

<a id="w210"></a>**W210 · Maintainer’s choice · Selected 26 December 2026.** Offer Volume, local mute and Watch first where applicable. Keep Message, Profile and Mention together. Group permission-checked actions in Moderate. Password resets remain in Members.

<a id="w211"></a>**W211 · Maintainer’s choice · Selected 26 December 2026.** In a channel, voice chat or thread, + opens the file picker in one press. Keep files with their own draft. Type / or choose Commands in the palette. When both composers are available, name chat and thread separately. In a narrow thread, move the tools below the text. With a fine pointer, return to the reply after selecting files so Enter can send. In compact phone chat, group only Emoji and GIF under More. Shorten a long placeholder on one line when the keyboard or zoom leaves little room. Keep the full accessible name. This updates W15, W18, W19, W94, V36 and V37. Escape returns a set-aside draft. Keep the Spoilers footer with examples behind its information button. The command keeps its screen reader description.

<a id="w212"></a>**W212 · Maintainer’s choice · Selected 26 December 2026.** The quality chip opens Stats, replacing the extra chart button in W78 and W84. Pop out stays on the picture and menu. Keep the layout switch in the header and focus from the tile. Use the theater icon. When switching to the phone pager, keep the focused stream in view. Escape closes Stats before the chat and leaves phone chat in place. The viewer bar offers Stop when the picture control is clipped. Return through the call status. Share and Leave stay in the panel. Keep mute and deafen in the profile strip and settings through the carets or the phone gear.

<a id="w213"></a>**W213 · Maintainer’s choice · Selected 26 December 2026.** The folded avatar opens Profile. Its separate microphone button uses the same label and guards as the call mic. Neither target overlaps the other.

<a id="w214"></a>**W214 · Maintainer’s choice · Selected 26 December 2026.** One press on Invite to a named room sends from a member card or menu. Wait for the server before showing Sent. Keep room invites in the header and one action in an empty room. Remove repeated panel and tile actions. This replaces the second press in W62.

<a id="w215"></a>**W215 · Maintainer’s choice · Selected 26 December 2026.** Keep the server menu for invites, settings, notifications, switching and sign-out. Show Unsent only with a queue and Refresh after partial sync. Offline uses Retry. Settings under Account & devices keeps connection, last sync and manual refresh.

<a id="w216"></a>**W216 · Maintainer’s choice · Selected 26 December 2026.** Offer Volume, game sound, Fullscreen, Theater, Pop out, Focus and Stats where available. End with Stop watching after a separator. Focus means making this picture the lead.

<a id="w217"></a>**W217 · Maintainer’s choice · Selected 26 December 2026.** Show Create section permanently for zero or one section. Keep it on section headings, the blank sidebar and in Channels. Group section moves. The blank sidebar keeps creation and invites. The empty rail adds no menu.

<a id="w218"></a>**W218 · Maintainer’s choice · Selected 26 December 2026.** Show copy success on its control when present. Announce success on screen readers even when a switch, renamed item or inline banner shows it visually. Keep a working decoder fallback in Stats and diagnostics. Report each problem once beside its cause. Warn about an unstable call even with Stats hidden. Sample call health less often with details closed and pause while the page is hidden. Keep notices clear of the main and thread composers, call controls and Leave. Let Keybinds feedback scroll with the page when space is tight.

<a id="w219"></a>**W219 · Maintainer’s choice · Selected 26 December 2026.** New message opens member search with names and avatars, including outside the existing inbox. Enter chooses the first current match. Escape goes back. Opening a conversation sends nothing.

<a id="w220"></a>**W220 · Maintainer’s choice · Selected 26 December 2026.** Show the room, with viewing and title details behind About. Show app scope at first use and on demand. Keep broad sound warnings in view. More contains Custom, frame priority and supported HDR. The Windows picker is still available after the sources. Sharing puts Stop first, with capture and health in a disclosure. Focus a safe action on open.

<a id="w221"></a>**W221 · Maintainer’s choice · Selected 26 December 2026.** For a costly 4K publication, check lower versions in descending resolution and start a playable one. The quality chip offers 4K if supported. Ask when only the heavy version is playable. Recheck generations before replacing either watch. Preserve the late choice and recovery in W36 and W200. This changes W35.

<a id="w222"></a>**W222 · Maintainer’s choice · Selected 26 December 2026.** An explicit /stream, palette command or shortcut uses the current call, otherwise the open or last accessible voice room in this session. With none, ask the member to open a room. Keep the same sharing review. Never join voice to share.

<a id="w223"></a>**W223 · Maintainer’s choice · Selected 26 December 2026.** Mark 100% on a 0–200% slider. A nearby pointer value snaps to normal. Keep the native keyboard steps and the full boost.

<a id="w224"></a>**W224 · Maintainer’s choice · Selected 26 December 2026.** Keep an empty channel heading compact. On a phone an empty voice chat only needs its composer. State that there are no threads or pins once. Keep the Windows download offer brief and dismissible.

<a id="w225"></a>**W225 · Maintainer’s choice · Selected 26 December 2026.** Keep common controls first on each existing page. Put occasional controls in Advanced. Count applicable settings, excluding platform-only rows on other devices. Omit the fact count in Diagnostics. Show the four server readings, the update action and one row per problem with its fix. Keep the recovery warning visible. Put test results, update and recovery instructions, the chart, backups and stream reports in Details. Open Permissions with its count for the selected role. Keep grant warnings visible and show routine explanations on request. [Compare the server pages](index.html#server-disclosure). Refines V08 and W121. When joining voice follows quality inside Advanced with all three V07 explanations together. Use information buttons for risks to data, privacy or sound. Keep warnings and unavailable reasons inline. Keep one Reduce motion switch and one home for global shortcuts in Keybinds. A move preserves saved choices.

<a id="w226"></a>**W226 · Maintainer’s choice · Selected 26 December 2026.** Search uses the visible name and familiar aliases, including logout, Noise ID and the individual sounds. Open every enclosing disclosure, then focus the field or a disabled control’s row. Wait for deferred content and leave focus alone if the reader moves on. Exclude unsupported and unauthorised destinations.

<a id="w227"></a>**W227 · Maintainer’s choice · Selected 26 December 2026.** Refines W174. An accepted message or the end of a connected call qualifies for an install or notification offer. Opening an invite, signing in and joining a room do not qualify. Preserve dismissal, explicit permission and the route from Settings.

<a id="w228"></a>**W228 · Maintainer’s choice · Selected 26 December 2026.** Show one use and the expiry before creating a link. Put optional limits in Advanced. Create and copy link takes one press. Leave the link selected for manual copy after refusal. Use creator, number, uses and expiry for revocation. Never reconstruct a secret from a list row. Present a shared preview limit as a wait and retry the read automatically. A new destination cancels the previous result.

<a id="w229"></a>**W229 · Maintainer’s choice · Selected 26 December 2026.** Apply the host deadline from W201 to installed and native sign-ins and resets. Offer Forgot password in the locked prompt. Only the same verified account may resume that workspace. Keep other accounts separate. Keep server identity checks on pasted invite routes.

<a id="w230"></a>**W230 · Maintainer’s choice · Selected 26 December 2026.** Keep GPU, tray, startup, overlay and site permission reset controls in Advanced where available. Reset microphone and clipboard access for this server together. On Mac offer Auto, HEVC and H.264 and pass the saved app audio preference to the native picker. Keep audio scope explicit. Report unknown device counts separately from permission and distinguish IndexedDB availability from the offline shell.

<a id="w231"></a>**W231 · Maintainer’s choice · Selected 26 December 2026.** Use the existing Keybinds recorders on both desktop apps. On supporting Macs offer Noise only or Any app during calls for mute, deafen and push-to-talk. A new combination starts in Noise only. Show conflicts by the key. A global talk key can open only the existing microphone of its connected push-to-talk call. Release, lock, reconnect, leave and a deadline of at most 30 seconds end that hold. The ordinary page key remains independent.

<a id="w232"></a>**W232 · Maintainer’s choice · Selected 26 December 2026.** Use one Start at login switch under Advanced on both desktop apps. Keep it off until requested. On a Mac awaiting approval show the path to Login Items and keep the switch available to turn off. Hide unavailable controls. Reading a setting never changes it.

<a id="w233"></a>**W233 · Maintainer’s choice · Selected 26 December 2026.** Offer Preview my stream in the sender’s existing Sharing menu only while the Mac host supports it and this source is live. Stop showing the preview on pause or a source change. No preview pixels go to the page.

<a id="w234"></a>**W234 · Maintainer’s choice · Selected 26 December 2026.** Show the recovery code as soon as the server confirms the account. Retire that guest sign-in. On a supporting Mac ask Keychain to keep the confirmed sign-in until its original deadline. If it lasts only for this launch, say so once and keep the code available.

<a id="w235"></a>**W235 · Maintainer’s choice · Selected 26 December 2026.** On Windows versions with native confirmation, show the version, Review update, Later and Skip this version together in Settings. Review opens the native confirmation directly for a verified release. Calls and shares block installation, including setup and reconnect. A finished call never opens a dialog. Keep the interface reload and the older app’s page confirmation.

<a id="w236"></a>**W236 · Maintainer’s choice · Selected 26 December 2026.** Offer the connected call’s available inputs and outputs from the Windows tray. A selection checks that the call, device and permission still match. Preserve the current microphone on failure. Never turn on a mic, unmute or prompt for access from a device selection. Only opening Voice & audio raises the window.

<a id="w237"></a>**W237 · Maintainer’s choice · Selected 26 December 2026.** Refines [W107](#w107) and [W227](#w227). In the installed phone app or a supported Android browser, show one switch when the server can deliver alerts. Explain lock screen names in the single offer after a successful send or a finished call. **Enable** asks the system directly. Remember **Not now**. For a block, give one route to system settings. Keep the previous state on temporary failure and offer Retry. Direct messages, mentions and voice invites may show names without message text. Recent active use on another client keeps the phone quiet. Opening an alert waits for sign-in and keeps drafts. It never joins a call. [Try the phone states](index.html#phone-notifications).

<a id="w238"></a>**W238 · Maintainer’s choice · Selected 26 December 2026.** Refines [V04](#v04), [V05](#v05), [V06](#v06), [V07](#v07), [V08](#v08), [W133](#w133) and [W136](#w136). A click on a voice room, a Join button, `/join`, the palette or an opened room invite joins at once with the microphone on. The first join on a device asks once: **Join with mic**, **Listen only**, and a small Check devices link. Later joins use the last choice. The room’s menu has Join with mic, Join listening only and Show without joining. A missing saved mic still stops and asks ([W135](#w135)). A blocked mic joins as Listen only and says so. LIVE marks, Alt+Up and Alt+Down only show a room. Moving to another room keeps the current mic, mute and deafen state. A reconnect never turns on more than was on.

<a id="w239"></a>**W239 · Maintainer’s choice · Selected 26 December 2026.** Refines [W91](#w91), [W168](#w168), [W169](#w169) and [W220](#w220). Choosing a source in the picker starts the share. A summary beside the call controls names the room, source and sound for a few seconds, with **Change** and **Stop**. Quality moves to Change and Settings. App sound is on by default for a window on a Mac, as on Windows. Ask first when sound would reach wider than the chosen window, tab or app, and always for all-computer sound ([W140](#w140)). Changing the source follows the same steps. Cancelling the picker changes nothing.

<a id="w240"></a>**W240 · Maintainer’s choice · Selected 26 December 2026.** Refines [V07](#v07), [V08](#v08), [W196](#w196) and [W225](#w225). The pages are Account, Voice & video, Notifications, Appearance, Keybinds, Accessibility and App & support, then for the server Overview, Channels, People and Emoji & sounds. Everyday choices show first. The rest sits under one Advanced row with its count. A clear title has no explanation. The information button appears only where the consequence is not obvious. Older links and names still open the right place, and search covers every setting.

<a id="w241"></a>**W241 · Maintainer’s choice · Selected 26 December 2026.** The invite page shows the server’s icon and name, its address, who invited you, a name field and **Join**, with one Sign in link. The avatar is folded. Key, version, expiry and uses sit behind the information button. An expired invite ([W100](#w100)) and a changed server key stay fully visible and block joining. A signed-in visitor goes straight in; an invite to a voice room shows them Join first, without a name field, because a link never turns on a microphone. The later offer to set a password says that a guest belongs to this browser.

<a id="w242"></a>**W242 · Maintainer’s choice · Selected 26 December 2026.** Refines [W104](#w104) for this action. Deleting your own message removes it from your view at once and shows **Undo** for 5 seconds. The server receives the deletion after that time, so others can see the message for up to 5 seconds longer. Undo restores it in place. Closing the app or losing the connection never cancels the deletion: it is sent as soon as possible. Removing someone else’s message still asks. Shift+Delete deletes at once without Undo.

<a id="w243"></a>**W243 · Maintainer’s choice · Selected 26 December 2026.** Selecting text in a composer shows a small icon bar above it with Bold, Italic, Strikethrough, Code, Link and Spoiler, each named for assistive technology. It follows the look of the message hover bar and never takes focus from the text. Ctrl or Command with B or I formats only while writing. Channels, direct messages, threads and message editing share it. Touch screens keep the system selection menu and do not show the bar.

<a id="w244"></a>**W244 · Maintainer’s choice · Selected 26 December 2026.** A named link shows its name followed by the real site in grey. The site is always the actual destination, including for look-alike characters. Messages also show small headings, task lists and tables. Task boxes only display. A wide table scrolls inside the message. Replies, pins, search, notifications and copied text use readable plain text, with the real address for links.

<a id="w245"></a>**W245 · Maintainer’s choice · Selected 26 December 2026.** The Windows and Mac launchers list saved servers first, then one field for an address or invite link. They use the app’s tokens, type and sentence case. Click a row to open it. The row shows a call or unread count. Remove sits in its menu and still asks. Noise ID is folded and unfolds when it needs attention. Escape returns to the current server. There is no tagline or Back button. Backup and restore ask only for what they need.

### Reading and sending decisions

<a id="r01"></a>**R01 · Option C · Selected 17 December 2026.** In desktop channel chat, leave 4 px between consecutive messages in a group. Before the next group, leave 16 px in Compact, 22 px at default density and 28 px in Comfy. Measure between the last line box of one plain message and the next line box or author heading. Keep adjacent backgrounds continuous within each group.

Keep the existing seven-minute grouping rule, author and timestamp labels, avatar column and type settings. Preserve day divider spacing. R08 governs NEW in channel chat. Check focus, hover actions, replies, media and the reader’s scroll position. Review touch phones, threads and voice chat separately.

<a id="r02"></a>**R02 · Option C · Selected 17 December 2026.** In phone channel chat, keep consecutive plain messages from the same person 4 px apart. Use the R01 spacing between groups. Tapping a follow-up reveals its own message menu button. Highlight the selected message so the action target is clear. Leave the text and the reader’s scroll position in place.

Reserve room for the 44 × 44 px button even when it is hidden. In the trial, this takes 40 px from longer lines. Keep visible tap areas separate and clear of links, media and reactions. Preserve long press, keyboard access and focus return. Verify the last message above the composer, selection during scrolling and screen reader access on iOS and Android. Review menu visibility on opening messages separately.

<a id="r03"></a>**R03 · Option C · Selected 17 December 2026.** On phones, hide the ⋯ button at rest on every channel message, including the first message from a speaker. Tapping plain message text selects that message and reveals its own 44 × 44 px button. Only one message shows a button at a time. Keep the text, other messages and scroll position steady.

Keyboard focus must also reveal the action. Keep Shift+F10, long press and accessible message actions available. Escape from the menu returns focus to the selected message or its button. Check the first line directly below the author, where the profile target captured message taps in the trial.

<a id="r04"></a>**R04 · Option C · Selected 17 December 2026.** In phone channel chat, tapping an avatar opens the author’s profile. Tapping the name or plain text selects the message. Include “View [name]’s profile” in the message menu on both openings and follow-ups. Resolve the author from the message even if the opening is offscreen. Omit the action when the profile is unavailable.

Keep the avatar’s 44 × 44 px target clear of the text column. Give plain text a direct tap handler and preserve links, media, reactions and text selection. Check the first line below each name and the longest menu on a small phone. When the profile closes, restore focus to the originating message or menu button without moving the feed.

<a id="r05"></a>**R05 · Option C · Selected 17 December 2026.** On phones, shade the selected message and give its ⋯ control a small neutral button face. The trial uses an 8% foreground tint and a 32 × 24 px face in a 44 × 44 px tap area. Centre the dots on the selected line, including a short follow-up immediately above the composer. Leave the text and adjacent rows in place.

Layer the tint separately from the mention stripe, jump highlight and keyboard focus outline. Keep the selection visible while the jump highlight fades. Check one-line and wrapped messages, keyboard focus, forced colours and each theme. Keep the dots legible against the button surface.

Check the entire hit area when the message is partially visible. In landscape with an unread banner, keep the button inside the visible feed so the tap cannot activate Mark read. Returning from the menu should preserve the reading position.

<a id="r06"></a>**R06 · Option B · Selected 17 December 2026.** In phone channel chat, open message actions in a bottom sheet. Keep the author's name and a single line of message preview visible above the actions as they scroll. Use the same spoiler-safe text as Copy text and a short description for media-only messages. Keep the selected message shaded behind the sheet.

Provide a Close button, respect safe areas and keep taps on the dimmed background from reaching chat. Return focus to the message or its ⋯ button without moving the feed unless another action takes focus. Check landscape, the keyboard, long menus and return from the profile. Desktop menus stay anchored to their trigger.

<a id="r07"></a>**R07 · Option B · Selected 17 December 2026.** In the phone message sheet, put React, Reply and Thread in one equal-width row below the R06 preview. Stack each icon above its label. Use the shared 8 px action gap and at least a 44 × 44 px tap area. Keep the remaining actions in a labelled list with Delete separated at the end.

Omit unavailable actions. Use two equal cells when two shortcuts remain and return to a plain list for one or none. Preserve the full accessible action names and distinguish starting a thread from opening one. Check enlarged text, keyboard navigation within and beyond the row, the emoji picker and focus return. Verify that dismissing the sheet near the bottom of the feed keeps the exact reading position.

<a id="r08"></a>**R08 · Option C · Selected 17 December 2026.** Place NEW closer to the first unread message in desktop and phone channel chat. Leave 8 px between the badge and the first unread row, counting the group margin only once. Above the badge allow 12 px in Compact, 16 px at default density and 22 px in Comfy. When a date immediately precedes NEW, leave 12 px between the two divider boxes.

Start a fresh group with the author's avatar, name and time even if the same person wrote the last read message. Align the line and badge with the feed gutters. On desktop place the first unread row's toolbar above the row, leaving 8 px between its right edge and NEW. Check both hover and keyboard focus at the minimum chat width, plus unread mentions, opening and dismissing the divider. Keep the existing read position and announcement behaviour.

<a id="r09"></a>**R09 · Option A · Selected 17 December 2026.** In desktop and phone channel chat, place a one-line preview above the reply author's name. Draw an elbow from the centre of their avatar column to the preview. Align the preview's leading edge with the author and message text. Keep the name and answer together. Use a subtle tint on hover, focus and press, with a visible keyboard outline.

Use a 24 px minimum desktop target and a 44 px minimum phone target. Reserve the phone menu space once. Limit the quoted name to 40% of the preview and truncate long text visually while preserving the accessible label. Keep the jump action available when the original might still be retrievable from the host. Check that the quote, message actions and R08 badge remain independently visible and reachable.

<a id="r10"></a>**R10 · Option A · Selected 17 December 2026.** In narrow desktop channel chat, show only More beside a quoted reply on hover or keyboard focus. Keep it in the end gutter, vertically centred on the preview with at least 8 px of clearance. Keep the quote steady and clickable. Reply and React take an extra click through More. Preserve right-click and Shift+F10.

Use the available message text width so short and long quotes in the same pane have the same controls. The trial restores the full toolbar at 480 CSS px of text width and reserves its space before hover. Keep R08 placement for the first unread reply and the phone interaction from R03. Check both sides of the cutoff, skip hidden buttons with the arrow keys and restore focus on Escape.

<a id="r11"></a>**R11 · Option C · Selected 17 December 2026.** In desktop and phone channel chat, show “Replying to” and the author on the first line above the draft. Put the original message excerpt on its own line directly below, aligned with the start of “Replying to”. Truncate each line independently. Keep the full author and spoiler-safe preview available to assistive technology. Use a short description for media and unavailable originals.

Keep Cancel beside both lines with at least a 24 px desktop or 44 px phone target. The trial uses 46 px of height on desktop and 50 px on phone. Grow upward so the draft and Send stay in place. Check that Cancel and Escape preserve the unsent draft and return focus to it. Verify with attachments, a wrapped draft, large text and the phone keyboard open.

<a id="r12"></a>**R12 · Option C · Selected 17 December 2026.** In channel chat, stack staged attachments in compact full-width rows between the R11 reply preview and the draft. Align thumbnails, file names and sizes, with Remove in a consistent trailing column. Show a count for multiple files and the visible range when the list scrolls. Keep each full file name available to assistive technology and name each Remove button for its file.

Show two ordinary rows before vertical scrolling, or one when the visible phone viewport is short. The trial uses a 420 px height threshold. Allow extra height for video controls. Keep the draft and Send in place, preserve the reply and restore focus after removal. Check single files, long names, the maximum file count, compression states and the keyboard. Use at least 24 px desktop and 44 px phone targets for Remove and Compress.

<a id="r13"></a>**R13 · Option B · Selected 17 December 2026.** In desktop and phone channel chat, explain a failed send beneath the affected message, then show the available actions as labelled buttons on a separate row. Align the row with the message text. Use the shared 8 px action gap, 28 px desktop buttons and at least 44 px phone targets. Wrap whole buttons when needed. Keep the reason, actions and attachment together.

Put the safe recovery action first and Discard last. Offer Retry only when applicable. When the text can be sent without failed attachments, label that action “Send text only”. Ask before removing attachments and sending the text or discarding a message. Explain what will be lost, focus Cancel first and restore focus on Escape. Verify file-only failures, loss of access, review after sign-in and offline messages waiting to send. Keep the cross-channel Unsent notice independent.

<a id="r14"></a>**R14 · Option C · Selected 17 December 2026.** Show a compact Unsent count at the trailing edge of the typing row when any message needing attention or its recovery actions are out of view. Include messages in other channels and closed threads. Hide the count when all affected messages and actions are fully visible. Exclude pending sends that will retry automatically. Keep Unsent available in the server menu while any item needs attention.

Align the count with the right edge of the main composer and centre it vertically with the typing indicator. Preserve the row height while scrolling. Keep the button available while focused or while its dialog is open. Return focus to the draft if the last item clears. Verify partially hidden actions, changing channels, lost access, long typing names, draft retention and the phone keyboard.

<a id="r15"></a>**R15 · Option C · Selected 17 December 2026.** On desktop and phone, let people retry or send an individual message directly from Unsent. Show its destination, thread or reply context, time, content, attachments and reason before the actions. Keep spoilers hidden until revealed. Preserve the open conversation, reading position, reply target, draft and staged files.

Use the R13 labels, order and confirmations. Offer Retry for recoverable failures and an explicit Send for review after sign-in. Omit delivery actions when access was lost or the destination was deleted. Keep Copy text when there is text. Prevent duplicate attempts, show progress and report failures on the affected item. After success, move focus to the next item or return to the draft when the list empties. Check offline and locked states, concurrent changes in other tabs and cancellation. File recovery is a separate decision.

<a id="r16"></a>**R16 · Option A · Selected 17 December 2026.** In Unsent, show each attachment’s name and size with Save aligned in a trailing column. Use the same row structure as R12. Show the first three files and expand the rest in place with a labelled count. Keep the extension visible on long names and include the full file name in the accessible name of Save. Flag oversized files individually only when the size limit is known.

Offer a local copy while the signed-in user can access their outbox, including offline, after losing channel access or when a thread is deleted. Keep a locked profile private. Saving must leave the item, chat draft and reading position intact. Restore focus after cancellation and avoid claiming completion without confirmation from the platform. Verify saved bytes and names on Windows, web and phone. [Try the file recovery examples](index.html#file-example).

<a id="r17"></a>**R17 · Option A · Selected 17 December 2026.** Open a separate confirmation over Unsent for Discard and Send text only. Name the action, explain what will be removed and show the destination, message and attachment count. Keep the R16 file rows and Save available. For long lists, scroll the content while keeping Cancel and the final action visible. Align the trailing edge of Save with the final action and keep an 8 px gap between buttons.

Focus Cancel first. Escape dismisses only the confirmation and returns focus to the original action without moving the list. Guard against repeated taps. Recheck the item before acting and handle changes in another session without acting on a different message. [Try the confirmation examples](index.html#confirm-variant).

<a id="r18"></a>**R18 · Option C · Selected 17 December 2026.** In desktop and phone chat, place Cancel then Save inside the bottom right of the editor for a sent message. Keep the original message visible above it. Align the editor’s outside edges with the message text column. Give the editor one focus outline while typing and each button its own visible keyboard focus. Keep an 8 px gap between buttons and use 28 px desktop and at least 44 px phone targets.

Keep the buttons in place when shortcut hints change. Show hints only when enabled and appropriate for the input device. Let hints wrap onto a separate line in a narrow editor. Place a conflict notice between the text and the actions. Check long edits, the phone keyboard and a separate unsent draft in the main composer. [Try the editing examples](index.html#edit-placement).

<a id="r19"></a>**R19 · Option B · Selected 17 December 2026.** While editing a sent message on a touch device, Return starts a new line. Apply the edit with the R18 Save button. Keep it reachable above the keyboard as the text grows. A connected keyboard can also use Ctrl+Enter or ⌘+Enter. Keep Enter to save and Shift+Enter for a new line on desktop, even in narrow windows.

Use the primary pointer type for the trial. Respect input method composition and keep shortcut hints consistent with the active behaviour. Verify predictive text, an attached keyboard and assistive input on phones before adoption. New messages and thread replies are a separate decision. [Try the Return examples](index.html#return-variant).

<a id="r20"></a>**R20 · Option A · Selected 17 December 2026.** On phones, Return sends a new message or thread reply immediately. Keep the existing key label and visible Send button. With a physical keyboard, Shift+Enter inserts a line break. A software keyboard without Shift+Enter may offer no direct way to insert a line break here.

Keep the R19 exception for editing a sent message. Return adds a line there and Save applies the edit. Respect input method composition and let open suggestion lists handle Return first. Verify both operations with shortcut hints on and off. [Try the message and thread examples](index.html#compose-variant).

### Voice and device switching decisions

<a id="v01"></a>**V01 · Option B · Selected 17 December 2026.** On desktop and phone, put a radio button to the left of each voice option. Fill the selected circle and shade its row. Align the circles with the first line of each option and give labels and details a shared left edge. Keep selection visible with shortcut hints off, on hover, in forced colours and with keyboard focus on the confirmation button.

Expose one checked mode in the radio group. Keep keyboard focus distinct from selection. Selecting a mode updates the confirmation label. Joining from this prompt requires confirmation. V05 moves the device check into the heading. Keep phone targets at least 44 px tall. Verify long device names and compare hint states without shifting the labels. [Try the selection examples](index.html#voice-marker).

<a id="v02"></a>**V02 · Option B · Selected 17 December 2026.** Show “Saved” beside a voice mode only when the current account has explicitly remembered that mode for this room on this device. Omit the label when the prompt uses the general preference. Keep it on the stored mode while the user explores other options. Only update it when the stored choice changes.

The V01 radio and shaded row show the current selection. Include “for this room on this device” in the accessible text for “Saved”. Verify both modes, rooms without a saved choice, unavailable storage and long device names with hints on and off. [Try the saved choice examples](index.html#voice-tag).

<a id="v03"></a>**V03 · Option C · Selected 17 December 2026.** A one-off join keeps the room’s saved mode. With no saved mode, offer an unchecked Remember box. When a different mode is selected, offer an unchecked Save box that names the replacement. When the saved mode is selected, show its status instead. Give saved choices a separate Forget button.

Forget leaves the current selection alone. Show “Forget when I join” with Undo until confirmation. Undo restores the pending choice. Apply a replacement or removal only on join confirmation. Cancel and device checks leave storage untouched. The next visit after removal uses the general preference. Keep the V02 label on the stored mode until the change succeeds. Report storage failures. [Try keeping, replacing and forgetting a choice](index.html#voice-memory).

<a id="v04"></a>**V04 · Option C · Selected 17 December 2026.** Use the same confirmation rule for `/join` and the Join button on a member invite. When out of voice, use this room’s saved mode on this device if available, otherwise the general preference.

| Effective mode | What happens |
| --- | --- |
| Listen only | Join immediately with the microphone off. |
| Microphone saved for this room and general setting Use microphone | Join immediately, subject to microphone permission. |
| Any other microphone choice | Show the prompt before opening the microphone. The general setting alone never authorises immediate mic use. |
| Ask before using mic | Show both modes with Join with mic focused. The device check is optional under V06. |

Confirm before switching rooms. Keep an existing call in the same room unchanged. Check access and invite validity before joining. Keep ordinary room navigation, links, device transfers and explicit rejoin actions separate. Verify both entry points with missing storage, conflicting preferences and denied permissions. [Try the confirmation rules](index.html#entry-variant).

<a id="v05"></a>**V05 · Option C · Selected 17 December 2026.** Place a separate Check devices button at the trailing edge of the room heading on desktop and phone. Centre it vertically beside the title. When they cannot fit together, wrap the whole button onto the next line at the heading’s leading edge with the shared action gap. Keep the phone target at least 44 px tall. Keep only Join with microphone and Listen only in the radio group.

Open the tester in one action. Opening it never joins a call or requests mic access. Only Test microphone starts a mic test. Show the selected mode in the tester and hide the join controls while testing. Done or Escape stops the test and returns focus to the join confirmation. Preserve the selected mode, Saved label and pending Save or Forget without writing to storage. Verify a long room switch heading, keyboard use and a narrow phone. [Try the three device check placements](index.html#voice-check).

<a id="v06"></a>**V06 · Option A · Selected 17 December 2026.** When Ask before using mic (formerly Check devices) is the general preference and this room has no saved choice, an explicit `/join` or accepted member invite while out of voice opens the prompt with both modes visible. Select Join with microphone and focus Join with mic. The button beside the title opens the optional tester. Opening the prompt never requests mic access or joins a call.

Enter on the focused Join with mic button confirms joining, even if the user has skipped the tests. Keep the focus outline distinct from the radio selection. Verify Enter, Escape, Listen only and the Check devices button. Preserve V04 for saved choices and avoid moving focus when someone simply browses a room. [Try the three initial states](index.html#voice-setup).

<a id="v07"></a>**V07 · Option C · Selected 17 December 2026.** In Voice & audio settings, show all three “When joining voice” options as stacked radio rows. Keep each explanation visible beside its radio, including the two unselected options. Align radio circles with the first line and give each title and its explanation a shared left edge. Shade the selected row. Stack the group below the heading on narrow screens. Keep each phone target at least 44 px tall.

Explain that these rules apply to `/join` and member invites. A room saved as Listen only always joins with the mic off.

- **Use microphone** opens the mic immediately only where microphone use was saved. Ask if the room has no saved choice.
- **Listen only** keeps the mic off. Ask first if microphone use was saved for that room.
- **Ask before using mic** requires confirmation even where microphone use was saved. Keep the existing `setup` value and the old search term “Check devices”. The V05 tester button keeps its name.

Verify the descriptions and arrow-key order, stable layout on selection, and V04 outcomes for all nine combinations of general preference and room choice. [Compare the three Settings treatments](index.html#preference-trial).

<a id="v08"></a>**V08 · Option B · Selected 17 December 2026.** Give “When joining voice” its own card after Voice quality and before Advanced, on desktop and phone. Keep the three V07 explanations visible together without requiring anyone to open Advanced. Settings search should take the user directly to the chosen radio. Keep the device controls in their existing positions.

Align the heading with Microphone and the radio group’s right edge with the other controls. Use the same card spacing above and below. Verify the first screen and the scrolled view at 320, 390, 820, 1240 and 1440 px. [Try the placement examples](index.html#placement-trial).

<a id="v09"></a>**V09 · Option B · Selected 17 December 2026.** Below the V08 card, use one full-width Advanced button for all advanced voice settings. Start collapsed. Align the name with other row labels, with the count and chevron at the trailing edge. Give the entire header a target at least 44 px tall. The chevron changes direction without shifting the header.

Count the settings the button reveals, including visible disabled controls. Exclude unavailable rows, such as stream previews when the room does not offer them. Recalculate when availability or placement changes. Use `aria-expanded` and `aria-controls`. Enter and Space toggle the section. Keep focus on the button when collapsing. A search result for an enclosed control opens the section and focuses that control. A result elsewhere leaves Advanced alone. [Try the three arrangements](index.html#advanced-trial).

<a id="v10"></a>**V10 · Option B · Selected 18 December 2026.** On desktop and phone, put Voice volume directly below Output and above Voice quality. Keep Microphone volume and Soundboard volume inside Advanced. V09 now counts six settings, or seven with stream previews. Leave the V08 join card between Playback and Advanced.

Align slider labels with the device labels and the right edge of each percentage with the controls above. Reserve four characters for the reading so changing the value keeps the track still. On phones use the full row width and keep the slider target at least 44 px tall. Search for Voice volume focuses it directly, while search for either of the other levels opens Advanced first. [Try the three placements](index.html#volume-trial).

<a id="v11"></a>**V11 · Option A · Selected 18 December 2026.** In Voice & audio on desktop and phone, show only the current percentage beside each volume slider. Leave the track free of extra numbers and ticks. Voice volume still ranges from 0% to 100%. Microphone and Soundboard volume still range from 0% to 200%. Keep the native range values and the V10 alignment, including the fixed space for the current value. [Try the three scales](index.html#scale-trial).

<a id="v12"></a>**V12 · Option B · Selected 18 December 2026.** Match the Microphone and Output selectors across their separate cards, and give both test buttons one shared width. Keep both edges of each column aligned within 0.5 CSS px. Keep the selector still through Test mic, Starting…, Stop mic test and Retry mic test. Size the button column for its longest label. The English trial used 220 px selectors and 116 px buttons with an 8 px gap. Centre the 34 px field and 28 px button vertically.

When space runs out (below 520 px of card content width in the trial), stack a full-width selector above a leading-aligned test button. Retain the shared button width and 44 px minimum touch targets on phones. Truncate long names in the closed selector while keeping the full choice available. Keep Voice volume directly below Output as in V10. [Try the three arrangements](index.html#device-trial).

<a id="v13"></a>**V13 · Option B · Selected 18 December 2026.** When the browser offers “Choose another output”, show it as a separate, quiet outlined button. Align both edges with the Output selector within 0.5 CSS px. Place the button below the selector on desktop. In the stacked layout keep Play test sound directly after the selector, followed by the full-width chooser. Keep the 8 px gap, V12 test button alignment and 44 px minimum touch targets.

Keep the chooser out of the list of devices. Give it its own focus stop after Play test sound. When unavailable, omit it and its gap. Check that cancelling the picker preserves the device and restores focus. [Try the three arrangements](index.html#picker-trial).

<a id="v14"></a>**V14 · Option B · Selected 18 December 2026.** On desktop and phone, show the sensitivity threshold in dB above its handle. Keep the live microphone level and the −60 dB and 0 dB endpoints below the bar. Reserve 20 px above the meter for the value in Auto and Manual. Use tabular numerals, centre the value over the handle within 0.5 CSS px and clamp the text inside the meter edges at either end. With a fixed threshold, a changing input level must never move its value or resize the row.

Keep the readout clear of the focus outline and pointer input. Preserve the 44 px phone target, slider name, threshold and mode in the accessible value, keyboard steps and drag behaviour. [Try the three arrangements](index.html#threshold-trial).

<a id="v15"></a>**V15 · Option B · Selected 18 December 2026.** On desktop and phone, centre the live Input reading below the sensitivity meter, between the −60 dB and 0 dB endpoints. Keep the V14 threshold above its handle. Keep the reading centred within 0.5 CSS px of the bar’s midpoint and give the digits a fixed width. Changing levels must leave the label, endpoints and row height still. A missing reading shows “Input —” in the example, distinct from a measured −60 dB.

Keep the slider’s accessible value informative about the threshold, mode and available input level. Avoid announcing every meter update. [Try the three arrangements](index.html#live-trial).

<a id="v16"></a>**V16 · Option C · Selected 18 December 2026.** In the docked desktop channel sidebar while reading text chat, separate the active call from the list with a full-width 1 px top divider. Use the sidebar background without a surrounding card. Match W04 by starting the signal bars and call actions at `--panel-pad` (16 px) and both status lines at 40 px from the inside edge. Allow 18 px for the bars and `--control-gap` (6 px) before the text. Inset the end of the action row by 16 px.

Check those edges within 0.5 CSS px at 200, 232, 264 and 380 px. Preserve the order and targets of the controls, the height of the panel and the 66 px profile strip below. V38 moves the panel and its divider up 10 px, keeping W12’s composer positions fixed. Check the connection label beside latency at minimum width and signal visibility in forced colours before shipping. The phone drawer and on-stage call controls keep their own layouts. [Compare the three treatments](index.html#dock-trial).

<a id="v17"></a>**V17 · Option B · Selected 18 December 2026.** In the docked desktop channel sidebar, start the 32 px profile avatar at `--panel-pad` (16 px) on the same line as the channel icons and V16 signal bars. For fine pointers use `--action-gap` (8 px) between the 32 px Mute, Deafen and Settings buttons. Keep the Settings hit box 8 px from the trailing edge. The 18 px glyph ends 15 px from that edge. Keep these positions with and without a call. See W21 for touch spacing.

Align the avatar and buttons within 0.5 CSS px of the W12 tool centres in the 66 px strip specified in V38. At 264 px this leaves 75 px for the name and status, at 232 px it leaves 43 px and at 200 px only 11 px. Review how to handle narrow labels separately. [Compare the strip layouts](index.html#profile-trial).

<a id="v18"></a>**V18 · Option B · Selected 18 December 2026.** Below 232 CSS px of docked desktop sidebar width, visually hide the name and status in the profile strip. Hovering over the avatar shows the full name and current status. W22 adds tap and keyboard access. Expose both lines once to assistive technology. Use a hollow dot for offline and a filled dot for online, including in forced colours. Preserve all three controls and their pressed states.

At 232 px and above, including the compact preset, show both lines again. Base this on sidebar width including its divider. Verify 200, 216, 231, 232 and 264 px with and without a call. Keep V17’s insets, button gaps and V38’s 66 px strip height through the transition. Verify access to the full identity with a keyboard and screen reader before shipping. [Try the narrow layouts](index.html#narrow-trial).

<a id="v19"></a>**V19 · Option B · Selected 18 December 2026.** Below 232 CSS px of docked desktop sidebar width, move latency into Connection details. Make the signal bars the button that opens it. Keep the status and room lines at the V16 text inset. At 232 px and above, show the reading on the right and use it to open the same details.

Keep the bars at 16 px and the text at 40 px from the inside edge, with W24’s exception for touch. Provide a target at least 24 px square with a visible focus ring and an accessible name including “Connection details” and the current reading when available. Preserve focus when crossing the threshold. Verify Enter, Escape, focus return, forced colours and two-, three- and four-digit readings. The status still returns to the call. [Try the three arrangements](index.html#latency-trial).

<a id="v20"></a>**V20 · Option A · Selected 18 December 2026.** In the desktop sidebar during Listen only, keep the microphone icon and use “Turn on mic” at every width. Keep “Turn on microphone” as the accessible name and tooltip. The action requests microphone access and can enable the microphone immediately when permission has already been granted. Keep Leave beside it in the existing two-to-one layout.

Check that the label fits without truncation at 200, 232, 264 and 380 px, including the compact preset. Keep the 30 px face height, V16 panel height and V17 profile strip position. See W23 for touch targets. Scope this wording to the desktop sidebar. [Compare the Listen only buttons](index.html#listen-trial).

<a id="v21"></a>**V21 · Option A · Selected 18 December 2026.** In Listen only, keep the neutral crossed-out mic beside the desktop profile. Name the action “Turn on microphone” in the tooltip and accessible label. Remove the pressed state while it serves as an action. Activating it requests microphone access directly, just like V20. With permission already granted, one click can make the microphone live.

Keep the 32 px target, 8 px gaps and V38’s 66 px profile strip. Preserve the existing disabled state while deafened for this trial. Check that the selected room preference survives activation and that a failed attempt leaves the listener connected with a reason. [Compare the profile controls](index.html#profile-mic-trial).

<a id="v22"></a>**V22 · Option A · Selected 18 December 2026.** In Listen only, the desktop mute shortcut requests microphone access immediately, including when Noise is in the background. Play the mic-on sound once when activation succeeds. With access already granted, one press can make the microphone live before the sound plays. Keep the current window in front.

Handle one press once, including when Windows and the page both receive it or another server owns the call. A denied or failed request leaves the mic off and gives a reason. Never play the success sound for an unsuccessful request. Check the actual Windows hotkey and audible feedback with another app in front. Keep the V20 and V21 buttons and normal in-call mute behaviour. [Try the shortcut simulations](index.html#mute-shortcut-trial).

<a id="v23"></a>**V23 · Option A · Selected 18 December 2026.** In Listen only, running `/mute` in desktop or phone chat requests microphone access directly. Show “Turn on your mic” beside the command before activation. Enter on the selected suggestion or a tap can run the command, even when only `/m` has been typed. Apply the same rule to channel chat and thread replies.

Wait for the result. On success, play the mic-on sound once, report the actual mic state and clear only the submitted command. Preserve any newer draft. On denial or failure, stay in Listen only, explain why and keep the command available without playing the success sound. Guard against duplicate activation. Preserve the existing toggle in ordinary calls. [Try the command alternatives](index.html#mute-command-trial).

<a id="v24"></a>**V24 · Option A · Selected 18 December 2026.** If you muted yourself before joining in Listen only, deliberately turning on the microphone clears that earlier self-mute as soon as the microphone connects successfully. Apply this to V20–V23. In voice activity mode you can speak immediately. With push-to-talk you still need to hold the talk key.

Keep the earlier mute if activation fails, is cancelled or never starts. Joining with a mic, automatic input replacement and reconnection must not clear it through this rule. Keep moderator mute and deafening independent. Check the actual state before playing the success sound or reporting “Mic on”. [Try the earlier mute scenarios](index.html#prior-trial).

<a id="v25"></a>**V25 · Option A · Selected 18 December 2026.** If you try to turn on your mic in Listen only while deafened, leave it off. Explain “Undeafen first to turn on your mic.” Undeafening restores incoming sound and leaves you in Listen only. Turning on the mic requires a separate action.

Apply this rule to call and profile controls, the in-app and Windows background shortcuts and `/mute` in chat and threads. Do not request microphone access, queue activation, clear a prior mute or play the mic-on sound while deafened. Keep a blocked command available. Leave the foreground window alone. Check that undeafening after any blocked attempt never starts capture. [Try the deafened scenarios](index.html#deaf-trial).

<a id="v26"></a>**V26 · Option A · Selected 18 December 2026.** If you try to turn on your mic in Listen only while a moderator has muted you, keep the microphone off and explain “Muted by a moderator. Mic stays off.” When the moderator lifts the mute, stay in Listen only. Wait for a separate action from the listener before starting the microphone.

Apply this to deliberate activation from the call controls, profile, shortcuts, palette and `/mute` in chat and threads. A blocked request must not open the device, queue activation, clear an earlier self-mute or play the success sound. Recheck the mute after a permission prompt. Keep host enforcement and ordinary microphone calls unchanged. Check the sequence through mute removal and a fresh activation. [Try the moderator mute scenarios](index.html#moderator-trial).

<a id="v27"></a>**V27 · Option B · Selected 18 December 2026.** In Listen only, tapping the neutral crossed-out mic in the phone call bar above chat turns on the microphone directly. Give the button the accessible name “Turn on microphone” and omit the pressed state while it serves as an action. With permission granted and voice activity enabled, one tap can make you audible immediately.

Keep the 44 px target and 8 px gap to Leave. Align the 60 px bar with both draft edges and centre Leave over Send. Keep the keyboard-open header shortcut to the call. Apply V24–V26 to the tap. Play the mic-on sound once on success, retain push-to-talk gating and explain failures without leaving Listen only. Check status and latency at 320 px, repeated taps and blocked activation. [Try the phone call bars](index.html#pill-trial).

<a id="v28"></a>**V28 · Option B · Selected 18 December 2026.** In Listen only, a headset or system microphone command received by a browser can turn on the mic only when the Noise page is visible. If the page is hidden, keep the microphone off. On return, explain how to turn it on in Noise. Never queue the request, open the device on return or play the success sound for a blocked command.

When visible, apply V24–V26 and play the mic-on sound once after successful activation. Keep ordinary mute and unmute, hangup and the Windows app’s V22 shortcut unchanged. This rule covers phone and desktop browsers that deliver the command. Test a hidden press, return with the mic still off, then a fresh visible press. [Try the system mic controls](index.html#system-trial).

<a id="v29"></a>**V29 · Option B · Selected 18 December 2026.** While typing on a phone during a call, show the signal bars, room name and a 16 px microphone state icon in the header. Replace the numeric delay with the icon. Keep the whole indicator a single 44 px-high button. Tapping the icon opens the call, closes the keyboard and leaves the microphone unchanged.

Keep the icon centred above Send and the button’s right edge aligned with the draft. Reserve the icon slot across state changes. Use a plain mic when enabled, a crossed-out mic for Listen only or mute, crossed-out headphones when deafened and an ellipsis while connecting. Include the full room name and precise state in the accessible name, including moderator mute and push-to-talk. Shorten long room and channel names with ellipses so both stay visible at 320 px. [Compare the phone indicators](index.html#chip-trial).

<a id="v30"></a>**V30 · Option B · Selected 18 December 2026.** On the phone call screen, group “Listening only” and “Your mic is off” on two lines beside “Turn on mic”. The header already names the room. Align the crossed-out microphone with the first line and centre the button beside the text. Match the draft’s 10 px side insets. Keep “Turn on microphone” as the accessible name and tooltip.

Keep the action at least 44 px high and on one line. The standard banner is 60 px high at 320 and 390 px. Allow longer explanations to wrap and move the whole action below the text when space runs out. Keep V24–V26 in effect, show a pending request once and retain the separate recovery banner for equipment or permission failures. Scope this arrangement to the Listen only banner. [Compare the phone banners](index.html#listener-trial).

<a id="v31"></a>**V31 · Option A · Selected 18 December 2026.** When the browser blocks microphone access on the visible phone call screen, keep the recovery banner and also show a temporary Help notice below the header. Leave the draft, call controls and recovery actions clear. Omit the extra notice if it would cover the error or its actions. Dismiss it after 12 seconds unless it holds focus.

The banner stays available after the notice closes. Help in the notice opens the same instructions as Show help and moves focus to the disclosure. Try again after a second denial shows the guidance automatically. Announce the failure once. Align the banner with the draft and keep the 44 px actions 8 px apart. Keep feedback outside the call screen separate. [Compare the phone recovery options](index.html#denial-trial).

<a id="v32"></a>**V32 · Option B · Selected 18 December 2026.** If the browser blocks the microphone in visible phone chat, show the V31 Help notice below the header for 12 seconds and mark the mic as blocked immediately. While reading, replace the call bar’s secondary line with “Mic blocked”. While typing, put an exclamation mark beside the crossed mic and include “Microphone blocked” in the call indicator’s accessible name. Keep the mic centred over Send and the whole indicator a single open-call button.

Keep the draft, caret and keyboard in place. Help opens the call with instructions expanded. Keep the bar’s mic available to retry. The indicator describes the last attempt and stays after the notice expires until a retry succeeds or the call ends. Announce each denial once. Skip the temporary notice if it would obscure suggestions or controls, and keep it while it holds focus. [Compare the phone chat options](index.html#chat-block-trial).

<a id="v33"></a>**V33 · Option C · Selected 18 December 2026.** On the phone call screen, if the mic is missing or won’t start, offer “Choose input” beside “Try again” when another microphone is available. Open the selector in place and focus it. Changing the input leaves you in Listen only. Wait for a separate tap on Try again before requesting the mic. With no alternative input, show a short fix for the problem and Try again alone.

Align the banner with the draft and keep 8 px between 44 px actions. Keep Try again on the same horizontal line as the selector opens and closes. On failure, update the reason and keep focus on retry. V24–V26 still govern activation. Handle browser denial under V31–V32 and a disconnected live track separately. [Compare the phone input options](index.html#device-error-trial).

<a id="v34"></a>**V34 · Option B · Selected 18 December 2026.** On a phone call with chat and no shared video, keep the full tiles when they fit above microphone recovery. When there’s too little room for a tile, show one 44 px row aligned with the banner and draft. Keep yourself first, preserve the order of the other people and show “+N” for anyone who doesn’t fit. Open the full list from +N and return focus on close. Keep names and mic states accessible. Mark a speaker with a ring and sound bars, or put the sound bars on +N for someone outside the row.

In short landscape, use a tappable participant count in the room header instead of the row so the call controls stay reachable. The trial uses a 99 px minimum tile budget and the header count at heights up to 420 px. Keep the treatment stable as Help or Choose input opens and closes. Restore the regular grid after recovery and preserve the reader’s place. [Compare participant layouts](index.html#recovery-people-trial).

<a id="v35"></a>**V35 · Option C · Selected 18 December 2026.** In short phone landscape during microphone recovery, put recovery on the left and room chat on the right. Keep the draft and its tools on one row below the messages. Keep the participant count in the header and centre the call controls across the full width below both columns. This arrangement covers calls with chat, no shared video and the keyboard closed.

Align the recovery banner and input selector on both edges. Keep the divider between the header and dock, apply safe areas once at the outer edges and keep the draft, tools and Send on one centre line. The trial gives recovery 46% of the available width up to 300 px. Return to one column after recovery, preserving the draft, caret and reading position. [Compare landscape layouts](index.html#landscape-chat-trial).

<a id="v36"></a>**V36 · Option B · Selected 18 December 2026.** In V35’s narrow chat column, group Attach, Emoji and GIF under +. Keep +, the draft and Send on one centre line. When all the tools fit with at least 180 px left for writing, show them inline. The trial switches at a composer width of 374 px. Use the available width after safe areas and insets, independent of message length and recovery state.

Name the tools in the accessible label for + and expose its expanded state. Keep each action at least 44 px square. In the trial, one horizontal row opens above the draft. Close it on a second tap, Escape, a tool choice, a tap outside or the end of recovery. Preserve the draft, caret and reading position. Return focus to + on Escape. [Compare draft tools](index.html#landscape-chat-tools).

<a id="v37"></a>**V37 · Option C · Selected 18 December 2026.** When the software keyboard reduces the available height during mic recovery in short phone landscape, give room chat the full width. Collapse the call dock and recovery panel. Keep V34’s participant count and a single mic status button in the header. Show “Mic blocked” for permission denial and “Mic unavailable” for a device problem. Align the button’s trailing edge with the draft and its mic icon with Send. Keep the 44 px targets and V36’s grouped tools.

Wait for the keyboard inset before switching. Tapping the status closes the keyboard, restores V35’s two columns and the dock, and focuses the open selector or Try again. Dismissing the keyboard directly restores the layout without forcing focus out of the draft. Keep the selected input, draft, caret and reading position. A hardware keyboard alone keeps V35. [Compare layouts while typing](index.html#landscape-chat-key).

<a id="v38"></a>**V38 · Option C · Selected 18 December 2026.** In the docked desktop channel sidebar, use a 66 px profile strip. Allow 1 px for the top divider, 12 px above the 32 px avatar and buttons, and 21 px below. Centre the avatar, Mute, Deafen and Settings 37 px above the window bottom, on the same line as the chat and thread tools. Use the same strip with no call, no thread or no composer.

This supersedes the earlier 56 px height in V16–V18 and V21. Give up 10 px of channel space. Move the entire call panel up with the profile and retain its height. Keep V17’s side insets and gaps, V18’s narrow treatment and W12’s composer positions. Check the three centres within 0.5 CSS px. Keep the phone drawer unchanged. [Compare desktop bottom alignment](index.html#bottom-trial).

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
