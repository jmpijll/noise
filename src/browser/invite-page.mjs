// The invite page (UX work package 11, mockup `invite`). Opening an invite
// link asks the host about it first (invites.mjs previewInvite, no use spent,
// no session), then shows who invited you, to what and who is there, and
// either the join section or one of six states: expired, used up, revoked,
// unknown code, unreachable, or a server key that does not match the link.
// The join itself (redeem, connect, first arrival) belongs to app.mjs and is
// passed in as `join`.
import { inviteParts, previewInvite, inviteView, hasPendingJoin } from './invites.mjs';
import { encodeAvatar, paint, showImage } from './settings.mjs';
import { icon } from './icons.mjs';

const $ = (id) => document.getElementById(id);
const NAME_MAX = 32;
const cleanName = (value) => value.trim();
const nameOk = (name) => !!name && [...name].length <= NAME_MAX && !/\p{Cc}/u.test(name);

// A default portrait (the same sprite the app uses for members without a
// picture) as the host's 32 × 32 RGBA avatar.
async function portraitRgba(index) {
  const img = new Image();
  img.src = '/client/portraits.svg';
  await img.decode();
  const canvas = document.createElement('canvas');
  canvas.width = canvas.height = 32;
  const context = canvas.getContext('2d');
  context.imageSmoothingQuality = 'high';
  context.drawImage(img, index * 64, 0, 64, 64, 0, 0, 32, 32);
  return btoa(String.fromCharCode(...context.getImageData(0, 0, 32, 32).data));
}
const portraitPosition = (index) => (index * 100) / 3 + '% center';

