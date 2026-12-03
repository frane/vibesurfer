// Run before a native drop (see drop_shim.rs). The next trusted drop's
// DataTransfer also lists and returns string items the OS pasteboard
// has no slot for (any MIME type, such as text/url), in `types`,
// `getData` and `items`, and the dropped files when the engine delivered
// none. While the drag is over the page, its dragenter and dragover see
// those types too (their data stays hidden, as for any drag). They stay
// on the drop's DataTransfer, so a handler that reads it after an await
// sees them too. The next vs drop replaces data a refused drop left
// pending. With `carrier`, the native drag carries an empty text/plain
// only so the engine starts it (the drop has no type the OS knows); the
// page does not see that type.
(() => {
  const pending = { extra: __EXTRA__, files: __FILES__, carrier: __CARRIER__ };
  if (!window.__vsDrop) {
    const P = DataTransfer.prototype;
    const getData = P.getData;
    const types = Object.getOwnPropertyDescriptor(P, 'types');
    const files = Object.getOwnPropertyDescriptor(P, 'files');
    const items = Object.getOwnPropertyDescriptor(P, 'items');
    // A Map, not a WeakMap: WebKit may collect an unreferenced
    // DataTransfer wrapper and hand out a new one on the next
    // `event.dataTransfer`, which a WeakMap entry would not survive.
    // Holding the wrapper keeps it the same object; the last few drops
    // are kept. `over` holds the DataTransfers of the drag's dragenter
    // and dragover events.
    const state = { pending: null, drops: new Map(), over: new Map() };
    const keep = (map, dt, v) => {
      map.set(dt, v);
      if (map.size > 8) map.delete(map.keys().next().value);
    };
    const toFileList = (specs) => {
      const dt = new DataTransfer();
      for (const f of specs) {
        const bytes = Uint8Array.from(atob(f.b64), (c) => c.charCodeAt(0));
        dt.items.add(new File([bytes], f.name, { type: f.type }));
      }
      return dt.files;
    };
    for (const t of ['dragenter', 'dragover']) {
      window.addEventListener(t, (e) => {
        if (e.isTrusted && state.pending && e.dataTransfer) {
          const p = state.pending;
          keep(state.over, e.dataTransfer, { extra: p.extra, files: null, hidden: true, carrier: p.carrier });
        }
      }, true);
    }
    window.addEventListener('drop', (e) => {
      if (!e.isTrusted || !state.pending || !e.dataTransfer) return;
      const p = state.pending;
      state.pending = null;
      state.over.clear();
      const native = files.get.call(e.dataTransfer);
      keep(state.drops, e.dataTransfer, {
        extra: p.extra,
        files: native.length === 0 && p.files.length > 0 ? toFileList(p.files) : null,
        hidden: false,
        carrier: p.carrier,
      });
    }, true);
    const has = Object.prototype.hasOwnProperty;
    const find = (dt) => state.drops.get(dt) || state.over.get(dt);
    // The carrier's types, as engines name them natively.
    const carried = (d, type) => d && d.carrier && /^text(\/plain)?$/i.test(type);
    P.getData = function (t) {
      const d = find(this);
      const k = String(t).toLowerCase();
      if (d && has.call(d.extra, k)) return d.hidden ? '' : d.extra[k];
      if (carried(d, k)) return '';
      return getData.call(this, t);
    };
    Object.defineProperty(P, 'types', { configurable: true, enumerable: true, get() {
      const d = find(this);
      const v = [...types.get.call(this)].filter((t) => !carried(d, t));
      if (d) {
        if (d.files && !v.includes('Files')) v.unshift('Files');
        for (const k of Object.keys(d.extra)) if (!v.includes(k)) v.push(k);
      }
      return Object.freeze(v);
    } });
    Object.defineProperty(P, 'files', { configurable: true, enumerable: true, get() {
      const d = find(this);
      return d && d.files ? d.files : files.get.call(this);
    } });
    // `items`: the engine's own, then a string item for each extra type
    // it lacks, and the files it did not deliver.
    const stringItem = (type, value, hidden) => ({
      kind: 'string',
      type,
      getAsString(cb) {
        if (!hidden && typeof cb === 'function') setTimeout(() => cb(value), 0);
      },
      getAsFile() { return null; },
      webkitGetAsEntry() { return null; },
    });
    const fileItem = (file) => ({
      kind: 'file',
      type: file.type,
      getAsString() {},
      getAsFile() { return file; },
      webkitGetAsEntry() { return null; },
    });
    Object.defineProperty(P, 'items', { configurable: true, enumerable: true, get() {
      const list = items.get.call(this);
      const d = find(this);
      if (!d) return list;
      const out = [...list].filter((i) => !(i.kind === 'string' && carried(d, i.type)));
      const seen = out.map((i) => i.type);
      for (const k of Object.keys(d.extra)) {
        if (!seen.includes(k)) out.push(stringItem(k, d.extra[k], d.hidden));
      }
      if (d.files) for (const f of d.files) out.push(fileItem(f));
      const view = Object.create(list);
      out.forEach((item, i) => { view[i] = item; });
      Object.defineProperty(view, 'length', { value: out.length });
      view[Symbol.iterator] = function* () { yield* out; };
      return view;
    } });
    window.__vsDrop = state;
  }
  window.__vsDrop.pending = pending;
  window.__vsDrop.over.clear();
  return 'ok';
})()
