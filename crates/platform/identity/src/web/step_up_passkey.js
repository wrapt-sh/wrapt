// The passkey button of the server-rendered step-up pages (OS6g-3, OS6g-4, ADR-0120 section 3):
// beside the password form, beside the other ways of the sign-in list (data-mode="list"), or alone
// on the page of a person whose only way is a passkey (data-mode="only"; no mode means the
// password page).
// Static source: no request data is ever substituted into it. The CSRF token and the return path
// come from the button's data- attributes. The conversions mirror
// apps/web/src/shell/account/passkeys/webauthn.ts.
(function () {
  var button = document.getElementById('passkey');
  var note = document.getElementById('passkey-error');
  if (!button || !note) return;
  var mode = button.getAttribute('data-mode') || 'password';
  // No WebAuthn in this browser: beside other ways they are all there is; on the passkey-only
  // page there is nothing else, so say so instead of leaving it empty.
  if (!window.PublicKeyCredential || !navigator.credentials) {
    button.remove();
    if (mode === 'only') {
      note.hidden = false;
      note.textContent =
        'This browser cannot use a passkey. Open Wrapt in a browser that supports passkeys, or ask an administrator for help.';
    }
    return;
  }
  var ALPHABET = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_';

  function toBase64url(source) {
    var bytes = source instanceof ArrayBuffer
      ? new Uint8Array(source)
      : new Uint8Array(source.buffer, source.byteOffset, source.byteLength);
    var out = '';
    for (var i = 0; i < bytes.length; i += 3) {
      var a = bytes[i] || 0;
      var b = bytes[i + 1] || 0;
      var c = bytes[i + 2] || 0;
      var triple = (a << 16) | (b << 8) | c;
      out += ALPHABET.charAt((triple >> 18) & 63) + ALPHABET.charAt((triple >> 12) & 63);
      if (i + 1 < bytes.length) out += ALPHABET.charAt((triple >> 6) & 63);
      if (i + 2 < bytes.length) out += ALPHABET.charAt(triple & 63);
    }
    return out;
  }

  function fromBase64url(text) {
    var clean = String(text).replace(/=+$/, '').replace(/\+/g, '-').replace(/\//g, '_');
    var buffer = new ArrayBuffer(Math.floor((clean.length * 6) / 8));
    var bytes = new Uint8Array(buffer);
    var acc = 0;
    var bits = 0;
    var at = 0;
    for (var i = 0; i < clean.length; i += 1) {
      var value = ALPHABET.indexOf(clean.charAt(i));
      if (value < 0) throw new Error('not base64url');
      acc = (acc << 6) | value;
      bits += 6;
      if (bits >= 8) {
        bits -= 8;
        bytes[at] = (acc >> bits) & 255;
        at += 1;
        acc &= (1 << bits) - 1;
      }
    }
    return buffer;
  }

  function descriptor(item) {
    var out = { type: item.type, id: fromBase64url(item.id) };
    if (item.transports) out.transports = item.transports;
    return out;
  }

  function requestOptions(json) {
    var pk = json.publicKey;
    var out = { challenge: fromBase64url(pk.challenge) };
    if (pk.timeout != null) out.timeout = pk.timeout;
    if (pk.rpId) out.rpId = pk.rpId;
    if (pk.allowCredentials) out.allowCredentials = pk.allowCredentials.map(descriptor);
    if (pk.userVerification) out.userVerification = pk.userVerification;
    if (pk.extensions) out.extensions = pk.extensions;
    return { publicKey: out };
  }

  function assertion(credential) {
    var r = credential.response;
    var response = {
      clientDataJSON: toBase64url(r.clientDataJSON),
      authenticatorData: toBase64url(r.authenticatorData),
      signature: toBase64url(r.signature)
    };
    if (r.userHandle) response.userHandle = toBase64url(r.userHandle);
    return {
      id: credential.id,
      rawId: toBase64url(credential.rawId),
      type: credential.type,
      response: response,
      clientExtensionResults: credential.getClientExtensionResults
        ? credential.getClientExtensionResults()
        : {}
    };
  }

  function post(url, body) {
    return fetch(url, {
      method: 'POST',
      credentials: 'same-origin',
      headers: {
        'content-type': 'application/json',
        'x-csrf-token': button.getAttribute('data-csrf') || ''
      },
      body: JSON.stringify(body)
    }).then(function (response) {
      if (!response.ok) throw new Error('refused');
      return response.json();
    });
  }

  // Only a path on this site: a single leading slash, never `//host` or an absolute URL.
  function safePath(value) {
    return typeof value === 'string' && value.charAt(0) === '/' && value.charAt(1) !== '/';
  }

  function failed() {
    note.hidden = false;
    note.textContent =
      mode === 'only'
        ? 'That passkey did not work. Try again.'
        : mode === 'list'
          ? 'That passkey did not work. Try again or use another way on this page.'
          : 'That passkey did not work. Try again or use the password above.';
    button.disabled = false;
  }

  button.addEventListener('click', function () {
    button.disabled = true;
    note.hidden = true;
    var challengeId;
    post('/auth/passkey/step-up/start', {})
      .then(function (start) {
        challengeId = start.challenge_id;
        return navigator.credentials.get(requestOptions(start.options));
      })
      .then(function (credential) {
        if (!credential) throw new Error('no credential');
        return post('/auth/passkey/step-up/finish', {
          challenge_id: challengeId,
          credential: assertion(credential),
          return: button.getAttribute('data-return') || '/'
        });
      })
      .then(function (answer) {
        if (!answer || !safePath(answer.redirect)) throw new Error('bad redirect');
        location.assign(answer.redirect);
      })
      .catch(failed);
  });
})();
