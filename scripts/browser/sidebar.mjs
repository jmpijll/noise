// Docked desktop sidebar in a disposable client. The host supplies the rooms
// and people. Synthetic presence and watch entries avoid media permissions.
import assert from 'node:assert/strict';
import { installCleanup, startDevUi } from '../dev-ui.mjs';
import { inspectAppState } from '../ui-shots.mjs';

installCleanup();
const arg = process.argv.indexOf('--binary');
const host = await startDevUi({ port:0, seed:'demo', voice:false, sessionFile:false,
  binary:arg < 0 ? undefined : process.argv[arg + 1], log:() => {} });
try {
  const info = { seed:'demo', origin:host.origin, channels:host.channels, members:host.members,
    signIn:{ jamie:host.signInUrl('jamie') } };
  await inspectAppState({ name:'sidebar', size:[1440,840], setup:app => app.ready() }, info, false, async (app, browser) => {
    const run = fn => browser.evaluate('(' + fn.toString() + ')()');
    const ids = ['mara','jules','theo','rik'].map(k => host.members[k].member_id);
    await browser.evaluate('window.lounge=' + host.channels.lounge + '; window.people=' + JSON.stringify(ids));
    await run(async () => {
      const source = performance.getEntriesByType('resource').find(e => e.name.includes('/room-media.mjs'));
      const { RoomMedia } = await import(source.name);
      for (const key of ['refreshRoomData','renderRoom']) {
        const original = RoomMedia.prototype[key];
        RoomMedia.prototype[key] = function(...args) {
          window.sidebarMedia = this;
          RoomMedia.prototype[key] = original;
          return original.apply(this, args);
        };
      }
      window.dispatchEvent(new Event('noise:refresh'));
    });
    await app.waitFor('room catalog', '!!window.sidebarMedia');
    // W57. Exercise the live bindings in both directions without requesting
    // a camera, a microphone, or a native screen picker.
    const channelChecks = await run(async () => {
      const media = sidebarMedia, share = media.screenShare;
      const other = [...media.rooms.keys()].find(id => id !== lounge);
      if (other == null) throw Error('A second voice room is required');
      const previousCall = media.call, previousShare = share.active;
      try {
        const active = share.active = { channel:lounge };
        const same = media.joinBlocked(lounge);
        const different = media.joinBlocked(other);
        const joined = await media.beginCall(other, 'listen');
        const retained = share.active === active && !media.call;
        share.active = null;
        const standalone = !share.blocked(other);
        // A second signed-in client can own an original share here. No
        // access to the mic should be requested for an incompatible call.
        const catalog = media.rooms.get(lounge), tracks = catalog.tracks;
        try {
          const own = {kind:'video', member_id:media.memberId, track:10};
          catalog.tracks = [{...own, rendition_of:9}, {...own, member_id:-1}, {...own, kind:'audio'}];
          if (media.joinBlocked(other)) throw Error('A rendition, remote member or audio track blocked joining');
          catalog.tracks.push(own);
          if (media.joinBlocked(lounge) || media.joinBlocked(other) !== different ||
              media.joinBlocked(other, {accessOnly:true})) throw Error('Own share on another device');
        } finally { catalog.tracks = tracks; }
        const call = media.call = { channel:lounge, listening:true };
        const allowed = !share.blocked(lounge);
        const rejected = await share.begin(other) === false;
        // A call might also start while a source sheet is already open.
        await share.start(other);
        return [same, different, joined, retained, standalone, allowed, rejected, media.call === call && !share.active];
      } finally {
        media.call = previousCall;
        share.active = previousShare;
      }
    });
    assert.deepEqual(channelChecks, [null,'Stop sharing before joining a different call.',false,true,true,true,true,true]);
    await run(() => {
      const store = sidebarMedia.store, original = store.host.bind(store);
      store.host = async (area, request, ...rest) => {
        const reply = await original(area, request, ...rest);
        if (area !== 'presence' || request.channel !== lounge) return reply;
        const [muted, moderated, , publisher] = people;
        return { ...reply, voice_members:people.slice(0,3), members:people, server_muted_members:[moderated],
          voice_preview:{ version:1, preview_rev:Date.now(), members:[
            { member_id:muted, muted:true }, { member_id:moderated, server_muted:true }] },
          tracks:[muted, moderated, publisher].map(id => ({
            kind:'video', track:id, member_id:id, codec:'av1', generation:50 + id })) };
      };
      document.body.dataset.shortcutHints = 'on';
      window.q = selector => document.querySelector(selector);
      window.room = '#voice-room-' + lounge;
      window.dispatchEvent(new Event('noise:refresh'));
    });
    await app.waitFor('three live rows', 'document.querySelectorAll(room + " button.occupant-live-tag").length === 3');
    for (const touch of [false,true]) {
      await browser.send('Emulation.setTouchEmulationEnabled', { enabled:touch, maxTouchPoints:5 });
      for (const width of [200,231,232,264,380]) {
        await browser.evaluate('q("#panes").style.setProperty("--left","' + width + 'px","important")');
        const result = await run(async () => {
          await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
          const box = s => q(s).getBoundingClientRect();
          const left = s => box(s).left - box('#navigation').left - 1;
          const person = room + ' .room-member';
          const badge = box(person + ' button.occupant-live-tag');
          const reveal = q('#profile-reveal');
          const meta = q('#me-strip .self-meta'), narrow = meta.hidden;
          const profileClipped = [...meta.children].some(el => el.scrollWidth > el.clientWidth);
          const available = !reveal.hidden;
          if (available) {
            reveal.focus();
            reveal.click();
            await new Promise(resolve => setTimeout(resolve, 50));
            if (document.activeElement !== reveal || !q('#profile-readout:popover-open')) throw Error('profile focus');
            const readout = q('#profile-readout');
            if (readout.firstElementChild.textContent !== q('#user-name').textContent ||
                readout.lastElementChild.textContent !== q('#user-status').textContent) throw Error('profile details');
            if (box('#profile-reveal').width < 44 || box('#profile-reveal').height < 44 ||
                box('#profile-reveal').right + 8 > box('#me-mute').left) throw Error('profile hit area');
            reveal.click();
          }
          return {
            available, profileClipped, metadataHidden:meta.getAttribute('aria-hidden') === 'true',
            axes:[left('#jump svg'), left('#jump .jl'), left('.sec-toggle span'), left('.channel-name'),
              left(person + ' .occupant-state') + 7, left(person + ' .avatar'), left(person + ' .occupant-name')],
            name:box(person + ' .occupant-name').width,
            row:box(person).height, face:[badge.width,badge.height], narrow,
            target:document.elementFromPoint(badge.right + 6, badge.top - 5)?.closest('button')?.className,
            strip:box('#me-strip').bottom - box('#my-avatar').top - 16,
            jump:[box('#jump').top,box('#jump').height],
            clipped:q('#jump .jl').scrollWidth > q('#jump .jl').clientWidth,
            focus:document.activeElement.id,
          };
        });
        assert.deepEqual(result.axes, [16,40,32,40,24,40,68]);
        assert.equal(result.name, width - 151);
        assert.equal(result.row, touch ? 30 : 28);
        assert.deepEqual(result.face, [48,16]);
        assert.equal(result.narrow, width < 232);
        assert.equal(result.available, result.narrow || result.profileClipped);
        assert.equal(result.metadataHidden, result.available);
        if (width === 232 && touch) assert.equal(result.available, true, 'compact touch name needs a full readout');
        if (touch) assert.equal(result.target, 'occupant-live-tag');
        assert.equal(result.strip, 37);
        assert.deepEqual(result.jump, touch ? [54,44] : [62,32]);
        assert.equal(result.clipped, false);
        if (width === 232) assert.equal(result.focus, result.available ? 'profile-reveal' : 'me-mute');
      }
    }
    const names = await run(() => [...document.querySelectorAll(room + ' .occupant-open')].map(e => e.ariaLabel));
    assert.match(names[0], /, muted, open profile/);
    assert.match(names[1], /Muted by a moderator/);
    assert.match(names[2], /Mic status unknown/);
    assert.match(names[3], /Streaming without joining the call/);
    await run(() => {
      const open = q(room + ' .occupant-open');
      open.focus();
      open.dispatchEvent(new PointerEvent('click', { bubbles:true, pointerType:'touch', detail:1 }));
    });
    await app.waitFor('touch name opens profile', '!!q("#member-card:popover-open")');
    await run(() => q('#member-card').hidePopover());
    await app.waitFor('profile returns to name', 'document.activeElement === q(room + " .occupant-open")');
    // Keep the mock views local to one synchronous turn. No peer can start.
    const result = await run(() => {
      const media = sidebarMedia, catalog = media.rooms.get(lounge);
      const tags = [...document.querySelectorAll(room + ' button.occupant-live-tag')];
      const original = media.watching;
      media.watching = new Map();
      try {
        for (const track of catalog.tracks.slice(0,2)) {
          const key = [lounge,track.track,track.generation,track.member_id].join('/');
          media.watching.set(key, { key, channel:lounge, track, name:catalog.members.get(track.member_id),
            figure:document.createElement('figure') });
        }
        media.drawRoom(catalog);
        media.onStateChange();
        const icons = tags.map(tag => tag.querySelector('.watch-eye').checkVisibility() ? 'eye'
          : tag.querySelector('.watch-limit').checkVisibility() ? 'limit' : 'none');
        tags[2].focus();
        tags[2].click();
        const chooser = !!q('.stream-replacement:popover-open');
        document.dispatchEvent(new KeyboardEvent('keydown', { key:'Escape' }));
        return { icons, chooser, returned:document.activeElement === tags[2] };
      } finally {
        media.watching = original;
        media.redraw();
      }
    });
    assert.deepEqual(result, { icons:['eye','eye','limit'], chooser:true, returned:true });
    assert.equal(await run(() => !!q(room + ' [data-limit]')), false);
    console.log('Sidebar passed on mouse and touch at 200, 231, 232, 264 and 380 px.');
  }, 'dark');
} finally {
  await host.close();
}