export function createInvitePage({ join, signIn, replace, shown = () => {} }) {
  let link = null;          // the invite URL being shown
  let parts = null;         // { pin, invite } or null when malformed
  let result = null;        // last classification
  let replacementPin = null;
  let generation = 0;       // a newer open() or retry drops older answers
  let busy = false;
  let avatar = null;        // { kind: 'portrait', index } | { kind: 'upload', rgba }
  // The chosen picture. An upload's preview URL is let go when it is replaced,
  // cleared or the page is reset.
  function setAvatar(next) {
    const url = avatar?.picture?.url;
    if (url && url !== next?.picture?.url) URL.revokeObjectURL(url);
    avatar = next;
  }
  let uploadVersion = 0;

  for (const button of $('inv-pick').querySelectorAll('[data-portrait]'))
    button.querySelector('img').style.objectPosition = portraitPosition(Number(button.dataset.portrait));

  function pressed() {
    for (const button of $('inv-pick').querySelectorAll('.pk')) {
      const on = button.dataset.portrait != null
        ? avatar?.kind === 'portrait' && avatar.index === Number(button.dataset.portrait)
        : avatar?.kind === 'upload';
      button.setAttribute('aria-pressed', String(on));
      button.classList.toggle('on', on);
    }
  }
  $('inv-pick').addEventListener('click', (event) => {
    const button = event.target.closest('[data-portrait]');
    if (!button || busy) return;
    const index = Number(button.dataset.portrait);
    // Pressing the chosen portrait again goes back to the default.
    setAvatar(avatar?.kind === 'portrait' && avatar.index === index ? null : { kind: 'portrait', index });
    uploadVersion++;
    $('inv-upload').replaceChildren(icon('upload', 0, 's'));
    pressed();
  });
  $('inv-upload').addEventListener('click', () => {
    if (busy) return;
    if (avatar?.kind === 'upload') {
      setAvatar(null);
      $('inv-upload').replaceChildren(icon('upload', 0, 's'));
      pressed();
      return;
    }
    $('inv-file').click();
  });
  $('inv-file').addEventListener('change', async () => {
    const file = $('inv-file').files[0];
    $('inv-file').value = '';
    if (!file) return;
    const version = ++uploadVersion;
    try {
      const picture = await encodeAvatar(file);
      if (version !== uploadVersion) { if (picture?.url) URL.revokeObjectURL(picture.url); return; }
      setAvatar({ kind: 'upload', picture });
      if (picture.url) showImage($('inv-upload'), picture.url, picture.rgba, picture.animated);
      else paint($('inv-upload'), picture.rgba);
      pressed();
    } catch (e) {
      if (version === uploadVersion) say(e.message);
    }
  });

  function say(message) {
    $('inv-status').textContent = message;
  }
  function syncGo() {
    const name = cleanName($('inv-name').value);
    const valid = nameOk(name);
    $('inv-go').setAttribute('aria-disabled', String(!valid || busy));
    $('inv-go').classList.toggle('dis', !valid);
    $('inv-hint').hidden = !!name;
  }
  const invalidName = 'Use up to ' + NAME_MAX + ' characters, without line breaks.';
  $('inv-name').addEventListener('input', () => {
    const name = cleanName($('inv-name').value);
    say(name && !nameOk(name) ? invalidName : '');
    syncGo();
  });

  function render(view) {
    const card = $('inv-card');
    card.dataset.state = view.state;
    card.setAttribute('aria-busy', String(view.state === 'loading'));
    const mark = $('inv-mark');
    if (view.mark) mark.textContent = view.mark;
    else mark.replaceChildren(icon('server', 0, 'l'));
    $('inv-by').hidden = !view.by;
    $('inv-by-text').replaceChildren();
    if (view.inviter) {
      const name = document.createElement('b');
      name.textContent = view.inviter.name;
      $('inv-by-text').append(name, ' invited you to join');
    } else $('inv-by-text').textContent = view.by;
    const av = $('inv-by-avatar');
    av.replaceChildren();
    av.hidden = !view.inviter;
    av.className = 'by-av avatar';
    if (view.inviter?.avatar) paint(av, view.inviter.avatar);
    else if (view.inviter) {
      const img = document.createElement('img');
      img.alt = '';
      img.src = '/client/portraits.svg';
      img.className = 'default-portrait';
      img.style.objectPosition = portraitPosition(view.inviter.portrait ?? 0);
      av.append(img);
    }
    $('inv-title').textContent = view.title;
    const stats = $('inv-stats');
    stats.replaceChildren(...view.stats.map((s) => {
      const li = document.createElement('li');
      li.dataset.tone = s.tone;
      const dot = document.createElement('i');
      dot.setAttribute('aria-hidden', 'true');
      li.append(dot, s.text);
      return li;
    }));
    stats.hidden = !view.stats.length;
    $('inv-form').hidden = !view.form;
    $('inv-name-help').textContent = view.help;
    $('inv-go').textContent = view.button;
    $('inv-saved').textContent = view.saved;
    $('inv-signin').textContent = view.signIn;
    $('inv-recover').hidden = !view.notice || view.trust.mark !== 'ok';
    $('inv-account').textContent = view.signIn;
    const box = $('inv-state');
    box.hidden = !view.notice;
    if (view.notice) {
      box.dataset.tone = view.notice.tone;
      $('inv-state-title').replaceChildren(icon(view.notice.icon, 0, 's'), view.notice.title);
      $('inv-state-body').textContent = view.notice.body;
      $('inv-retry').hidden = !view.notice.retry;
    }
    const vf = $('inv-vf');
    vf.hidden = !view.trust.mark;
    vf.dataset.mark = view.trust.mark || '';
    const glyph = { ok: 'check', bad: 'shield', pending: 'refresh' }[view.trust.mark];
    vf.replaceChildren(...(glyph ? [icon(glyph, 0, 's')] : []), view.trust.text);
    $('inv-host').textContent = view.trust.host;
    $('inv-host').hidden = !view.trust.host;
    $('inv-terms').textContent = view.trust.terms;
    $('inv-terms').hidden = !view.trust.terms;
    syncGo();
  }

  const host = () => location.host;
  function draw() {
    render(inviteView(result, { host: host(), pin: parts?.pin ?? null }));
  }

  function focusState() {
    const target = result.state === 'valid' ? 'inv-name'
      : result.state === 'loading' ? 'inv-title'
      : result.state === 'unreachable' ? 'inv-retry' : 'inv-state-title';
    $(target).focus({ preventScroll: true });
  }

  async function check() {
    const mine = ++generation;
    busy = false;
    $('inv-name').readOnly = false;
    if (!parts) {
      result = { state: 'unknown' };
      draw();
      focusState();
      $('inv-live').textContent = 'Invite not recognised.';
      return;
    }
    const previous = result?.preview;
    result = { state: 'loading' };
    draw();
    focusState();
    const checking = parts;
    let answer = await previewInvite(checking);
    if (['expired', 'exhausted', 'revoked'].includes(answer.state) && await hasPendingJoin(checking).catch(() => false))
      answer = { state: 'valid', resumed: true };
    if (mine !== generation) return;
    // A link may expire during join. Retain only details already displayed
    // for this exact link. First visits can have a host address alone.
    if (previous && ['expired', 'exhausted', 'revoked'].includes(answer.state)) {
      answer.preview = { ...answer.preview, serverName: previous.serverName, inviter: previous.inviter };
    }
    result = answer;
    draw();
    const view = inviteView(result, { host: host(), pin: parts.pin });
    $('inv-live').textContent = view.notice ? view.notice.title + '. ' + view.notice.body : 'Invite checked. ' + view.trust.text + '.';
    focusState();
  }

  $('inv-retry').addEventListener('click', () => check());
  $('inv-replace').addEventListener('click', replace);
  for (const id of ['inv-signin', 'inv-account']) $(id).addEventListener('click', (event) => {
    event.preventDefault();
    if (identity()) signIn();
  });
  function identity() {
    if (!parts || !['valid', 'expired', 'exhausted', 'revoked', 'unknown'].includes(result?.state)) return null;
    return { pin: parts.pin, name: result.preview?.serverName };
  }
  $('inv-form').addEventListener('submit', async (event) => {
    event.preventDefault();
    if (busy || result?.state !== 'valid') return;
    const name = cleanName($('inv-name').value);
    if (!name) {
      $('inv-name').focus();
      $('inv-live').textContent = 'Enter a name to join.';
      return;
    }
    if (!nameOk(name)) {
      say(invalidName);
      $('inv-name').focus();
      return;
    }
    busy = true;
    const mine = generation;
    const label = $('inv-go').textContent;
    $('inv-go').textContent = 'Joining…';
    $('inv-name').readOnly = true;
    say('');
    syncGo();
    try {
      const choice = avatar;
      await join({
        link, name, isCurrent: () => mine === generation,
        // An upload: the full-size image and its 32 × 32 RGBA (saveProfile).
        avatar: async () => choice?.kind === 'upload' ? choice.picture : choice?.kind === 'portrait' ? portraitRgba(choice.index) : null,
      });
    } catch (e) {
      if (mine !== generation) return;
      if (e.message === 'invite_unavailable') {
        // Used up, expired or revoked meanwhile: the preview says which.
        await check();
      } else if (e.message === 'server_identity_changed') {
        result = { state: 'mismatch' };
        draw();
        focusState();
      } else say(e.friendly || e.message);
    } finally {
      if (mine === generation) {
        busy = false;
        $('inv-name').readOnly = false;
        if ($('inv-go').textContent === 'Joining…') $('inv-go').textContent = label;
        syncGo();
      }
    }
  });

  return {
    get link() { return link; },
    get identity() { return identity(); },
    get open() { return !$('invite').hidden; },
    keyChanged() {
      result = { state: 'mismatch' };
      this.resume();
    },
    replaceLink() {
      replacementPin = parts?.pin;
      this.hide();
      link = parts = result = null;
    },
    // Show the page for one invite link and check it with the host.
    show(value) {
      try { parts = inviteParts(value); } catch { parts = null; }
      if (value !== link) {
        link = value;
        result = null;
        if (!replacementPin || parts?.pin !== replacementPin) {
          setAvatar(null);
          uploadVersion++;
          $('inv-upload').replaceChildren(icon('upload', 0, 's'));
          $('inv-name').value = '';
        }
        replacementPin = null;
        say('');
        pressed();
      }
      $('invite').hidden = false;
      shown();
      return check();
    },
    // Back to the page without asking the host again (from the sign-in form).
    resume() {
      $('invite').hidden = false;
      shown();
      if (!result || result.state === 'loading') return check();
      draw();
      focusState();
    },
    hide() {
      generation++;
      busy = false;
      $('inv-name').readOnly = false;
      $('invite').hidden = true;
    },
    forget() {
      this.hide();
      replacementPin = null;
      uploadVersion++;
      setAvatar(null);
      link = parts = result = null;
    },
  };
}
