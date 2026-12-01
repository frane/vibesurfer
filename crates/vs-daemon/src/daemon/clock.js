// Playwright's Clock in the page (vs_clock): fake Date, timers, animation
// frames and performance.now, driven by the client. Runs as
// `(<this>)(<op>)`. Moved from testsurfer's src/clock.ts.
(function (op) {
  var w = self;
  if (!w.__tsClock) {
    var real = {
      Date: w.Date, setTimeout: w.setTimeout.bind(w), clearTimeout: w.clearTimeout.bind(w),
      setInterval: w.setInterval.bind(w), clearInterval: w.clearInterval.bind(w),
      raf: w.requestAnimationFrame && w.requestAnimationFrame.bind(w), caf: w.cancelAnimationFrame && w.cancelAnimationFrame.bind(w),
      ric: w.requestIdleCallback && w.requestIdleCallback.bind(w), cic: w.cancelIdleCallback && w.cancelIdleCallback.bind(w),
      perf: performance.now.bind(performance)
    };
    var st = { installed: false, fixed: null, now: real.Date.now(), paused: false, last: real.perf(), timers: new Map(), seq: 1, wake: null, origin: real.Date.now() - real.perf() };
    var current = function () {
      if (st.installed && !st.paused) { var r = real.perf(); st.now += r - st.last; st.last = r; }
      return st.installed ? st.now : real.Date.now();
    };
    var dateNow = function () { return st.fixed !== null ? st.fixed : current(); };
    var D = function (a, b, c, d, e, f, g) {
      var n = arguments.length;
      if (!(this instanceof D)) return new real.Date(dateNow()).toString();
      return n === 0 ? new real.Date(dateNow()) : n === 1 ? new real.Date(a) : new real.Date(a, b, c === undefined ? 1 : c, d || 0, e || 0, f || 0, g || 0);
    };
    D.prototype = real.Date.prototype;
    D.now = dateNow;
    D.parse = real.Date.parse;
    D.UTC = real.Date.UTC;
    var fireDue = function (until, once) {
      var fired = new Set();
      for (;;) {
        var next = null;
        st.timers.forEach(function (t) { if (t.at <= until && !(once && fired.has(t.id)) && (!next || t.at < next.at || (t.at === next.at && t.id < next.id))) next = t; });
        if (!next) break;
        fired.add(next.id);
        st.now = Math.max(st.now, next.at);
        if (next.every !== null) next.at += Math.max(1, next.every); else st.timers.delete(next.id);
        try { next.fn.apply(w, next.args); } catch (e) { real.setTimeout(function () { throw e; }, 0); }
      }
      st.now = Math.max(st.now, until);
    };
    var arm = function () {
      if (st.wake !== null) real.clearTimeout(st.wake);
      st.wake = null;
      if (!st.installed || st.paused) return;
      var soonest = Infinity;
      st.timers.forEach(function (t) { soonest = Math.min(soonest, t.at); });
      if (soonest === Infinity) return;
      st.wake = real.setTimeout(function () { st.wake = null; fireDue(current(), false); arm(); }, Math.max(0, soonest - current()));
    };
    var add = function (fn, delay, args, every) {
      if (typeof fn !== 'function') fn = new Function(String(fn));
      var id = st.seq++;
      var d = Math.max(0, Number(delay) || 0);
      st.timers.set(id, { id: id, at: current() + d, fn: fn, args: args, every: every ? d : null });
      arm();
      return id;
    };
    var clear = function (id) { st.timers.delete(id); arm(); };
    var install = function () {
      if (st.installed) return;
      st.installed = true;
      st.last = real.perf();
      w.Date = D;
      w.setTimeout = function (fn, d) { return add(fn, d, [].slice.call(arguments, 2), false); };
      w.setInterval = function (fn, d) { return add(fn, d, [].slice.call(arguments, 2), true); };
      w.clearTimeout = clear;
      w.clearInterval = clear;
      if (real.raf) w.requestAnimationFrame = function (fn) { return add(function () { fn(current() - st.origin); }, 16, [], false); };
      if (real.caf) w.cancelAnimationFrame = clear;
      if (real.ric) w.requestIdleCallback = function (fn) { return add(function () { fn({ didTimeout: false, timeRemaining: function () { return 50; } }); }, 1, [], false); };
      if (real.cic) w.cancelIdleCallback = clear;
      performance.now = function () { return current() - st.origin; };
    };
    w.__tsClock = function (o) {
      if (o.kind === 'fixed') { st.fixed = o.time; if (!st.installed) w.Date = D; return; }
      if (o.kind === 'install') { st.now = o.time === undefined ? real.Date.now() : o.time; install(); }
      if (o.kind === 'system') { current(); st.now = o.time; if (!st.installed) { st.fixed = o.time; w.Date = D; } }
      if (o.kind === 'fastForward') { current(); fireDue(st.now + o.ms, true); }
      if (o.kind === 'runFor') { current(); fireDue(st.now + o.ms, false); }
      if (o.kind === 'pauseAt') { current(); if (o.time > st.now) fireDue(o.time, false); st.now = o.time; st.paused = true; }
      if (o.kind === 'resume') { st.paused = false; st.last = real.perf(); }
      if (o.kind === 'paused') { st.now = o.time; st.paused = o.paused; st.last = real.perf(); }
      arm();
    };
  }
  w.__tsClock(op);
})
