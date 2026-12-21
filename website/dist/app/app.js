// Fonix phone remote. Same protocol as Stonic/services/remote-control.js: join the private
// Supabase Realtime channel `remote-<userId>` and exchange `rc` broadcasts with the PC.
// Auth: the website's own session. The Supabase URL + publishable key are public config,
// fetched at runtime from /api/config/public, so no key is written in this file.
(function () {
  'use strict';
  var SB = '', KEY = '';
  var $ = function (id) { return document.getElementById(id); };
  var ws, topic, ref = 1, hb, hello, tokenTimer, giveUp, connected = false, tok = null, uid = null;

  function show(id) { $('auth').classList.toggle('on', id === 'auth'); $('remote').classList.toggle('on', id === 'remote'); }
  function toast(m) { var t = $('toast'); t.textContent = m; t.classList.add('on'); setTimeout(function () { t.classList.remove('on'); }, 2200); }
  function err(m) { var e = $('err'); e.textContent = m || ''; e.hidden = !m; }

  function getConfig() {
    if (SB && KEY) return Promise.resolve({ SB: SB, KEY: KEY });
    return fetch('/api/config/public', { cache: 'no-store' }).then(function (r) { return r.json(); }).then(function (d) {
      var c = (d && d.config) || d || {};
      SB = String(c.supabaseUrl || '').trim().replace(/\/+$/, '');
      KEY = String(c.supabaseKey || '').trim();
      return { SB: SB, KEY: KEY };
    }).catch(function () { return { SB: SB, KEY: KEY }; });
  }

  function getToken() {
    return fetch('/api/auth/remote-token', { credentials: 'same-origin', cache: 'no-store' }).then(function (r) {
      if (!r.ok) return null; return r.json();
    }).catch(function () { return null; });
  }

  function send(o) {
    if (!ws || ws.readyState !== 1) return;
    ws.send(JSON.stringify({ topic: topic, event: 'broadcast', ref: String(++ref), payload: { type: 'broadcast', event: 'rc', payload: o } }));
  }

  function stop(msg) {
    clearInterval(hb); clearInterval(hello); clearInterval(tokenTimer); clearTimeout(giveUp);
    if (ws) { try { send({ t: 'bye' }); ws.close(); } catch (e) { /* closed */ } ws = null; }
    connected = false; $('connect').disabled = false; $('screen').hidden = true; $('hint').hidden = false;
    $('dot').classList.remove('ok'); $('state').textContent = 'Connecting';
    show('auth'); if (msg) err(msg);
  }

  function onPc(m) {
    if (m.t === 'ready' && !connected) {
      connected = true; clearInterval(hello); clearTimeout(giveUp);
      $('dot').classList.add('ok'); $('state').textContent = 'Connected'; $('hint').hidden = true;
      send({ t: 'watch', on: true });
    } else if (m.t === 'denied') stop('The PC denied this phone.');
    else if (m.t === 'frame') { var s = $('screen'); s.hidden = false; s.src = 'data:image/jpeg;base64,' + m.img; }
  }

  async function connect() {
    err(''); $('connect').disabled = true;
    const d = await getToken();
    if (!d || !d.access_token) { $('connect').disabled = false; location.href = '/login?next=%2Fapp'; return; }
    const c = await getConfig();
    if (!c.SB || !c.KEY) { $('connect').disabled = false; err('Remote is not configured on this server yet.'); return; }
    tok = d.access_token; uid = d.user_id;
    topic = 'realtime:remote-' + uid; ref = 1; show('remote');
    ws = new WebSocket(c.SB.replace('https', 'wss') + '/realtime/v1/websocket?apikey=' + c.KEY + '&vsn=1.0.0');
    ws.onopen = function () {
      ws.send(JSON.stringify({ topic: topic, event: 'phx_join', ref: '1', join_ref: '1',
        payload: { access_token: tok, config: { broadcast: { self: false, ack: false }, presence: { key: '' }, private: true } } }));
      hb = setInterval(function () { ws.send(JSON.stringify({ topic: 'phoenix', event: 'heartbeat', payload: {}, ref: String(++ref) })); }, 25000);
      var hi = function () { send({ t: 'hello', name: navigator.userAgent.slice(0, 60) }); };
      hi(); hello = setInterval(hi, 3000);
      // keep the channel authorised: push a fresh token before the old one expires
      tokenTimer = setInterval(function () {
        getToken().then(function (n) {
          if (n && n.access_token && ws && ws.readyState === 1) {
            ws.send(JSON.stringify({ topic: topic, event: 'access_token', payload: { access_token: n.access_token }, ref: String(++ref) }));
          }
        });
      }, 40 * 60000);
    };
    ws.onmessage = function (ev) {
      try {
        var f = JSON.parse(ev.data);
        if (f.event === 'phx_reply' && f.topic === topic && f.payload && f.payload.status === 'error') stop('Channel refused. Sign in with the same account as your PC.');
        else if (f.event === 'broadcast' && f.payload && f.payload.event === 'rc') onPc(f.payload.payload || {});
      } catch (e) { /* not ours */ }
    };
    ws.onclose = function () { if (ws) stop(connected ? 'Connection lost.' : ''); };
    giveUp = setTimeout(function () { if (!connected) stop('PC did not answer. Is Fonix running and signed in? Approve this phone on the PC.'); }, 60000);
  }

  function buildKeys() {
    var keys = [['Enter', 'enter'], ['Esc', 'escape'], ['Tab', 'tab'], ['Back', 'backspace'], ['\u2191', 'up'], ['\u2193', 'down'], ['\u2190', 'left'], ['\u2192', 'right'], ['Scroll \u2191', 'su'], ['Scroll \u2193', 'sd']];
    keys.forEach(function (k) {
      var b = document.createElement('button'); b.type = 'button'; b.textContent = k[0];
      b.onclick = function () { send(k[1] === 'su' ? { t: 'scroll', dy: 5 } : k[1] === 'sd' ? { t: 'scroll', dy: -5 } : { t: 'key', key: k[1] }); };
      $('keys').appendChild(b);
    });
    var img = $('screen'), last = 0, moved = false;
    var pos = function (e) { var r = img.getBoundingClientRect(); return { x: (e.clientX - r.left) / r.width, y: (e.clientY - r.top) / r.height }; };
    img.addEventListener('pointerdown', function () { moved = false; });
    img.addEventListener('pointermove', function (e) { if (e.buttons && Date.now() - last > 60) { last = Date.now(); moved = true; send(Object.assign({ t: 'move' }, pos(e))); } });
    img.addEventListener('pointerup', function (e) { if (!moved) send(Object.assign({ t: 'click' }, pos(e))); });
    img.addEventListener('contextmenu', function (e) { e.preventDefault(); send(Object.assign({ t: 'click', button: 'right' }, pos(e))); });
    $('typeform').addEventListener('submit', function (e) {
      e.preventDefault(); var v = $('text').value; if (!v || !connected) return;
      send({ t: 'type', text: v }); $('text').value = ''; toast('Typed on PC');
    });
  }

  $('connect').addEventListener('click', connect);
  $('bye').addEventListener('click', function () { stop(''); });
  buildKeys();

  // Show "Connect" when the website session exists, otherwise "Sign in".
  fetch('/api/auth/session', { credentials: 'same-origin' }).then(function (r) { return r.json(); }).then(function (d) {
    if (d && d.signedIn) {
      $('signin').hidden = true; $('connect').hidden = false;
      var w = $('who'); w.textContent = 'Signed in as ' + (d.user && d.user.email || 'your account'); w.hidden = false;
    }
  }).catch(function () {});

  if ('serviceWorker' in navigator) navigator.serviceWorker.register('/app/sw.js', { scope: '/app' }).catch(function () {});
})();
