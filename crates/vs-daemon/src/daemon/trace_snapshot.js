// The document as the trace viewer replays it (Playwright's frame
// snapshot): nested [tag, attributes, ...children] arrays and text
// strings, with form state, scroll offsets, open shadow roots and the
// rules of <style> sheets.
(function () {
  var visit = function (n) {
    if (n.nodeType === 3) return n.nodeValue;
    if (n.nodeType !== 1) return null;
    var tag = n.tagName;
    if (tag === 'SCRIPT' || tag === 'NOSCRIPT') return null;
    var attrs = {};
    for (var i = 0; i < n.attributes.length; i++) attrs[n.attributes[i].name] = n.attributes[i].value;
    if (tag === 'INPUT' || tag === 'TEXTAREA') attrs['__playwright_value_'] = n.value;
    if (tag === 'INPUT' && (n.type === 'checkbox' || n.type === 'radio') && n.checked) attrs['__playwright_checked_'] = 'true';
    if (tag === 'OPTION' && n.selected) attrs['__playwright_selected_'] = 'true';
    if (n.scrollTop) attrs['__playwright_scroll_top_'] = String(n.scrollTop);
    if (n.scrollLeft) attrs['__playwright_scroll_left_'] = String(n.scrollLeft);
    var kids = [];
    if (n.shadowRoot) {
      var sr = ['template', { __playwright_shadow_root_: '' }];
      for (var j = 0; j < n.shadowRoot.childNodes.length; j++) {
        var s = visit(n.shadowRoot.childNodes[j]);
        if (s !== null) sr.push(s);
      }
      kids.push(sr);
    }
    if (tag === 'STYLE' && n.sheet) {
      try {
        return [tag, attrs, Array.prototype.map.call(n.sheet.cssRules, function (r) { return r.cssText; }).join('\n')];
      } catch (e) {}
    }
    for (var k = 0; k < n.childNodes.length; k++) {
      var v = visit(n.childNodes[k]);
      if (v !== null) kids.push(v);
    }
    return [tag, attrs].concat(kids);
  };
  return JSON.stringify({
    html: visit(document.documentElement),
    doctype: document.doctype ? document.doctype.name : '',
    viewport: { width: innerWidth, height: innerHeight },
    url: location.href
  });
})
