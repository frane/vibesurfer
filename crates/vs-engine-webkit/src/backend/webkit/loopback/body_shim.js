// Intercept pages: request bodies with a blob in them leave as bytes.
// A loopback page's requests go through a scheme handler, which WebKit
// gives no body when it holds a blob (a file in a form, a Blob or a
// FormData with a File posted by script).
//
// fetch and XHR: the body is read into an ArrayBuffer first, keeping
// the Content-Type (multipart boundary included) it would have sent.
// Form navigations: the form's multipart bytes go ahead to
// /__vs_form_body__ (the scheme handler keeps them for the form's POST
// that follows; the daemon proxy answers it unseen in other views),
// then the form submits as usual.
(() => {
  if (window.__vsBodyShim) return;
  Object.defineProperty(window, '__vsBodyShim', { value: true });
  const PATH = '/__vs_form_body__';
  const OF = window.fetch;
  const hasBlob = (b) =>
    b instanceof Blob ||
    (b instanceof FormData && Array.from(b.values()).some((v) => v instanceof Blob));
  const bytes = (b) => {
    const r = new Response(b);
    return r.arrayBuffer().then((buf) => [buf, r.headers.get('content-type')]);
  };

  window.fetch = function (input, init) {
    const body = init && init.body;
    if (hasBlob(body)) {
      return bytes(body).then(([buf, ct]) => {
        const h = new Headers(init.headers || (input instanceof Request ? input.headers : undefined));
        if (ct && !h.has('content-type')) h.set('content-type', ct);
        return OF.call(this, input, Object.assign({}, init, { body: buf, headers: h }));
      });
    }
    if (body == null && input instanceof Request && input.body) {
      return input
        .clone()
        .arrayBuffer()
        .then((buf) => OF.call(this, new Request(input, Object.assign({}, init, { body: buf }))));
    }
    return OF.apply(this, arguments);
  };

  const X = XMLHttpRequest.prototype;
  const xo = X.open;
  const xs = X.send;
  const xh = X.setRequestHeader;
  const xhr = new WeakMap();
  X.open = function (m, u, async) {
    xhr.set(this, { async: arguments.length < 3 || !!async, ct: false });
    return xo.apply(this, arguments);
  };
  X.setRequestHeader = function (k) {
    const s = xhr.get(this);
    if (s && String(k).toLowerCase() === 'content-type') s.ct = true;
    return xh.apply(this, arguments);
  };
  X.send = function (body) {
    const s = xhr.get(this);
    // A synchronous request cannot wait for the bytes.
    if (!s || !s.async || !hasBlob(body)) return xs.apply(this, arguments);
    bytes(body).then(
      ([buf, ct]) => {
        if (this.readyState !== 1) return;
        if (ct && !s.ct) xh.call(this, 'Content-Type', ct);
        xs.call(this, buf);
      },
      () => {
        if (this.readyState === 1) xs.call(this, body);
      },
    );
  };

  // Read form state through the prototype: a control named `action`
  // or `submit` shadows the form's own property.
  const F = HTMLFormElement.prototype;
  const get = (name) => Object.getOwnPropertyDescriptor(F, name).get;
  const fAction = get('action');
  const fMethod = get('method');
  const fEnctype = get('enctype');
  const fElements = get('elements');
  const fSubmit = F.submit;
  const over = (s, attr) => s && s.hasAttribute(attr);
  const action = (f, s) => (over(s, 'formaction') ? s.formAction : fAction.call(f));
  const needs = (f, s) =>
    (over(s, 'formmethod') ? s.formMethod : fMethod.call(f)) === 'post' &&
    (over(s, 'formenctype') ? s.formEnctype : fEnctype.call(f)) === 'multipart/form-data' &&
    /^https?:/i.test(action(f, s)) &&
    Array.from(fElements.call(f)).some((e) => e.type === 'file' && !e.disabled);

  const stash = (f, s) => {
    const url = action(f, s).split('#')[0];
    let fd;
    try {
      fd = new FormData(f, s || undefined);
    } catch (_) {
      fd = new FormData(f);
    }
    return bytes(fd)
      .then(([buf, ct]) =>
        OF.call(
          window,
          new URL(url).origin + PATH + '?u=' + encodeURIComponent(url) + '&t=' + encodeURIComponent(ct || ''),
          { method: 'POST', body: buf, mode: 'no-cors', credentials: 'omit', cache: 'no-store' },
        ),
      )
      .catch(() => {});
  };

  // submit() with the submitter's overrides and name/value applied
  // through the form, as a polyfilled requestSubmit would.
  const go = (f, s) => {
    const saved = [];
    const added = [];
    if (s) {
      for (const [a, b] of [
        ['formaction', 'action'],
        ['formmethod', 'method'],
        ['formenctype', 'enctype'],
        ['formtarget', 'target'],
      ]) {
        if (s.hasAttribute(a)) {
          saved.push([b, f.getAttribute(b)]);
          f.setAttribute(b, s.getAttribute(a));
        }
      }
      const pairs =
        s.type === 'image'
          ? s.name
            ? [[s.name + '.x', '0'], [s.name + '.y', '0']]
            : [['x', '0'], ['y', '0']]
          : s.name
            ? [[s.name, s.value]]
            : [];
      for (const [n, v] of pairs) {
        const i = document.createElement('input');
        i.type = 'hidden';
        i.name = n;
        i.value = v;
        f.appendChild(i);
        added.push(i);
      }
    }
    try {
      fSubmit.call(f);
    } finally {
      for (const [b, v] of saved) v === null ? f.removeAttribute(b) : f.setAttribute(b, v);
      for (const i of added) i.remove();
    }
  };

  F.submit = function () {
    if (!needs(this, null)) return fSubmit.call(this);
    stash(this, null).then(() => fSubmit.call(this));
  };
  // Bubbling on window: the page's own handlers have had their say.
  window.addEventListener('submit', (e) => {
    const f = e.target;
    const s = e.submitter || null;
    if (e.defaultPrevented || !(f instanceof HTMLFormElement) || !needs(f, s)) return;
    e.preventDefault();
    stash(f, s).then(() => go(f, s));
  });
})();
