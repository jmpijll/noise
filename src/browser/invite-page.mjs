// The invite page (UX work package 11, mockup `invite`). Opening an invite
// link asks the host about it first (invites.mjs previewInvite, no use spent,
// no session), then shows who invited you and to which server, and either a
// name and Join or one of six states: expired, used up, revoked, unknown code,
// unreachable, or a server key that does not match the link (W241). Somebody
// already signed in here sees Join without a name. The join itself (redeem,
// connect, first arrival) belongs to app.mjs and is passed in as `join`; a
// signed-in visitor's `enter` comes through member().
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
  let avatar = null;        // { kind: 'portrait', index } | { kind: 'upload', picture }
  // The picture used when none is chosen. It is shown and saved on joining, so
  // what the card shows is what people see.
  let fallback = 0;
  let infoOpen = false;
  let signedIn = null;      // { pin, enter(room) }: a saved sign-in for this server
  let checking = Promise.resolve();
  const member = () => signedIn && signedIn.pin === parts?.pin ? signedIn.enter : null;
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

  function face() {
    const box = $('inv-face-picture');
    if (avatar?.kind === 'upload') {
      const { picture } = avatar;
      if (picture.url) showImage(box, picture.url, picture.rgba, picture.animated);
      else paint(box, picture.rgba);
      return;
    }
    const img = document.createElement('img');
    img.alt = '';
    img.src = '/client/portraits.svg';
    img.className = 'default-portrait';
    img.style.objectPosition = portraitPosition(avatar?.index ?? fallback);
    box.replaceChildren(img);
  }
  function unfold(open) {
    $('inv-pick').hidden = !open;
    $('inv-face').setAttribute('aria-expanded', String(open));
  }
  $('inv-face').addEventListener('click', () => {
    if (!busy) unfold($('inv-pick').hidden);
  });
  $('inv-pick').addEventListener('keydown', (event) => {
    if (event.key !== 'Escape') return;
    event.preventDefault();
    unfold(false);
    $('inv-face').focus();
  });
  // Back to the default picture and a folded row.
  function resetAvatar() {
    setAvatar(null);
    uploadVersion++;
    fallback = crypto.getRandomValues(new Uint8Array(1))[0] % 4;
    $('inv-upload').replaceChildren(icon('upload', 0, 's'));
    face();
    pressed();
    unfold(false);
  }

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
    face();
    pressed();
  });
  $('inv-upload').addEventListener('click', () => {
    if (busy) return;
    if (avatar?.kind === 'upload') {
      setAvatar(null);
      $('inv-upload').replaceChildren(icon('upload', 0, 's'));
      face();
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
      face();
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
    const valid = !!member() || nameOk(name);
    $('inv-go').setAttribute('aria-disabled', String(!valid || busy));
    $('inv-go').classList.toggle('dis', !valid);
    $('inv-hint').textContent = member() || name ? '' : 'Enter a name to join';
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
    // Without a server name the title already is the address.
    const named = view.title !== view.address;
    $('inv-head').classList.toggle('is-address', !named);
    $('inv-address').textContent = named ? view.address : '';
    $('inv-form').hidden = !view.form;
    $('inv-who').hidden = !!member();
    if (member()) unfold(false);
    $('inv-go').textContent = view.button;
    for (const id of ['inv-signin', 'inv-account']) $(id).setAttribute('aria-label', view.signIn);
    $('inv-recover').hidden = !view.notice || view.trust.mark !== 'ok';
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
    const glyph = { ok: 'check', bad: 'shield' }[view.trust.mark];
    vf.replaceChildren(...(glyph ? [icon(glyph, 0, 's')] : []), view.trust.text);
    $('inv-meta').textContent = view.trust.meta;
    $('inv-meta').hidden = !view.trust.meta;
    $('inv-terms').textContent = view.trust.terms;
    $('inv-terms').hidden = !view.trust.terms;
    fold(view.trust);
    syncGo();
  }

  // The key, version, expiry and uses wait behind the information button. A
  // changed key is never folded.
  function fold(trust) {
    const any = !!(trust.mark || trust.meta || trust.terms);
    const button = $('inv-info');
    button.hidden = !any || !trust.fold;
    const open = any && (!trust.fold || infoOpen);
    // Unasked for, the key follows the warning it explains.
    $(trust.fold ? 'inv-head' : 'inv-state').after($('inv-trust'));
    $('inv-trust').hidden = !open;
    button.setAttribute('aria-expanded', String(open));
    if (open) button.setAttribute('aria-describedby', 'inv-trust');
    else button.removeAttribute('aria-describedby');
  }
  $('inv-info').addEventListener('click', () => {
    infoOpen = $('inv-trust').hidden;
    fold(view().trust);
  });

  const view = () => inviteView(result, { host: location.host, pin: parts?.pin ?? null, member: !!member() });
  function draw() {
    render(view());
  }

  function focusState() {
    const shown = view().state;
    const target = shown === 'valid' ? member() ? 'inv-go' : 'inv-name'
      : shown === 'loading' ? 'inv-title'
      : shown === 'unreachable' ? 'inv-retry' : 'inv-state-title';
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
    // A proxy can put many guests in one preview bucket. This is still
    // the same read-only check, never a retry of the membership request. After
    // about 45 s the card says so and offers Try again.
    for (let delay = 2100, tries = 0; mine === generation && answer.reason === 'rate_limited' && tries < 5; tries++, delay = Math.min(delay * 2, 15000)) {
      if (delay === 2100) {
        $('inv-by-text').textContent = 'Waiting to check your invite…';
        $('inv-live').textContent = 'Waiting to check your invite. We’ll try again automatically.';
      }
      await new Promise(resolve => setTimeout(resolve, delay + Math.random() * 600));
      if (mine !== generation) return;
      answer = await previewInvite(checking);
    }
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
    announce();
    focusState();
  }
  function announce() {
    const shown = view();
    $('inv-live').textContent = shown.notice ? shown.notice.title + '. ' + shown.notice.body : 'Invite checked. ' + shown.trust.text + '.';
  }
  const recheck = () => (checking = check());

  $('inv-retry').addEventListener('click', recheck);
  $('inv-replace').addEventListener('click', replace);
  for (const id of ['inv-signin', 'inv-account']) $(id).addEventListener('click', (event) => {
    event.preventDefault();
    if (!identity()) return;
    // A dead link lets nobody in; a saved sign-in still does, without the
    // invite's room.
    if (!view().form && member()) return enterAsMember(null);
    signIn(busy || view().state !== 'valid' ? null : parts.room);
  });
  async function enterAsMember(room) {
    const enter = member();
    if (busy || !enter) return;
    busy = true;
    const mine = generation;
    const label = $('inv-go').textContent;
    $('inv-go').textContent = 'Joining…';
    say('');
    syncGo();
    try {
      await enter(room);
    } finally {
      if (mine === generation) {
        busy = false;
        if ($('inv-go').textContent === 'Joining…') $('inv-go').textContent = label;
        syncGo();
      }
    }
  }
  function identity() {
    if (!parts || !['valid', 'expired', 'exhausted', 'revoked', 'unknown'].includes(result?.state)) return null;
    return { pin: parts.pin, name: result.preview?.serverName };
  }
  $('inv-form').addEventListener('submit', async (event) => {
    event.preventDefault();
    if (busy || !result || view().state !== 'valid') return;
    if (member()) return enterAsMember(parts.room);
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
      const choice = avatar ?? { kind: 'portrait', index: fallback };
      await join({
        link, name, isCurrent: () => mine === generation,
        // An upload: the full-size image and its 32 × 32 RGBA (saveProfile).
        avatar: async () => choice.kind === 'upload' ? choice.picture : portraitRgba(choice.index),
      });
    } catch (e) {
      if (mine !== generation) return;
      if (e.message === 'invite_unavailable') {
        // Used up, expired or revoked meanwhile: the preview says which.
        await recheck();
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
    get pin() { return parts?.pin ?? null; },
    // The state the card ends on, once the host has answered.
    settled() { return checking.then(() => result?.state); },
    // This visitor is signed in here already: Join, without a name.
    member(pin, enter) {
      signedIn = { pin, enter };
      if (!result || result.state === 'loading') return;
      draw();
      announce();
      focusState();
    },
    // The saved sign-in no longer works.
    visitor() { signedIn = null; },
    say,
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
          resetAvatar();
          $('inv-name').value = '';
        }
        replacementPin = null;
        infoOpen = false;
        say('');
      }
      $('invite').hidden = false;
      shown();
      return recheck();
    },
    // Back to the page without asking the host again (from the sign-in form).
    resume() {
      $('invite').hidden = false;
      shown();
      if (!result || result.state === 'loading') return recheck();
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
      signedIn = null;
      resetAvatar();
      link = parts = result = null;
    },
  };
}
