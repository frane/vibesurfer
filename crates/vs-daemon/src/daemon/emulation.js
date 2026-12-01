// Context emulation in the page (vs_emulate): user agent, locale, time
// zone, touch, geolocation and permissions, and the online state. The
// daemon runs `(<this>)(<config>)` at the start of every document of
// the session, once per vs_emulate call, so later calls see earlier
// ones' config: each call merges its fields into self.__vsEmu and
// installs a hook the first time a field needs one. Hooks read the
// merged config, so the last call's values win. The user agent,
// locale, time zone and touch are set before the session has pages
// and never change after.
(function (cfg) {
  var E = self.__vsEmu;
  if (!E) {
    E = {};
    Object.defineProperty(self, '__vsEmu', { value: E, configurable: true });
  }
  var on = E.__on || (E.__on = {});
  var wasOffline = E.offline;
  for (var k in cfg) E[k] = cfg[k];
  var nav = Object.getPrototypeOf(navigator);
  var define = function (obj, key, value) {
    Object.defineProperty(obj, key, { value: value, writable: true, configurable: true });
  };

  if (E.userAgent && !on.ua) {
    on.ua = 1;
    Object.defineProperty(nav, 'userAgent', { get: function () { return E.userAgent; }, configurable: true });
    Object.defineProperty(nav, 'appVersion', { get: function () { return E.userAgent.replace(/^Mozilla\//, ''); }, configurable: true });
  }

  // navigator.language(s), and the locale as the default of every Intl
  // constructor and toLocale*String / localeCompare.
  if (E.locale && !on.locale) {
    on.locale = 1;
    var L = E.locale;
    Object.defineProperty(nav, 'language', { get: function () { return L; }, configurable: true });
    Object.defineProperty(nav, 'languages', { get: function () { return [L]; }, configurable: true });
    var def = function (locales) { return locales === undefined || (Array.isArray(locales) && locales.length === 0) ? L : locales; };
    ['DateTimeFormat', 'NumberFormat', 'Collator', 'PluralRules', 'RelativeTimeFormat', 'ListFormat', 'DisplayNames', 'Segmenter'].forEach(function (name) {
      var C = Intl[name];
      if (!C) return;
      var W = function (locales, options) { return new.target ? new C(def(locales), options) : C(def(locales), options); };
      W.prototype = C.prototype;
      W.supportedLocalesOf = C.supportedLocalesOf;
      define(Intl, name, W);
    });
    var wrap = function (proto, key) {
      var f = proto[key];
      define(proto, key, function (locales, options) { return f.call(this, def(locales), options); });
    };
    ['toLocaleString', 'toLocaleDateString', 'toLocaleTimeString'].forEach(function (k) { wrap(Date.prototype, k); });
    wrap(Number.prototype, 'toLocaleString');
    if (typeof BigInt !== 'undefined') wrap(BigInt.prototype, 'toLocaleString');
    wrap(Array.prototype, 'toLocaleString');
    var lc = String.prototype.localeCompare;
    define(String.prototype, 'localeCompare', function (that, locales, options) { return lc.call(this, that, def(locales), options); });
  }

  // The page's local time in the zone: Date's local getters, setters,
  // constructor and string forms, getTimezoneOffset, and the default
  // zone of Intl.DateTimeFormat.
  if (E.timezoneId && !on.tz) {
    on.tz = 1;
    var Z = E.timezoneId;
    var OD = Date;
    var DP = OD.prototype;
    var fmt = new Intl.DateTimeFormat('en-US', { timeZone: Z, hourCycle: 'h23', year: 'numeric', month: 'numeric', day: 'numeric', hour: 'numeric', minute: 'numeric', second: 'numeric', era: 'short' });
    // Minutes the zone is ahead of UTC at instant t.
    var ahead = function (t) {
      if (!isFinite(t)) return 0;
      var p = {};
      fmt.formatToParts(new OD(t)).forEach(function (x) { p[x.type] = x.value; });
      var y = +p.year;
      if (p.era === 'BC' || p.era === 'B') y = 1 - y;
      var asUTC = OD.UTC(y, +p.month - 1, +p.day, +p.hour % 24, +p.minute, +p.second);
      return Math.round((asUTC - (t - (((t % 1000) + 1000) % 1000))) / 60000);
    };
    // The UTC instant for wall-clock fields in the zone.
    var fromLocal = function (y, mo, d, h, mi, s, ms) {
      var guess = OD.UTC(y, mo, d, h, mi, s, ms);
      var t = guess - ahead(guess) * 60000;
      return guess - ahead(t) * 60000;
    };
    var utc = {
      FullYear: DP.getUTCFullYear, Month: DP.getUTCMonth, Date: DP.getUTCDate, Day: DP.getUTCDay,
      Hours: DP.getUTCHours, Minutes: DP.getUTCMinutes, Seconds: DP.getUTCSeconds, Milliseconds: DP.getUTCMilliseconds,
    };
    var shifted = function (d) { return new OD(DP.getTime.call(d) + ahead(DP.getTime.call(d)) * 60000); };
    Object.keys(utc).forEach(function (k) {
      var g = utc[k];
      define(DP, 'get' + k, function () { var t = DP.getTime.call(this); return isNaN(t) ? NaN : g.call(shifted(this)); });
    });
    define(DP, 'getTimezoneOffset', function () { return -ahead(DP.getTime.call(this)); });
    var fields = function (d) { var s = shifted(d); return [utc.FullYear.call(s), utc.Month.call(s), utc.Date.call(s), utc.Hours.call(s), utc.Minutes.call(s), utc.Seconds.call(s), utc.Milliseconds.call(s)]; };
    var setter = function (idx, n) {
      return function () {
        var f = fields(this);
        for (var i = 0; i < n && i < arguments.length; i++) f[idx + i] = +arguments[i];
        return DP.setTime.call(this, fromLocal.apply(null, f));
      };
    };
    var sets = { FullYear: [0, 3], Month: [1, 2], Date: [2, 1], Hours: [3, 4], Minutes: [4, 3], Seconds: [5, 2], Milliseconds: [6, 1] };
    Object.keys(sets).forEach(function (k) { define(DP, 'set' + k, setter(sets[k][0], sets[k][1])); });
    var pad = function (n, w) { return String(n).padStart(w || 2, '0'); };
    var DAYS = ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat'];
    var MONTHS = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'];
    var zoneName = function (d) {
      try { return new Intl.DateTimeFormat('en-US', { timeZone: Z, timeZoneName: 'long' }).formatToParts(d).find(function (p) { return p.type === 'timeZoneName'; }).value; } catch (e) { return Z; }
    };
    var off = function (d) { var a = ahead(DP.getTime.call(d)); return 'GMT' + (a < 0 ? '-' : '+') + pad(Math.floor(Math.abs(a) / 60)) + pad(Math.abs(a) % 60); };
    var dateStr = function (d) { var f = fields(d); return DAYS[utc.Day.call(shifted(d))] + ' ' + MONTHS[f[1]] + ' ' + pad(f[2]) + ' ' + (f[0] < 0 ? '-' + pad(-f[0], 6) : pad(f[0], 4)); };
    var timeStr = function (d) { var f = fields(d); return pad(f[3]) + ':' + pad(f[4]) + ':' + pad(f[5]) + ' ' + off(d) + ' (' + zoneName(d) + ')'; };
    var valid = function (d) { return !isNaN(DP.getTime.call(d)); };
    define(DP, 'toString', function () { return valid(this) ? dateStr(this) + ' ' + timeStr(this) : 'Invalid Date'; });
    define(DP, 'toDateString', function () { return valid(this) ? dateStr(this) : 'Invalid Date'; });
    define(DP, 'toTimeString', function () { return valid(this) ? timeStr(this) : 'Invalid Date'; });
    ['toLocaleString', 'toLocaleDateString', 'toLocaleTimeString'].forEach(function (k) {
      var f = DP[k];
      define(DP, k, function (locales, options) { return f.call(this, locales, Object.assign({ timeZone: Z }, options)); });
    });
    // new Date(y, m, ...) and Date.parse of a string without a zone mean local time.
    var localString = function (s) { return typeof s === 'string' && !/(Z|[+-]\d\d:?\d\d|GMT|UTC)\s*$/i.test(s.trim()) && !/^\d{4}-\d{2}-\d{2}$/.test(s.trim()); };
    var sysOffset = function (t) { return OD.prototype.getTimezoneOffset.call(new OD(t)); };
    var reparse = function (s) {
      var t = OD.parse(s);
      if (isNaN(t) || !localString(s)) return t;
      // The engine read the string in the system zone; read the same wall clock in Z.
      var g = new OD(t - sysOffset(t) * 60000);
      return fromLocal(g.getUTCFullYear(), g.getUTCMonth(), g.getUTCDate(), g.getUTCHours(), g.getUTCMinutes(), g.getUTCSeconds(), g.getUTCMilliseconds());
    };
    var D = function () {
      var a = Array.prototype.slice.call(arguments);
      if (!new.target) return new D().toString();
      if (a.length === 0) return new OD();
      if (a.length === 1) return typeof a[0] === 'string' ? new OD(reparse(a[0])) : new OD(a[0] instanceof OD ? DP.getTime.call(a[0]) : a[0]);
      var n = a.map(Number);
      var y = n[0];
      return new OD(fromLocal(y >= 0 && y <= 99 ? 1900 + y : y, n[1], n.length > 2 ? n[2] : 1, n[3] || 0, n[4] || 0, n[5] || 0, n[6] || 0));
    };
    D.prototype = DP;
    D.now = OD.now;
    D.UTC = OD.UTC;
    D.parse = function (s) { return reparse(String(s)); };
    define(DP, 'constructor', D);
    self.Date = D;
    var DTF = Intl.DateTimeFormat;
    var TW = function (locales, options) {
      var o = Object.assign({}, options);
      if (o.timeZone === undefined) o.timeZone = Z;
      return new.target ? new DTF(locales, o) : DTF(locales, o);
    };
    TW.prototype = DTF.prototype;
    TW.supportedLocalesOf = DTF.supportedLocalesOf;
    define(Intl, 'DateTimeFormat', TW);
  }

  // Touch as Playwright's WebKit has it: touch handlers on window and
  // the coarse pointer media features; maxTouchPoints stays 0.
  if (E.hasTouch && !on.touch) {
    on.touch = 1;
    if (!('ontouchstart' in window)) window.ontouchstart = null;
    var mm = window.matchMedia.bind(window);
    window.matchMedia = function (q) {
      return mm(String(q)
        .replace(/\(\s*(any-)?pointer\s*:\s*coarse\s*\)/g, '(min-width: 0px)')
        .replace(/\(\s*(any-)?pointer\s*:\s*fine\s*\)/g, '(max-width: -1px)')
        .replace(/\(\s*(any-)?hover\s*:\s*none\s*\)/g, '(min-width: 0px)')
        .replace(/\(\s*(any-)?hover\s*:\s*hover\s*\)/g, '(max-width: -1px)'));
    };
  }

  // navigator.geolocation answers with E.geolocation while the
  // geolocation permission is granted; navigator.permissions reports E.permissions.
  if ((E.geolocation !== undefined || E.permissions !== undefined) && !on.geo) {
    on.geo = 1;
    var granted = function (name) { return (E.permissions || []).indexOf(name) >= 0; };
    var position = function () {
      var g = E.geolocation;
      return {
        coords: { latitude: g.latitude, longitude: g.longitude, accuracy: g.accuracy || 0, altitude: null, altitudeAccuracy: null, heading: null, speed: null, toJSON: function () { return this; } },
        timestamp: Date.now(),
        toJSON: function () { return this; },
      };
    };
    var fail = function (cb, code, message) {
      if (cb) setTimeout(function () { cb({ code: code, message: message, PERMISSION_DENIED: 1, POSITION_UNAVAILABLE: 2, TIMEOUT: 3 }); }, 0);
    };
    var answer = function (ok, err) {
      if (!granted('geolocation')) return fail(err, 1, 'User denied Geolocation');
      if (!E.geolocation) return fail(err, 2, 'Position unavailable');
      setTimeout(function () { ok(position()); }, 0);
    };
    var nextWatch = 1;
    var geo = {
      getCurrentPosition: function (ok, err) { answer(ok, err); },
      watchPosition: function (ok, err) { answer(ok, err); return nextWatch++; },
      clearWatch: function () {},
    };
    if (navigator.geolocation) Object.defineProperty(nav, 'geolocation', { get: function () { return geo; }, configurable: true });
    if (navigator.permissions && navigator.permissions.query) {
      var q = navigator.permissions.query.bind(navigator.permissions);
      navigator.permissions.query = function (desc) {
        var name = desc && desc.name;
        if (!name) return q(desc);
        return Promise.resolve({ name: name, state: granted(name) ? 'granted' : 'prompt', onchange: null, addEventListener: function () {}, removeEventListener: function () {}, dispatchEvent: function () { return true; } });
      };
    }
  }

  // navigator.onLine follows the offline setting, with online/offline events on a change.
  if (E.offline !== undefined) {
    if (!on.online) {
      on.online = 1;
      Object.defineProperty(nav, 'onLine', { get: function () { return !E.offline; }, configurable: true });
    }
    if (wasOffline !== undefined && wasOffline !== E.offline) window.dispatchEvent(new Event(E.offline ? 'offline' : 'online'));
  }
})
