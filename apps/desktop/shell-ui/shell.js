// Wrapt desktop shell pages. Plain JS over window.__TAURI__ (withGlobalTauri). No network
// calls from here: every call is a Tauri command, and text is always set with textContent.
(() => {
  'use strict';

  const messages = {
    invalid_link: ['Invalid link', 'That link is not a valid Wrapt link, so nothing was opened.'],
    unknown_sign_in: [
      'Sign-in link not recognised',
      'That sign-in link was already used or is unknown. Start the sign-in again from Wrapt.',
    ],
    expired_sign_in: [
      'Sign-in took too long',
      'The sign-in was not finished in time. Start it again.',
    ],
    sign_in_failed: [
      'Sign-in was refused',
      'The server did not accept the sign-in. Start it again.',
    ],
    sign_in_incomplete: [
      'Sign-in did not finish',
      'The window did not receive its session. Start the sign-in again from the tray or the instance list.',
    ],
    keychain: [
      'Keychain unavailable',
      'The system keychain could not be used, so you will be asked to sign in again next time.',
    ],
    unreachable: [
      'Instance unreachable',
      'The instance could not be reached. Check your connection and try again.',
    ],
    bad_version_answer: [
      'Not a Wrapt instance',
      'The address did not answer like a supported Wrapt instance, so nothing was loaded.',
    ],
    no_window: [
      'Window closed',
      'The window for this sign-in is no longer open. Open the instance and sign in again.',
    ],
    open_failed: ['Could not open', 'The window could not be opened. Try again.'],
    sign_out_failed: [
      'Sign-out did not finish',
      'Could not finish signing out of this instance. Try again from the instance list.',
    ],
  };

  const versionText = /^[0-9A-Za-z.+-]{1,40}$/;

  const $ = (id) => document.getElementById(id);
  const invoke = (cmd, args) => {
    const t = window.__TAURI__;
    if (!t || !t.core) return Promise.reject(new Error('Tauri is not available'));
    return t.core.invoke(cmd, args);
  };
  const params = new URLSearchParams(location.search);
  const reason = (e) => (typeof e === 'string' ? e : 'Something went wrong.');

  function el(tag, cls, text) {
    const node = document.createElement(tag);
    if (cls) node.className = cls;
    if (text !== undefined) node.textContent = text;
    return node;
  }

  function showNotice(text) {
    const n = $('notice');
    if (!n) return;
    n.textContent = text;
    n.hidden = false;
  }

  // --- the picker (the design's dkPicker, its row menu and the confirmed removal) ---

  const NOTICES = { address_changed: 'Address changed. Sign in again there.' };
  const LOCAL_POLL_MS = 1000;

  // The tag of the local row, and the word the removal texts use for this computer.
  const TAGS = { mac: 'On this Mac', linux: 'On this computer', win: 'On this PC' };

  // The pill of the local server (`ready` is "Running").
  const serverState = (view) => (view && view.state === 'ready' ? 'running' : view && view.state);

  const SVG_NS = 'http://www.w3.org/2000/svg';
  function dotsIcon() {
    const svg = document.createElementNS(SVG_NS, 'svg');
    for (const [name, value] of [
      ['viewBox', '0 0 24 24'],
      ['width', '16'],
      ['height', '16'],
      ['fill', 'none'],
      ['stroke', 'currentColor'],
      ['stroke-width', '2'],
      ['stroke-linecap', 'round'],
      ['aria-hidden', 'true'],
    ]) {
      svg.setAttribute(name, value);
    }
    for (const x of [6, 12, 18]) {
      const dot = document.createElementNS(SVG_NS, 'circle');
      dot.setAttribute('cx', String(x));
      dot.setAttribute('cy', '12');
      dot.setAttribute('r', '1.2');
      svg.append(dot);
    }
    return svg;
  }

  // The one open row menu: `close` hides it; the document listeners below close it.
  let openMenu = null;
  const closeMenu = (refocus) => {
    if (!openMenu) return;
    const { trigger, menu } = openMenu;
    openMenu = null;
    menu.hidden = true;
    trigger.setAttribute('aria-expanded', 'false');
    if (refocus) trigger.focus();
  };

  function menuItem(label, run) {
    const item = el('button', '', label);
    item.type = 'button';
    item.setAttribute('role', 'menuitem');
    item.addEventListener('click', run);
    return item;
  }

  function wireMenu(trigger, menu) {
    const items = () => Array.from(menu.querySelectorAll('[role="menuitem"]'));
    trigger.addEventListener('click', () => {
      const wasOpen = openMenu && openMenu.menu === menu;
      closeMenu(false);
      if (wasOpen) return;
      menu.hidden = false;
      trigger.setAttribute('aria-expanded', 'true');
      openMenu = { trigger, menu };
      const first = items()[0];
      if (first) first.focus();
    });
    trigger.addEventListener('keydown', (event) => {
      if (event.key !== 'ArrowDown' || (openMenu && openMenu.menu === menu)) return;
      event.preventDefault();
      trigger.click();
    });
    menu.addEventListener('keydown', (event) => {
      const list = items();
      const at = list.indexOf(document.activeElement);
      let next = -1;
      if (event.key === 'ArrowDown') next = (at + 1) % list.length;
      else if (event.key === 'ArrowUp') next = (at - 1 + list.length) % list.length;
      else if (event.key === 'Home') next = 0;
      else if (event.key === 'End') next = list.length - 1;
      else if (event.key === 'Tab') {
        closeMenu(false);
        return;
      } else return;
      event.preventDefault();
      if (list[next]) list[next].focus();
    });
  }

  document.addEventListener('keydown', (event) => {
    if (event.key === 'Escape' && openMenu) {
      event.preventDefault();
      closeMenu(true);
    }
  });

  // The list is a screen of the one app window: the Wrapt loaded behind it comes back as it was
  // ("Back", Escape, or its own "Open"). `false` means it is gone: the list is read again.
  async function backToCurrent() {
    let shown = false;
    try {
      shown = await invoke('show_current');
    } catch (e) {
      showNotice(reason(e));
    }
    if (!shown) await renderList();
  }
  document.addEventListener('click', (event) => {
    if (openMenu && !openMenu.menu.parentElement.contains(event.target)) closeMenu(false);
  });

  // The local row's state (a pill and whether "Open" may be pressed), updated in place so an open
  // menu or dialog is never rebuilt under the person's hands.
  let localRow = null;
  let localKey = '';
  function showLocalState(view) {
    if (!localRow || !view) return;
    const state = serverState(view);
    const next = pill(state);
    localRow.pill.className = next.className;
    localRow.pill.replaceChildren(...Array.from(next.childNodes));
    localRow.open.disabled = state === 'starting';
    localKey = state;
  }

  // Asks one row's address whether Wrapt moved (the design's desktop-moved page). Read in the
  // background after the list is drawn; a failed or ordinary answer leaves the row as it is. The
  // address is never changed here without the person's click on the button this adds.
  function dateWords(text) {
    const date = new Date(text);
    if (!text || Number.isNaN(date.getTime())) return '';
    return date.toLocaleDateString('en-GB', { day: 'numeric', month: 'long', year: 'numeric' });
  }

  async function markMoved(item, who, open, word, drawn) {
    let moved = null;
    try {
      moved = await invoke('moved_instance', { id: item.id });
    } catch (_) {
      return;
    }
    if (!moved || drawn !== listDrawn || !open.isConnected) return;
    const note = el('div', 'small');
    note.style.marginTop = '4px';
    const target = el('span', 'dk-mono', moved.moved_to);
    const button = el('button', 'btn sm primary');
    button.type = 'button';
    if (moved.local) {
      const when = dateWords(moved.delete_at);
      note.append('Wrapt on ' + word + ' moved to ', target);
      note.append(when ? '. Its copy here is deleted on ' + when + '.' : '.');
      button.textContent = 'Open the new address';
    } else {
      note.append('Moved to ', target);
      button.textContent = 'Use the new address';
    }
    button.addEventListener('click', async () => {
      button.disabled = true;
      try {
        if (moved.local) {
          await invoke('join_instance', { input: moved.moved_to });
        } else {
          await invoke('repoint_instance', { id: item.id, address: moved.moved_to });
          showNotice(NOTICES.address_changed);
        }
      } catch (e) {
        showNotice(reason(e));
      }
      await renderList();
    });
    who.append(note);
    open.before(button);
  }

  let listDrawn = 0;

  async function renderList() {
    closeMenu(false);
    const list = $('list');
    let items = [];
    let view = null;
    try {
      items = await invoke('list_instances');
    } catch (e) {
      showNotice(reason(e));
    }
    if (items.some((item) => item.local)) {
      try {
        view = await invoke('local_server_state');
      } catch (_) {
        /* the pill shows "Stopped" until the next read */
      }
    }
    list.replaceChildren();
    const drawn = ++listDrawn;
    localRow = null;
    const current = items.find((item) => item.current);
    const back = $('back');
    back.hidden = !current;
    back.textContent = current ? '\u2190 Back to ' + current.name : '';
    $('empty').hidden = items.length > 0;
    list.hidden = items.length === 0;
    const word = view ? wordOf(view) : 'this computer';
    for (const item of items) {
      const row = el('li');
      const who = el('div', 'dk-who');
      who.append(el('b', '', item.name));
      if (item.local) who.append(' ', el('span', 'tag', TAGS[view && view.computer] || TAGS.linux));
      who.append(el('div', 'faint small dk-mono', item.origin));

      const state = item.local
        ? serverState(view) || 'stopped'
        : item.signed_in
          ? 'signed_in'
          : 'signed_out';
      const status = pill(state);
      const open = el('button', 'btn sm', 'Open');
      open.type = 'button';
      open.disabled = item.local && state === 'starting';
      open.addEventListener('click', () =>
        item.current
          ? backToCurrent()
          : invoke('open_instance', { id: item.id }).catch((e) => showNotice(reason(e))),
      );

      const wrap = el('span', 'dk-menuw');
      const trigger = el('button', 'btn ghost sm');
      trigger.type = 'button';
      trigger.setAttribute('aria-label', 'More actions');
      trigger.setAttribute('aria-haspopup', 'menu');
      trigger.setAttribute('aria-expanded', 'false');
      trigger.append(dotsIcon());
      const menu = el('div', 'dk-menu');
      menu.setAttribute('role', 'menu');
      menu.hidden = true;
      menu.append(
        menuItem('Change address', () => {
          location.assign('address.html?id=' + encodeURIComponent(item.id));
        }),
      );
      if (item.signed_in) {
        menu.append(
          menuItem('Sign out', async () => {
            closeMenu(true);
            try {
              await invoke('sign_out', { id: item.id });
            } catch (e) {
              showNotice(reason(e));
            }
            // The list says who is signed in; show it as it is now, success or not.
            await renderList();
          }),
        );
      } else {
        menu.append(
          menuItem('Sign in', () => {
            closeMenu(true);
            invoke('start_sign_in', { id: item.id }).catch((e) => showNotice(reason(e)));
          }),
        );
      }
      let armed = false;
      const remove = menuItem('Remove from list', async () => {
        if (!armed) {
          armed = true;
          remove.textContent = 'Really remove?';
          return;
        }
        closeMenu(false);
        try {
          await invoke('remove_instance', { id: item.id });
        } catch (e) {
          // The instance may have left the list although its cleanup failed (it is retried).
          showNotice(reason(e));
        }
        await renderList();
      });
      menu.append(remove);
      if (item.local) {
        menu.append(
          menuItem('Remove Wrapt on ' + word, () => {
            closeMenu(false);
            askRemoveLocal(view, trigger);
          }),
        );
      }
      wireMenu(trigger, menu);
      wrap.append(trigger, menu);
      row.append(who, status, open, wrap);
      list.append(row);
      if (item.local) {
        localRow = { pill: status, open };
        localKey = state;
      }
      markMoved(item, who, open, word, drawn);
    }
  }

  // "Remove Wrapt on this Mac": a confirmation first; only its button removes anything.
  function askRemoveLocal(view, returnTo) {
    const dialog = $('remove-local');
    const word = view ? wordOf(view) : 'this computer';
    const err = $('remove-local-err');
    const ok = $('remove-local-ok');
    $('remove-local-title').textContent = 'Remove Wrapt on ' + word + '?';
    $('remove-local-text').textContent =
      'Wrapt stops, and its data and files on ' + word + ' are deleted. This cannot be undone.';
    ok.textContent = 'Remove Wrapt on ' + word;
    dialog.dataset.word = word;
    ok.disabled = false;
    err.hidden = true;
    dialog.addEventListener('close', () => returnTo.isConnected && returnTo.focus(), {
      once: true,
    });
    dialog.showModal();
  }

  function initIndex() {
    const dialog = $('remove-local');
    $('back').addEventListener('click', backToCurrent);
    document.addEventListener('keydown', (event) => {
      if (event.key !== 'Escape' || event.defaultPrevented || openMenu || dialog.open) return;
      if ($('back').hidden) return;
      event.preventDefault();
      backToCurrent();
    });
    $('remove-local-cancel').addEventListener('click', () => dialog.close());
    $('remove-local-ok').addEventListener('click', async (event) => {
      const ok = event.currentTarget;
      const err = $('remove-local-err');
      ok.disabled = true;
      err.hidden = true;
      try {
        await invoke('remove_local_server', { confirmed: true });
      } catch (e) {
        err.textContent = reason(e);
        err.hidden = false;
        ok.disabled = false;
        return;
      }
      dialog.close();
      showNotice('Wrapt on ' + (dialog.dataset.word || 'this computer') + ' was removed.');
      await renderList();
    });

    const code = params.get('notice');
    if (code && Object.prototype.hasOwnProperty.call(NOTICES, code)) {
      showNotice(NOTICES[code]);
      try {
        history.replaceState(null, '', 'index.html');
      } catch (_) {
        /* the notice stays in the address, which is harmless */
      }
    }
    renderList();

    // While the picker is open: the local server's state, read every second; one read at a time.
    let busy = false;
    const timer = setInterval(async () => {
      if (busy || !localRow) return;
      busy = true;
      try {
        const view = await invoke('local_server_state');
        if (serverState(view) !== localKey) showLocalState(view);
      } catch (_) {
        /* the next read tries again */
      } finally {
        busy = false;
      }
    }, LOCAL_POLL_MS);
    window.addEventListener('pagehide', () => clearInterval(timer));
    // Back from the browser (a sign-in): the list says who is signed in now.
    window.addEventListener('focus', () => {
      if (!openMenu && !dialog.open) renderList();
    });
  }

  function initOffline() {
    const name = params.get('name');
    if (name) $('name').textContent = name.slice(0, 80);
  }

  function initError() {
    const code = params.get('code');
    if (code === 'update_required') {
      const required = params.get('required') || '';
      const current = params.get('current') || '';
      $('title').textContent = 'Update required';
      $('message').textContent =
        versionText.test(required) && versionText.test(current)
          ? 'This instance needs Wrapt Desktop ' +
            required +
            ' or newer (this is ' +
            current +
            '). Update the app to open it. Nothing was loaded.'
          : 'This instance needs a newer Wrapt Desktop. Update the app to open it. Nothing was loaded.';
      return;
    }
    const known = Object.prototype.hasOwnProperty.call(messages, code) ? messages[code] : null;
    if (known) {
      $('title').textContent = known[0];
      $('message').textContent = known[1];
    } else {
      $('message').textContent = 'Something unexpected happened. Nothing was loaded.';
    }
  }

  const WORDS = { mac: 'this Mac', linux: 'this computer', win: 'this PC' };
  const wordOf = (view) => WORDS[view.computer] || 'this computer';
  const capital = (text) => text.charAt(0).toUpperCase() + text.slice(1);

  const STATE_PILLS = {
    starting: ['idle', 'Starting'],
    running: ['run', 'Running'],
    stopped: ['done', 'Stopped'],
    failed: ['bad', 'Not running'],
    // The runner of this computer.
    preparing: ['idle', 'Preparing'],
    pair: ['idle', 'Waiting to be paired'],
    pending: ['idle', 'Waiting for confirmation'],
    paired: ['run', 'Online'],
    // The picker's rows of other instances.
    signed_in: ['run', 'Signed in'],
    signed_out: ['done', 'Signed out'],
  };

  function pill(state) {
    const spec = STATE_PILLS[state] || STATE_PILLS.stopped;
    const node = el('span', 'pill ' + spec[0]);
    node.append(el('span', 'dot'), document.createTextNode(spec[1]));
    return node;
  }

  // --- Change address (the design's dkAddress) ---

  function initAddress() {
    const form = $('form');
    const input = $('address');
    const err = $('address-err');
    const hint = $('address-hint');
    const submit = $('submit');
    const id = params.get('id') || '';
    let busy = false;

    const showError = (text) => {
      err.textContent = text;
      err.hidden = false;
      hint.hidden = true;
      input.setAttribute('aria-invalid', 'true');
      input.setAttribute('aria-describedby', 'address-err');
    };
    const clearError = () => {
      err.hidden = true;
      hint.hidden = false;
      input.removeAttribute('aria-invalid');
      input.removeAttribute('aria-describedby');
    };
    input.addEventListener('input', clearError);

    // The entry comes from the list by its id: nothing of the address bar is shown but the id,
    // and only to find the entry.
    invoke('list_instances')
      .then(async (items) => {
        const item = items.find((i) => i.id === id);
        if (!item) {
          form.hidden = true;
          $('gone').hidden = false;
          return;
        }
        $('title').textContent = 'Change the address of ' + item.name;
        if (item.local) {
          let view = null;
          try {
            view = await invoke('local_server_state');
          } catch (_) {
            /* the note says "this computer" */
          }
          const word = view ? wordOf(view) : 'this computer';
          $('local-note-text').textContent =
            'Wrapt on ' +
            word +
            ' keeps running in the background until you remove it or its copy expires. Its data stays on ' +
            word +
            '.';
          $('local-note').hidden = false;
        }
        submit.disabled = false;
        input.focus();
      })
      .catch((e) => showError(reason(e)));

    form.addEventListener('submit', async (event) => {
      event.preventDefault();
      if (busy || submit.disabled) return;
      busy = true;
      submit.disabled = true;
      clearError();
      try {
        await invoke('repoint_instance', { id, address: input.value });
        location.assign('index.html?notice=address_changed');
        return;
      } catch (e) {
        showError(reason(e));
      }
      busy = false;
      submit.disabled = false;
    });
  }

  // --- The runner page (the design's dkRunner) ---

  const RUNNER_POLL_MS = 5000;
  const RUNNER_STEP_POLL_MS = 1000;

  const RUNNER_NOTES = {
    unavailable:
      'Not available in this build. A runner needs the thread image that comes with a release of Wrapt.',
    not_ubuntu: 'A runner can be set up on Ubuntu 24.04 only.',
    no_pkexec:
      "Wrapt needs the system's administrator prompt (pkexec) to set up a runner. Install it, then try again.",
    windows: 'A runner cannot be set up on Windows yet.',
  };

  function runnerLead(view, w) {
    return view.computer === 'mac'
      ? 'Threads will run inside a Lima virtual machine on ' +
          w +
          '. Nothing runs directly on ' +
          w +
          '.'
      : 'Threads will run in Docker containers on ' + w + '. You will be asked for your password.';
  }

  // "Expires in 9 min", from the time the runner reported.
  function expiryText(iso) {
    const at = Date.parse(iso || '');
    if (Number.isNaN(at)) return '';
    const seconds = Math.round((at - Date.now()) / 1000);
    if (seconds <= 0) return 'The code has expired. A new one is made shortly.';
    return 'Expires in ' + Math.max(1, Math.ceil(seconds / 60)) + ' min';
  }

  function initRunner() {
    let view = null;
    let busy = false;
    let timer = 0;
    let showDone = false;
    let started = false;

    const status = $('status');
    const say = (text) => {
      status.textContent = text || '';
      status.hidden = !text;
    };
    const failure = (e) => say(reason(e));

    function setNote(text, cls) {
      const note = $('note');
      note.className = 'conn-note' + (cls ? ' ' + cls : '');
      $('note-text').textContent = text || '';
      note.hidden = !text;
    }

    const button = (label, cls, run) => {
      const node = el('button', 'btn' + (cls ? ' ' + cls : ''), label);
      node.type = 'button';
      node.addEventListener('click', run);
      return node;
    };

    // The foot: Back on the left, then the other buttons, then the primary one on the right.
    function setFoot(back, extra, primary) {
      const foot = $('foot');
      foot.replaceChildren();
      if (back) {
        const link = el('a', 'btn ghost', 'Back');
        link.href = 'setup/index.html';
        foot.append(link);
      }
      foot.append(el('span', 'spacer'));
      for (const node of extra || []) foot.append(node);
      if (primary) foot.append(primary);
    }

    function setBox(rows) {
      const box = $('box');
      const kv = $('kv');
      kv.replaceChildren();
      for (const [key, value] of rows || []) {
        kv.append(el('span', 'k', key), value);
      }
      box.hidden = !rows || rows.length === 0;
    }

    const mono = (text) => el('code', 'mono dk-mono', text);

    function setSteps(list, current, failedAt) {
      const steps = $('steps');
      steps.replaceChildren();
      list.forEach((text, i) => {
        const n = i + 1;
        const row = el('li', n > current ? 'dk-pend' : '');
        let mark;
        if (failedAt === n) {
          mark = el('span', 'ob-ic bad', '✗');
        } else if (n < current) {
          mark = el('span', 'ob-ic ok', '✓');
        } else if (n === current) {
          mark = el('span', 'dk-spin');
          mark.setAttribute('aria-hidden', 'true');
        } else {
          mark = el('span', 'ob-fr-dot');
        }
        row.append(mark, el('span', 'v', text));
        if (n === current && !failedAt) row.append(el('span', 'faint', 'In progress'));
        steps.append(row);
      });
      steps.hidden = false;
    }

    function setFaint(content) {
      const faint = $('faint');
      faint.replaceChildren();
      if (content) {
        faint.append(typeof content === 'string' ? document.createTextNode(content) : content);
      }
      faint.hidden = !content;
    }

    function setActions(nodes) {
      const actions = $('actions');
      actions.replaceChildren();
      for (const node of nodes || []) actions.append(node);
      actions.hidden = !nodes || nodes.length === 0;
    }

    async function call(command, args) {
      if (busy) return;
      busy = true;
      say('');
      try {
        await invoke(command, args);
      } catch (e) {
        failure(e);
      }
      busy = false;
    }

    const prepare = async () => {
      await call('runner_prepare');
      await read(false);
    };

    const stop = async () => {
      await call('runner_stop');
      await read(false);
    };

    async function copyCode(code, node, copyButton) {
      try {
        await navigator.clipboard.writeText(code);
        copyButton.textContent = 'Copied';
        setTimeout(() => {
          if (copyButton.isConnected) copyButton.textContent = 'Copy';
        }, 2000);
      } catch (_) {
        // Not allowed here: the code is selected so that it can be copied by hand.
        const range = document.createRange();
        range.selectNodeContents(node);
        const selection = window.getSelection();
        selection.removeAllRanges();
        selection.addRange(range);
        say('Select the code and copy it.');
      }
    }

    function askRemove(returnTo) {
      const dialog = $('remove-runner');
      $('remove-runner-err').hidden = true;
      $('remove-runner-ok').disabled = false;
      dialog.addEventListener('close', () => returnTo.isConnected && returnTo.focus(), {
        once: true,
      });
      dialog.showModal();
    }

    function render(v) {
      view = v;
      const w = WORDS[v.computer] || 'this computer';
      const W = capital(w);
      const mac = v.computer === 'mac';
      say('');
      setNote('', '');
      setSteps([], 0, 0);
      $('steps').hidden = true;
      setBox(null);
      setActions(null);
      setFaint('');
      $('lead').hidden = true;
      const title = (text, lead) => {
        $('title').textContent = text;
        $('lead').textContent = lead || '';
        $('lead').hidden = !lead;
      };
      if (showDone && v.state !== 'pair') showDone = false;
      const stopButton = button('Stop runner', 'ghost', stop);
      const removeButton = button('Remove runner', 'ghost dk-danger', (event) =>
        askRemove(event.currentTarget),
      );
      const refresh = button('Refresh', '', () => read(true));
      const own = (list) => (v.auto_refresh ? list : list.concat([refresh]));

      if (v.availability !== 'ready') {
        title('Use ' + w + ' as a runner', v.availability === 'no_lima' ? runnerLead(v, w) : '');
        if (v.availability === 'no_lima') {
          setNote(W + ' needs Lima to run threads in a virtual machine.', 'warn');
          setActions([
            button('Get Lima', 'primary', () => call('runner_open_lima')),
            button('Try again', '', () => read(false)),
          ]);
        } else {
          setNote(RUNNER_NOTES[v.availability] || RUNNER_NOTES.unavailable, '');
          if (v.availability === 'no_pkexec')
            setActions([button('Try again', '', () => read(false))]);
        }
        setFoot(true);
        return;
      }

      switch (v.state) {
        case 'preparing': {
          title('Use ' + w + ' as a runner', runnerLead(v, w));
          if (v.failed) {
            setSteps(v.steps, v.step, v.step);
            setNote(v.error || 'The runner could not be set up.', 'bad');
            setFaint(v.detail || '');
            setFoot(
              true,
              v.can_remove ? [removeButton] : [],
              button('Try again', 'primary', prepare),
            );
          } else {
            setSteps(v.steps, v.step, 0);
            setFaint('This takes a few minutes the first time.');
            setFoot(true);
          }
          return;
        }
        case 'pair': {
          if (showDone) {
            title('Use ' + w + ' as a runner', runnerLead(v, w));
            setSteps(v.steps, v.steps.length + 1, 0);
            setFaint('The runner is ready to be paired.');
            setFoot(
              true,
              [],
              button('Continue', 'primary', () => {
                showDone = false;
                render(view);
              }),
            );
            return;
          }
          title('Pair ' + w, runnerLead(v, w));
          const rows = [];
          const address = el('span');
          address.append(
            v.address
              ? mono(v.address)
              : document.createTextNode('Use ' + w + "'s address on your network"),
            document.createTextNode(' '),
            el('span', 'faint', 'Port ' + v.port),
          );
          rows.push(['Address', address]);
          const line = el('span', 'dk-codeline');
          if (v.code) {
            const code = el('span', 'dk-code', v.code);
            code.setAttribute('aria-label', 'Pairing code');
            const copy = button('Copy', 'sm', () => copyCode(v.code, code, copy));
            line.append(code, copy);
          } else {
            line.append(el('span', 'faint', 'Waiting for a pairing code'));
          }
          rows.push(['Pairing code', line]);
          if (v.fingerprint) rows.push(['Fingerprint', mono(v.fingerprint)]);
          setBox(rows);
          setNote(
            'In Wrapt, an admin opens Admin, Runners, Add a machine, and types this address and code. The code works once and expires in 10 minutes.',
            '',
          );
          setFaint(v.code ? expiryText(v.expires_at) : '');
          setFoot(false, own(v.can_stop ? [stopButton] : []));
          return;
        }
        case 'pending': {
          title(
            'Paired, waiting for confirmation',
            'An admin must confirm this fingerprint in Wrapt before any thread runs here.',
          );
          setBox(v.fingerprint ? [['Fingerprint', mono(v.fingerprint)]] : []);
          setFaint(pill('pending'));
          setFoot(false, own(v.can_stop ? [stopButton] : []));
          return;
        }
        case 'paired': {
          title('Runner on ' + w);
          const lead = $('lead');
          lead.replaceChildren(pill('paired'));
          lead.hidden = false;
          const rows = [];
          if (v.core_url) rows.push(['Paired with', mono(v.core_url)]);
          if (v.fingerprint) rows.push(['Fingerprint', mono(v.fingerprint)]);
          rows.push([
            'Runs',
            el(
              'span',
              '',
              mac
                ? 'Threads, in Docker inside a Lima virtual machine'
                : 'Threads, in Docker on ' + w,
            ),
          ]);
          setBox(rows);
          const buttons = [];
          if (v.can_stop) buttons.push(stopButton);
          if (v.can_remove) buttons.push(removeButton);
          setFoot(false, own(buttons));
          return;
        }
        case 'stopped': {
          title('Runner on ' + w);
          const lead = $('lead');
          lead.replaceChildren(pill('stopped'));
          lead.hidden = false;
          setFaint('Threads cannot run here while the runner is stopped.');
          setFoot(
            false,
            v.can_remove ? [removeButton] : [],
            button('Start runner', 'primary', prepare),
          );
          return;
        }
        case 'unknown': {
          title('Runner on ' + w);
          setFaint('Press Refresh to read its state.');
          setFoot(false, [], refresh);
          return;
        }
        case 'unreadable': {
          title('Runner on ' + w);
          setNote(v.error || "Cannot read the runner's state", 'bad');
          setFoot(false, v.can_remove ? [refresh, removeButton] : [refresh]);
          return;
        }
        default: {
          // `none`: nothing is set up yet.
          title('Use ' + w + ' as a runner', runnerLead(v, w));
          setFoot(true);
        }
      }
    }

    function schedule() {
      clearTimeout(timer);
      if (!view || view.availability !== 'ready') return;
      if (view.state === 'preparing' && !view.failed) {
        timer = setTimeout(() => read(false), RUNNER_STEP_POLL_MS);
      } else if (view.auto_refresh && view.state !== 'none') {
        timer = setTimeout(() => read(false), RUNNER_POLL_MS);
      }
    }

    async function read(refresh) {
      if (busy) return;
      busy = true;
      try {
        const next = await invoke('runner_state', { refresh });
        if (next.prepared) showDone = true;
        render(next);
        if (next.availability === 'ready' && next.state === 'none' && !started) {
          // First open with nothing set up: the three steps begin.
          started = true;
          busy = false;
          await prepare();
          return;
        }
      } catch (e) {
        failure(e);
      }
      busy = false;
      schedule();
    }

    window.addEventListener('pagehide', () => clearTimeout(timer));

    const dialog = $('remove-runner');
    $('remove-runner-cancel').addEventListener('click', () => dialog.close());
    $('remove-runner-ok').addEventListener('click', async (event) => {
      const ok = event.currentTarget;
      ok.disabled = true;
      try {
        await invoke('runner_remove', { confirmed: true });
        location.assign('setup/index.html');
      } catch (e) {
        const err = $('remove-runner-err');
        err.textContent = reason(e);
        err.hidden = false;
        ok.disabled = false;
      }
    });

    read(false);
  }

  const page = document.body.dataset.page;
  if (page === 'index') initIndex();
  else if (page === 'address') initAddress();
  else if (page === 'runner') initRunner();
  else if (page === 'offline') initOffline();
  else if (page === 'error') initError();
})();
