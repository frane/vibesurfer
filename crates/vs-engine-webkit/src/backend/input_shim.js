// Native input helpers, added at document start to every frame on every
// backend.
//
// HTML5 drag and drop. `vs drag` (or a press, moves and a release) is
// native pointer input, and the engine decides whether it starts a drag:
// it fires a trusted dragstart. A headless view cannot run the OS drag
// session that would follow, so the drag continues here, after the HTML
// drag-and-drop processing model: the trusted dragstart reaches the page
// with a DataTransfer the whole drag shares, the OS drag is cancelled,
// and each later trusted mouse move fires drag on the source, dragenter
// and dragleave as the element under the pointer changes, and dragover
// on it. The release drops on that element when its last dragover was
// cancelled, and fires dragleave there otherwise; dragend follows either
// way. The mouse events a drag replaces (moves, overs, the release and
// its click) do not reach the page, as in a browser.
//
// Counts. The engine reads how many trusted keyups and mouseups the
// document has seen, to return as soon as its input has landed.
(function () {
  if (window.__vsInput) return;
  var S = { keys: 0, ups: 0, id: Math.random().toString(36).slice(2), drag: null };
  try {
    Object.defineProperty(window, '__vsInput', { value: S });
  } catch (e) {
    return;
  }
  var P = window.DataTransfer && DataTransfer.prototype;
  var on = function (type, f) {
    window.addEventListener(type, f, true);
  };
  var stop = function (e) {
    e.stopImmediatePropagation();
    if (e.cancelable) e.preventDefault();
  };
  // The trusted left press a drag starts from, and a trusted dragstart
  // whose dispatch to the page has not finished.
  var down = null;
  var pending = null;
  var swallowClick = false;

  var EFFECTS = ['none', 'copy', 'copyLink', 'copyMove', 'link', 'linkMove', 'move', 'all', 'uninitialized'];

  // One DataTransfer for the drag, with the store modes of the spec:
  // read/write in dragstart, protected (types only) while dragging,
  // read-only in drop. A constructed DataTransfer ignores dropEffect and
  // effectAllowed outside a real drag, so those live here.
  function transfer() {
    var dt = new DataTransfer();
    var mode = 'rw';
    var drop = 'none';
    var allowed = 'uninitialized';
    var def = function (k, d) {
      d.configurable = true;
      Object.defineProperty(dt, k, d);
    };
    def('dropEffect', {
      get: function () { return drop; },
      set: function (v) { if (['none', 'copy', 'link', 'move'].indexOf(v) >= 0) drop = v; },
    });
    def('effectAllowed', {
      get: function () { return allowed; },
      set: function (v) { if (mode === 'rw' && EFFECTS.indexOf(v) >= 0) allowed = v; },
    });
    def('getData', { value: function (t) { return mode === 'protected' ? '' : P.getData.call(dt, t); } });
    def('setData', { value: function (t, v) { if (mode === 'rw') P.setData.call(dt, t, v); } });
    def('clearData', {
      value: function (t) {
        if (mode !== 'rw') return;
        if (arguments.length) P.clearData.call(dt, t);
        else P.clearData.call(dt);
      },
    });
    return { dt: dt, mode: function (m) { mode = m; } };
  }

  // The dropEffect a dragenter or dragover starts with, from effectAllowed.
  function initial(allowed, src) {
    switch (allowed) {
      case 'none': return 'none';
      case 'copy': case 'copyLink': case 'copyMove': case 'all': return 'copy';
      case 'link': case 'linkMove': return 'link';
      case 'move': return 'move';
      default: return src && src.closest && src.closest('a[href]') ? 'link' : 'copy';
    }
  }

  // The operation a cancelled dragover chose, if effectAllowed permits it.
  function permitted(allowed, op) {
    if (op === 'none') return 'none';
    if (allowed === 'uninitialized' || allowed === 'all') return op;
    return allowed.toLowerCase().indexOf(op) >= 0 ? op : 'none';
  }

  function fire(target, type, at, dt, related) {
    var init = {
      bubbles: true,
      cancelable: type !== 'dragleave' && type !== 'dragend',
      composed: true,
      view: window,
      clientX: at.clientX, clientY: at.clientY,
      screenX: at.screenX || 0, screenY: at.screenY || 0,
      ctrlKey: !!at.ctrlKey, shiftKey: !!at.shiftKey, altKey: !!at.altKey, metaKey: !!at.metaKey,
      button: 0,
      buttons: type === 'drop' || type === 'dragend' ? 0 : 1,
      relatedTarget: related || null,
      dataTransfer: dt,
    };
    var ev;
    try {
      ev = new DragEvent(type, init);
    } catch (_) {
      ev = new MouseEvent(type, init);
    }
    if (ev.dataTransfer !== dt) {
      try { Object.defineProperty(ev, 'dataTransfer', { value: dt }); } catch (_) {}
    }
    target.dispatchEvent(ev);
    return ev;
  }

  function begin(src, t) {
    t.mode('protected');
    S.drag = { src: src, t: t, cur: null, op: 'none', done: false };
    // Pointer events end where a drag begins.
    try {
      src.dispatchEvent(new PointerEvent('pointercancel', {
        bubbles: true, pointerId: 1, pointerType: 'mouse', isPrimary: true,
      }));
    } catch (_) {}
  }

  // A trusted dragstart has been dispatched to the page by now: start the
  // drag unless the page cancelled it.
  function settle() {
    if (!pending) return;
    var p = pending;
    pending = null;
    if (!p.cancelled()) begin(p.src, p.t);
  }

  function step(e) {
    var d = S.drag;
    if (d.done) return;
    var dt = d.t.dt;
    if (fire(d.src, 'drag', e, dt).defaultPrevented) {
      end(e, false);
      return;
    }
    var under = document.elementFromPoint(e.clientX, e.clientY);
    if (under !== d.cur) {
      var prev = d.cur;
      d.cur = under;
      if (under) {
        dt.dropEffect = initial(dt.effectAllowed, d.src);
        fire(under, 'dragenter', e, dt, prev);
      }
      if (prev) fire(prev, 'dragleave', e, dt, under);
    }
    d.op = 'none';
    if (d.cur) {
      dt.dropEffect = initial(dt.effectAllowed, d.src);
      if (fire(d.cur, 'dragover', e, dt).defaultPrevented) {
        d.op = permitted(dt.effectAllowed, dt.dropEffect);
      }
    }
  }

  // Drop on the current target if its last dragover accepted, else leave
  // it; then dragend on the source.
  function end(e, release) {
    var d = S.drag;
    d.done = true;
    var dt = d.t.dt;
    var op = release ? d.op : 'none';
    if (d.cur && op !== 'none') {
      dt.dropEffect = op;
      d.t.mode('ro');
      fire(d.cur, 'drop', e, dt);
    } else {
      op = 'none';
      if (d.cur) fire(d.cur, 'dragleave', e, dt, null);
    }
    d.t.mode('protected');
    dt.dropEffect = op;
    fire(d.src, 'dragend', e, dt);
  }

  // An engine that fires no dragstart for a draggable element: start the
  // drag on the second move past the threshold (the engine would have
  // fired it on the first).
  function fallback(e) {
    if (!down || down.native || pending) return;
    if (Math.hypot(e.clientX - down.x, e.clientY - down.y) < 4) return;
    if (++down.over < 2) return;
    down.native = true;
    var src = down.target && down.target.closest ? down.target.closest('[draggable="true"]') : null;
    if (!src) return;
    var t = transfer();
    var at = {
      clientX: down.x, clientY: down.y,
      ctrlKey: e.ctrlKey, shiftKey: e.shiftKey, altKey: e.altKey, metaKey: e.metaKey,
    };
    if (!fire(src, 'dragstart', at, t.dt).defaultPrevented) begin(src, t);
  }

  on('keyup', function (e) {
    if (e.isTrusted) S.keys++;
  });

  on('mousedown', function (e) {
    if (!e.isTrusted || e.button !== 0) return;
    // A drag whose release went elsewhere ends with the next press.
    S.drag = null;
    pending = null;
    down = { x: e.clientX, y: e.clientY, target: e.target, over: 0, native: false };
  });

  on('dragstart', function (e) {
    if (!e.isTrusted) return;
    if (S.drag || pending) {
      stop(e);
      return;
    }
    if (down) down.native = true;
    var t = transfer();
    // Whatever the engine put on its own DataTransfer (a link's URL, a
    // selection's text) carries over.
    var native = e.dataTransfer;
    if (native) {
      for (var i = 0; i < native.types.length; i++) {
        var type = native.types[i];
        if (type === 'Files') continue;
        try { P.setData.call(t.dt, type, native.getData(type)); } catch (_) {}
      }
    }
    var cancelled = false;
    try {
      Object.defineProperty(e, 'dataTransfer', { value: t.dt });
      Object.defineProperty(e, 'defaultPrevented', { get: function () { return cancelled; } });
      Object.defineProperty(e, 'returnValue', {
        get: function () { return !cancelled; },
        set: function (v) { if (v === false) cancelled = true; },
      });
      Object.defineProperty(e, 'preventDefault', { value: function () { cancelled = true; } });
    } catch (_) {
      return;
    }
    // No OS drag session; the page still sees its own cancel, if any.
    Event.prototype.preventDefault.call(e);
    pending = { src: e.target, t: t, cancelled: function () { return cancelled; } };
    setTimeout(settle, 0);
  });

  on('mousemove', function (e) {
    if (!e.isTrusted) return;
    settle();
    if (!S.drag) fallback(e);
    if (!S.drag) return;
    stop(e);
    step(e);
  });

  on('mouseup', function (e) {
    if (!e.isTrusted) return;
    S.ups++;
    settle();
    if (e.button === 0) down = null;
    var d = S.drag;
    if (!d) return;
    S.drag = null;
    stop(e);
    if (!d.done) {
      S.drag = d;
      end(e, true);
      S.drag = null;
    }
    swallowClick = true;
    setTimeout(function () { swallowClick = false; }, 0);
  });

  ['pointermove', 'pointerover', 'pointerout', 'pointerenter', 'pointerleave', 'pointerup',
    'mouseover', 'mouseout', 'mouseenter', 'mouseleave'].forEach(function (type) {
    on(type, function (e) {
      if (!e.isTrusted) return;
      settle();
      if (S.drag) stop(e);
    });
  });

  on('click', function (e) {
    if (swallowClick && e.isTrusted) stop(e);
  });

  // A navigation the last input is about to start. A link's navigation
  // can begin well after the click returns on a loaded machine, so the
  // engine reads this to know a load is coming and waits for it. Set
  // after the page's own handlers (bubble phase, on window), so a
  // cancelled click or submit does not count.
  var expect = function () { S.nav = Date.now(); };
  window.addEventListener('click', function (e) {
    if (e.defaultPrevented || e.button !== 0 || e.ctrlKey || e.metaKey || e.shiftKey) return;
    var a = e.target && e.target.closest && e.target.closest('a[href]');
    if (!a || a.hasAttribute('download')) return;
    var t = (a.getAttribute('target') || '').toLowerCase();
    if (t && t !== '_self' && t !== '_top' && t !== '_parent') return;
    var u;
    try { u = new URL(a.href, location.href); } catch (err) { return; }
    if (u.protocol !== 'http:' && u.protocol !== 'https:' && u.protocol !== 'file:') return;
    if (u.hash && u.href.split('#')[0] === location.href.split('#')[0]) return;
    expect();
  }, false);
  window.addEventListener('submit', function (e) {
    if (!e.defaultPrevented) expect();
  }, false);
})();
