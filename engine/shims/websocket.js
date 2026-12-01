(function () {
  var ts = window.__ts;
  var OWS = window.WebSocket;
  if (!ts || !OWS || ts.wsHooked) return;
  ts.wsHooked = true;
  var emit = function (e) { if (ts.ev.length < 2000) ts.ev.push(e); };
  var enc = function (d) {
    if (typeof d === 'string') return { s: d };
    try {
      var u = d instanceof ArrayBuffer ? new Uint8Array(d) : ArrayBuffer.isView(d) ? new Uint8Array(d.buffer, d.byteOffset, d.byteLength) : null;
      if (u) { var b = ''; for (var i = 0; i < u.length; i++) b += String.fromCharCode(u[i]); return { b: btoa(b) }; }
    } catch (e) {}
    return { s: String(d) };
  };
  var dec = function (d, binaryType) {
    if (d.s !== undefined) return d.s;
    var bin = atob(d.b), u = new Uint8Array(bin.length);
    for (var i = 0; i < bin.length; i++) u[i] = bin.charCodeAt(i);
    return binaryType === 'arraybuffer' ? u.buffer : new Blob([u]);
  };
  var seq = 0;
  ts.ws = {};
  ts.wsRouting = false;
  var watch = function (id, url, real) {
    var send = real.send;
    real.send = function (d) { emit({ t: 'wsSent', id: id, d: enc(d) }); return send.call(real, d); };
    real.addEventListener('message', function (e) {
      if (typeof e.data === 'string' || e.data instanceof ArrayBuffer) emit({ t: 'wsRecv', id: id, d: enc(e.data) });
      else if (e.data && e.data.arrayBuffer) e.data.arrayBuffer().then(function (b) { emit({ t: 'wsRecv', id: id, d: enc(b) }); });
    });
    real.addEventListener('close', function (e) { emit({ t: 'wsClose', id: id, code: e.code, reason: e.reason }); });
    real.addEventListener('error', function () { emit({ t: 'wsError', id: id }); });
  };
  function Fake(url, protocols) {
    var t = new EventTarget();
    t.url = url; t.protocol = ''; t.extensions = ''; t.bufferedAmount = 0; t.binaryType = 'blob'; t.readyState = 0;
    t.CONNECTING = 0; t.OPEN = 1; t.CLOSING = 2; t.CLOSED = 3;
    ['open', 'message', 'close', 'error'].forEach(function (n) {
      var h = null;
      Object.defineProperty(t, 'on' + n, {
        get: function () { return h; },
        set: function (f) { if (h) t.removeEventListener(n, h); h = f; if (f) t.addEventListener(n, f); }
      });
    });
    return t;
  }
  function W(url, protocols) {
    if (!(this instanceof W)) throw new TypeError("Failed to construct 'WebSocket': Please use the 'new' operator");
    var abs = new URL(url, location.href).href.replace(/^http/, 'ws');
    var id = ++seq;
    if (!ts.wsRouting) {
      var real = protocols === undefined ? new OWS(url) : new OWS(url, protocols);
      emit({ t: 'ws', id: id, url: abs });
      watch(id, abs, real);
      return real;
    }
    var fake = Fake(abs, protocols);
    fake.send = function (d) {
      if (fake.readyState !== 1) throw new DOMException('WebSocket is not open', 'InvalidStateError');
      emit({ t: 'wsPageSend', id: id, d: enc(d) });
    };
    fake.close = function (code, reason) {
      if (fake.readyState >= 2) return;
      fake.readyState = 2;
      emit({ t: 'wsPageClose', id: id, code: code, reason: reason });
    };
    ts.ws[id] = { fake: fake, server: null, url: abs, protocols: protocols };
    emit({ t: 'wsRouted', id: id, url: abs });
    return fake;
  }
  W.prototype = OWS.prototype;
  W.CONNECTING = 0; W.OPEN = 1; W.CLOSING = 2; W.CLOSED = 3;
  Object.defineProperty(W, Symbol.hasInstance, { value: function (o) { return o instanceof OWS || !!(o && o.CONNECTING === 0 && o.send && o.readyState !== undefined && o instanceof EventTarget); } });
  window.WebSocket = W;
  ts.wsOpen = function (id) {
    var s = ts.ws[id]; if (!s || s.fake.readyState !== 0) return;
    s.fake.readyState = 1; s.fake.dispatchEvent(new Event('open'));
  };
  ts.wsDeliver = function (id, d) {
    var s = ts.ws[id]; if (!s || s.fake.readyState !== 1) return;
    s.fake.dispatchEvent(new MessageEvent('message', { data: dec(d, s.fake.binaryType) }));
  };
  ts.wsCloseFake = function (id, code, reason) {
    var s = ts.ws[id]; if (!s || s.fake.readyState === 3) return;
    s.fake.readyState = 3; s.fake.dispatchEvent(new CloseEvent('close', { code: code || 1000, reason: reason || '', wasClean: true }));
  };
  ts.wsConnect = function (id) {
    var s = ts.ws[id]; if (!s || s.server) return;
    var real = s.protocols === undefined ? new OWS(s.url) : new OWS(s.url, s.protocols);
    real.binaryType = 'arraybuffer';
    s.server = real;
    s.queue = [];
    real.addEventListener('open', function () { emit({ t: 'wsServerOpen', id: id }); var q = s.queue; s.queue = null; q.forEach(function (d) { real.send(dec(d, 'arraybuffer')); }); });
    real.addEventListener('message', function (e) { emit({ t: 'wsServerMsg', id: id, d: enc(e.data) }); });
    real.addEventListener('close', function (e) { emit({ t: 'wsServerClose', id: id, code: e.code, reason: e.reason }); });
    real.addEventListener('error', function () { emit({ t: 'wsServerError', id: id }); });
  };
  ts.wsServerSend = function (id, d) {
    var s = ts.ws[id]; if (!s || !s.server) return;
    if (s.queue) s.queue.push(d); else s.server.send(dec(d, 'arraybuffer'));
  };
  ts.wsServerClose = function (id, code, reason) {
    var s = ts.ws[id]; if (s && s.server) s.server.close(code, reason);
  };
})();
