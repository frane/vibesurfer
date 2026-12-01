(function () {
  var ts = window.__ts;
  if (!ts || ts.fcHooked) return;
  ts.fcHooked = true;
  // On from the start: a headless page has no dialog to show, and a
  // listener that attaches as the click happens must not miss it.
  ts.fc = true;
  ts.fcEls = {};
  var seq = 0;
  var emit = function (e) { if (ts.ev.length < 2000) ts.ev.push(e); };
  var isFile = function (el) { return el && el.tagName === 'INPUT' && String(el.type).toLowerCase() === 'file' && !el.disabled; };
  var report = function (el) { var id = ++seq; ts.fcEls[id] = el; emit({ t: 'filechooser', id: id, multiple: !!el.multiple }); };
  document.addEventListener('click', function (e) {
    if (!ts.fc) return;
    var el = e.target;
    if (el && el.tagName === 'LABEL' && el.control) el = el.control;
    if (!isFile(el)) return;
    e.preventDefault();
    report(el);
  }, true);
  var click = HTMLInputElement.prototype.click;
  HTMLInputElement.prototype.click = function () {
    if (ts.fc && isFile(this) && !this.isConnected) { report(this); return; }
    return click.apply(this, arguments);
  };
  if (HTMLInputElement.prototype.showPicker) {
    var show = HTMLInputElement.prototype.showPicker;
    HTMLInputElement.prototype.showPicker = function () {
      if (ts.fc && isFile(this)) { report(this); return; }
      return show.apply(this, arguments);
    };
  }
})();
