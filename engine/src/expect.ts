// @ts-nocheck
/**
 * Web-first assertions: one sample of the page for a matcher, and
 * whether it passes. The `expect` op answers { $retry, $sample } until
 * the assertion holds, so the daemon's locator loop (vs_locate with
 * wait) polls it, and a timeout hands back the last sample for the
 * client's message. Clients only build the request and print the result.
 *
 * Request (args of op `expect`, a many-element op):
 *   read: { op, args, many } an element op (one match, strict) or a
 *         many op over every match
 *   test: what passes; see TESTS
 *   not:  the assertion is negated
 *
 * Sample: { pass, found, missingOk, r: the value read, n: matches,
 *           p: preview of the element, m: per item of a list test,
 *           whether it matched }
 */

import { N } from './basics.ts';
import { aka, preview } from './descriptions.ts';
import { isVisible } from './visibility.ts';

/** Playwright's text match: strings compare whitespace-normalized, RegExps test the raw text. */
function textMatch(actual, want, o) {
  if (want.re) {
    let flags = want.re[1];
    // ignoreCase overrides the RegExp's own i flag either way.
    if (o.ignoreCase === true) flags = flags.replace('i', '') + 'i';
    else if (o.ignoreCase === false) flags = flags.replace('i', '');
    return new RegExp(want.re[0], flags).test(actual);
  }
  let a = o.normalize === false ? actual : N(actual);
  let e = o.normalize === false ? want.s : N(want.s);
  if (o.ignoreCase) {
    a = a.toLowerCase();
    e = e.toLowerCase();
  }
  return o.substring ? a.includes(e) : a === e;
}

/** Structural equality, as node's isDeepStrictEqual for JSON-like values. */
function deepEqual(a, b) {
  if (Object.is(a, b)) return true;
  if (typeof a !== 'object' || typeof b !== 'object' || a === null || b === null) return false;
  if (Array.isArray(a) !== Array.isArray(b)) return false;
  if (a instanceof Date || b instanceof Date) return a instanceof Date && b instanceof Date && a.getTime() === b.getTime();
  if (a instanceof RegExp || b instanceof RegExp) return String(a) === String(b);
  const ka = Object.keys(a);
  const kb = Object.keys(b);
  return ka.length === kb.length && ka.every((k) => Object.prototype.hasOwnProperty.call(b, k) && deepEqual(a[k], b[k]));
}

const hasClasses = (actual, want) => {
  const set = new Set(String(actual).split(/\s+/).filter(Boolean));
  return String(want).split(/\s+/).filter(Boolean).every((c) => set.has(c));
};

/** test.t -> (value read, test) -> passes. */
const TESTS = {
  /** Equal to test.v (deeply, for JS properties; test.ser: v is in the serialized form). */
  eq: (v, t) => deepEqual(v, t.ser ? SER.des(t.v) : t.v),
  /** Any match at all, or none (test.v false). */
  attached: (v, t) => v > 0 === t.v,
  /** A string read matches test.e ({ s } or { re }). */
  text: (v, t) => textMatch(v == null ? '' : String(v), t.e, t),
  /** A list of strings matches test.e item by item, or in order as a subsequence (substring). */
  texts: (v, t) => {
    const ok = (s, e) => textMatch(s, e, t);
    if (t.substring) {
      let j = 0;
      for (const s of v) if (j < t.e.length && ok(s, t.e[j])) j++;
      return j === t.e.length;
    }
    return v.length === t.e.length && v.every((s, i) => ok(s, t.e[i]));
  },
  /** An attribute: present, and with test.e, matching it. */
  attr: (v, t) => v !== null && v !== undefined && (!t.e || textMatch(v, t.e, t)),
  /** A checkbox state { c, m } is test.want: true, false or 'mixed'. */
  checked: (v, t) => v && (t.want === 'mixed' ? v.m === true : v.c === t.want),
  /** A viewport ratio above 0, and at least test.min when given. */
  ratio: (v, t) => v > 0 && (t.min === undefined || t.min === null || v >= t.min),
  /** Every class in test.e is in the class string. */
  classes: (v, t) => hasClasses(v || '', t.e),
  /** A class string per match, each containing test.e[i]'s classes. */
  classesEach: (v, t) => v.length === t.e.length && v.every((c, i) => hasClasses(c, t.e[i])),
  /** A count equal to test.v. */
  count: (v, t) => v === t.v,
};

/**
 * The sample for one attempt. `ONE` and `OPS` are the element and
 * many-element op tables (ops.ts), passed in to keep the modules acyclic.
 */
export function expectSample(els, a, ONE, OPS) {
  const read = a.read;
  const test = TESTS[a.test.t];
  if (!test) throw new Error(`unknown expect test ${a.test.t}`);
  const finish = (s) => {
    if (s.pass !== !!a.not && (s.found || s.missingOk)) return s;
    return { $retry: 'expect', $sample: s };
  };
  if (read.many) {
    const v = OPS[read.op](els, read.args || {});
    const p = els.length === 1 ? preview(els[0]) : undefined;
    const s = { pass: !!test(v, a.test), found: true, r: v, n: els.length, p };
    // A list matched item by item: which items matched, for the diff a
    // failure prints (a client cannot test a JavaScript pattern itself).
    if (a.test.t === 'texts' && Array.isArray(v)) s.m = v.map((x, i) => i < a.test.e.length && textMatch(x, a.test.e[i], { ...a.test, substring: false, normalize: true }));
    return finish(s);
  }
  // Visibility reads a missing element as hidden.
  if (read.op === 'visible') {
    if (els.length > 1) return { $strict: els.slice(0, 10).map((e) => `${preview(e)} aka ${aka(e)}`), n: els.length };
    const visible = els.length === 1 && isVisible(els[0]);
    return finish({ pass: visible === a.test.v, found: els.length === 1, missingOk: a.missingOk, r: visible, n: els.length, p: els[0] && preview(els[0]) });
  }
  if (els.length === 0) return finish({ pass: false, found: false, n: 0 });
  if (els.length > 1) return { $strict: els.slice(0, 10).map((e) => `${preview(e)} aka ${aka(e)}`), n: els.length };
  const p = preview(els[0]);
  const judge = (v) => finish({ pass: !!test(v, a.test), found: true, r: v, n: 1, p });
  const v = ONE[read.op](els[0], read.args || {});
  return v && typeof v.then === 'function' ? v.then(judge) : judge(v);
}
