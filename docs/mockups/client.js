// Local mockup state. Messages, drafts and selections last for this page visit.
(() => {
  const $ = (selector) => document.querySelector(selector);
  const all = (selector) => [...document.querySelectorAll(selector)];
  const channels = {
    general: {
      description: 'The hangout, between games.',
      posts: [
        { who: 'Rin', time: '19:42', text: 'Which way did you two go after the bridge?' },
        { who: 'Mara', time: '19:43', text: 'Up the ridge. Had to stop for this view.', image: 'images/ridge.webp', file: 'ridge.webp', alt: 'The view from the ridge in Mara’s game.' },
        { who: 'Jules', time: '19:44', text: 'I took the lower trail. I can see you from here.' },
      ],
    },
    screenshots: {
      description: 'Views worth keeping.',
      posts: [
        { who: 'Jules', time: '18:56', text: 'Does anyone have a shot of the lookout from below?' },
        { who: 'Mara', time: '19:02', text: 'I’ve got one from the other side. I’ll drop it here after we get back.' },
      ],
    },
    plans: {
      description: 'Make time for the next game.',
      posts: [
        { who: 'Rin', time: '18:12', text: 'Up for another run tomorrow?' },
        { who: 'Jamie', time: '18:16', text: 'I’m free after seven.' },
        { who: 'Jules', time: '18:20', text: 'Same here. Let’s meet at the bridge again.' },
      ],
    },
  };
  const shares = {
    Mara: { image: 'images/ridge.webp', alt: 'Mara’s view from the ridge.' },
    Jules: { image: 'images/approach.webp', alt: 'Jules’s view from the lower trail.' },
  };
  const drafts = new Map();
  const scrollPositions = new Map();
  const watching = new Set();
  let audible = null;
  let channel = 'general';
  let joined = false;
  let muted = false;

  const feed = $('#feed');
  const input = $('#message');
  const form = $('#compose-form');
  const voiceDialog = $('#join-dialog');
  const micMode = $('#mic-mode');
  const outputChoice = $('#output-choice');
  const echo = $('#echo');
  let voiceSettings = { mic: micMode.value, output: outputChoice.value, echo: echo.checked };

  function element(tag, className, text) {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text !== undefined) node.textContent = text;
    return node;
  }

  function buttonLabel(button, label, accessible = label) {
    const target = button.querySelector('[data-label]');
    if (target) target.textContent = label;
    else if (!button.childElementCount) button.textContent = label;
    button.setAttribute('aria-label', accessible);
    button.title = accessible;
  }

  function notice(text) {
    const status = $('#notice');
    if (status) status.textContent = text;
  }

  function postNode(post) {
    const article = element('article', 'post');
    const avatar = element('span', 'avatar', post.who[0]);
    avatar.dataset.person = post.who;
    avatar.setAttribute('aria-hidden', 'true');
    const main = element('div', 'post-main');
    const head = element('div', 'post-head');
    const time = element('time', 'post-time', post.time);
    time.dateTime = post.time;
    head.append(element('span', 'post-who', post.who), time);
    main.append(head, element('p', 'post-text', post.text));
    if (post.image) {
      const picture = element('img', 'post-image');
      picture.src = post.image;
      picture.alt = post.alt;
      main.append(picture, element('div', 'post-image-file', post.file));
    }
    article.append(avatar, main);
    return article;
  }

  function renderChannel() {
    const current = channels[channel];
    $('#channel-name').textContent = channel;
    const description = $('#channel-description');
    if (description) description.textContent = current.description;
    for (const button of all('[data-channel]')) {
      if (button.dataset.channel === channel) button.setAttribute('aria-current', 'page');
      else button.removeAttribute('aria-current');
    }
    feed.replaceChildren(...current.posts.map(postNode));
    feed.scrollTop = scrollPositions.get(channel) ?? 0;
    input.value = drafts.get(channel) ?? '';
    input.placeholder = 'Message #' + channel;
    input.setAttribute('aria-label', input.placeholder);
    $('#send').disabled = !input.value.trim();
  }

  for (const button of all('[data-channel]')) {
    button.addEventListener('click', () => {
      const next = button.dataset.channel;
      if (!Object.hasOwn(channels, next)) return;
      if (next !== channel) {
        drafts.set(channel, input.value);
        scrollPositions.set(channel, feed.scrollTop);
        channel = next;
        renderChannel();
      }
      if (document.body.dataset.navOpen === 'true') setDrawer('nav', false);
    });
  }

  input.addEventListener('input', () => { $('#send').disabled = !input.value.trim(); });
  input.addEventListener('keydown', (event) => {
    if (event.key === 'Enter' && !event.shiftKey && !event.isComposing && event.keyCode !== 229) {
      event.preventDefault();
      if (input.value.trim()) form.requestSubmit();
    }
  });
  form.addEventListener('submit', (event) => {
    event.preventDefault();
    const text = input.value.trim();
    if (!text) return;
    const now = new Date();
    const time = String(now.getHours()).padStart(2, '0') + ':' + String(now.getMinutes()).padStart(2, '0');
    const post = { who: 'Jamie', time, text };
    channels[channel].posts.push(post);
    feed.append(postNode(post));
    input.value = '';
    drafts.delete(channel);
    $('#send').disabled = true;
    feed.scrollTop = feed.scrollHeight;
    input.focus();
  });

  function renderPreviews() {
    for (const button of all('[data-watch]')) {
      const name = button.dataset.watch;
      const selected = watching.has(name);
      button.setAttribute('aria-pressed', String(selected));
      buttonLabel(button, selected ? 'Stop watching' : 'Watch stream', (selected ? 'Stop watching ' : 'Watch ') + name + '’s stream');
    }
    $('#watch-panel').hidden = !watching.size;
    const tiles = [];
    for (const name of watching) {
      const tile = element('article', 'watch-tile');
      tile.dataset.person = name;
      const image = element('img', 'watch-image');
      image.src = shares[name].image;
      image.alt = shares[name].alt;
      const caption = element('div', 'watch-caption');
      const audio = element('button', 'watch-audio');
      audio.type = 'button';
      audio.dataset.audio = name;
      caption.append(element('span', 'watch-name', name), audio);
      tile.append(image, caption);
      tiles.push(tile);
    }
    $('#watch-tiles').replaceChildren(...tiles);
    renderAudio();
  }

  function renderAudio() {
    for (const button of all('.watch-audio')) {
      const selected = audible === button.dataset.audio;
      button.setAttribute('aria-pressed', String(selected));
      buttonLabel(button, selected ? 'Game audio on' : 'Game audio off',
        (selected ? 'Mute ' : 'Listen to ') + button.dataset.audio + '’s game audio');
    }
  }

  for (const button of all('[data-watch]')) {
    button.addEventListener('click', () => {
      const name = button.dataset.watch;
      if (!Object.hasOwn(shares, name)) return;
      if (watching.has(name)) {
        watching.delete(name);
        if (audible === name) audible = null;
      } else {
        if (!watching.size) audible = name;
        watching.add(name);
      }
      renderPreviews();
      if (document.body.dataset.peopleOpen === 'true') setDrawer('people', false);
      notice(watching.has(name) ? 'Watching ' + name : 'Stopped watching ' + name);
    });
  }
  $('#watch-tiles').addEventListener('click', (event) => {
    const button = event.target.closest('button[data-audio]');
    if (!button || !watching.has(button.dataset.audio)) return;
    audible = audible === button.dataset.audio ? null : button.dataset.audio;
    renderAudio();
    notice(audible ? 'Listening to ' + audible + '’s game' : 'Game audio off');
  });
  $('#back-chat').addEventListener('click', () => {
    watching.clear();
    audible = null;
    renderPreviews();
    input.focus();
  });

  function renderVoice() {
    $('#join-voice').hidden = joined;
    $('#voice-bar').hidden = !joined;
    $('#mute').setAttribute('aria-pressed', String(muted));
    buttonLabel($('#mute'), muted ? 'Unmute mic' : 'Mute mic', muted ? 'Unmute microphone' : 'Mute microphone');
    const count = joined ? 3 : 2;
    $('.room-count').textContent = count + ' in voice';
    $('#room-link small').textContent = count;
    const membership = $('#navigation .nav-person[data-current-member]');
    if (joined && !membership) {
      const row = element('div', 'nav-person');
      row.dataset.currentMember = 'true';
      row.append(element('i', 'presence-dot'), document.createTextNode('Jamie'));
      $('#navigation .identity').before(row);
    } else if (!joined) {
      membership?.remove();
    }
  }
  $('#join-voice').addEventListener('click', () => {
    micMode.value = voiceSettings.mic;
    outputChoice.value = voiceSettings.output;
    echo.checked = voiceSettings.echo;
    if (!voiceDialog.open) voiceDialog.showModal();
  });
  outputChoice.addEventListener('change', () => { echo.checked = outputChoice.value === 'speakers'; });
  $('#join-cancel').addEventListener('click', (event) => {
    event.preventDefault();
    voiceDialog.close();
  });
  $('#join-confirm').addEventListener('click', (event) => {
    event.preventDefault();
    voiceSettings = { mic: micMode.value, output: outputChoice.value, echo: echo.checked };
    joined = true;
    muted = false;
    voiceDialog.close();
    renderVoice();
    $('#mute').focus();
    notice('Joined voice');
  });
  $('#mute').addEventListener('click', () => {
    if (!joined) return;
    muted = !muted;
    renderVoice();
    notice(muted ? 'Microphone muted' : 'Microphone unmuted');
  });
  $('#leave').addEventListener('click', () => {
    joined = muted = false;
    renderVoice();
    $('#join-voice').focus();
    notice('Left voice');
  });

  function setDrawer(name, open, focus = true) {
    const other = name === 'nav' ? 'people' : 'nav';
    const toggle = $('#' + name + '-toggle');
    document.body.dataset[name + 'Open'] = String(open);
    toggle.setAttribute('aria-expanded', String(open));
    if (open) {
      document.body.dataset[other + 'Open'] = 'false';
      $('#' + other + '-toggle').setAttribute('aria-expanded', 'false');
    }
    if (focus) (open ? $('#' + name + '-close') : toggle).focus();
  }
  for (const name of ['nav', 'people']) {
    $('#' + name + '-toggle').addEventListener('click', () => {
      setDrawer(name, document.body.dataset[name + 'Open'] !== 'true');
    });
    $('#' + name + '-close').addEventListener('click', () => setDrawer(name, false));
    setDrawer(name, false, false);
  }
  $('#room-link').addEventListener('click', () => {
    if ($('#people-toggle').getClientRects().length) setDrawer('people', true, false);
    (joined ? $('#mute') : $('#join-voice')).focus();
  });
  document.addEventListener('keydown', (event) => {
    if (event.key !== 'Escape' || voiceDialog.open || document.getElementById('theme-editor').open) return;
    for (const name of ['nav', 'people']) {
      if (document.body.dataset[name + 'Open'] === 'true') setDrawer(name, false);
    }
  });

  renderChannel();
  renderPreviews();
  renderVoice();
})();
