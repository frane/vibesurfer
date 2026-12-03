// Token cost of one browsing task through two MCP servers: vibesurfer and
// Playwright MCP. A script, not a model, drives both, so every run makes
// the same calls. A task: open a page, get its content, click a named
// link, get the new page's content.
//
// Counted per call: the bytes of the tool result the model would read.
// Tokens are estimated as bytes / 4 (no tokenizer service is called).
// Also counted: the tool definitions, sent with every request.
//
//   node bench/tokens/run.mjs [--vs path/to/vs] [--json out.json]

import { spawn, spawnSync } from 'node:child_process';
import { writeFileSync, mkdtempSync, readFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

const args = process.argv.slice(2);
const flag = (name, dflt) => {
  const i = args.indexOf(name);
  return i >= 0 ? args[i + 1] : dflt;
};
const VS = flag('--vs', 'vs');
const OUT = flag('--json', null);

const TASKS = [
  { name: 'Wikipedia: WebKit article, then the Safari link', url: 'https://en.wikipedia.org/wiki/WebKit', link: /^Safari$/ },
  { name: 'Hacker News: front page, then the top story\'s comments', url: 'https://news.ycombinator.com/', link: /^\d+\s+comments?$|^discuss$/ },
  { name: 'MDN: Array reference, then Array.prototype.map()', url: 'https://developer.mozilla.org/en-US/docs/Web/JavaScript/Reference/Global_Objects/Array', link: /Array\.prototype\.map\(\)/ },
  // In place, no navigation: the click changes part of the page.
  { name: 'Hacker News thread: collapse the first comment (in place)', url: 'https://news.ycombinator.com/item?id=1', link: /^\[[–-]\]$/ },
];

class Mcp {
  constructor(cmd, argv, env) {
    this.p = spawn(cmd, argv, { env: { ...process.env, ...env }, stdio: ['pipe', 'pipe', 'ignore'] });
    this.buf = '';
    this.waiting = new Map();
    this.id = 0;
    this.p.stdout.on('data', (d) => {
      this.buf += d;
      let i;
      while ((i = this.buf.indexOf('\n')) >= 0) {
        const line = this.buf.slice(0, i);
        this.buf = this.buf.slice(i + 1);
        if (!line.trim()) continue;
        const msg = JSON.parse(line);
        const w = this.waiting.get(msg.id);
        if (w) { this.waiting.delete(msg.id); w(msg); }
      }
    });
  }
  send(method, params, notify = false) {
    const msg = { jsonrpc: '2.0', method, ...(params ? { params } : {}) };
    if (notify) { this.p.stdin.write(JSON.stringify(msg) + '\n'); return null; }
    msg.id = ++this.id;
    return new Promise((res) => {
      this.waiting.set(msg.id, res);
      this.p.stdin.write(JSON.stringify(msg) + '\n');
    });
  }
  async start() {
    await this.send('initialize', { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 'tokens-bench', version: '0' } });
    this.send('notifications/initialized', null, true);
    const list = await this.send('tools/list', {});
    this.toolChars = JSON.stringify(list.result.tools).length;
    this.toolCount = list.result.tools.length;
  }
  async call(name, a) {
    const r = await this.send('tools/call', { name, arguments: a });
    const text = (r.result?.content ?? []).filter((c) => c.type === 'text').map((c) => c.text).join('\n');
    return { text, bytes: Buffer.byteLength(text), error: r.result?.isError || !!r.error };
  }
  stop() { this.p.kill(); }
}

// One labelled ref per tree line: vibesurfer `  12 lnk "Safari" click,focus`.
function vsFind(tree, re) {
  for (const line of tree.split('\n')) {
    const m = line.match(/^\s*(\d+) lnk (?:"([^"]*)"|(\S+))/);
    if (m && re.test((m[2] ?? m[3]).trim())) return Number(m[1]);
  }
  return null;
}
// Playwright: `- link "Safari" [ref=e123]`, or a link whose text is on a
// child line (`- link [ref=e947]:` then `- code [ref=e948]: Array.prototype.map()`).
function pwFind(snapshot, re) {
  const lines = snapshot.split('\n');
  for (let i = 0; i < lines.length; i++) {
    const m = lines[i].match(/^(\s*)- link(?: "([^"]*)")?[^\n]*\[ref=(e\d+)\]/);
    if (!m) continue;
    if (m[2] !== undefined && re.test(m[2].trim())) return { label: m[2], ref: m[3] };
    for (let j = i + 1; j < lines.length && lines[j].startsWith(m[1] + '  '); j++) {
      const t = lines[j].match(/: (.+)$/);
      if (t && re.test(t[1].trim())) return { label: t[1].trim(), ref: m[3] };
    }
  }
  return null;
}
// The snapshot file Playwright MCP links from a navigate or click result.
function pwSnapshotFile(text) {
  const m = text.match(/\[Snapshot\]\(([^)]+\.yml)\)/);
  return m ? readFileSync(m[1], 'utf8') : '';
}
const token = (text) => (text.match(/@([0-9a-f]{16})/) || [])[1];

async function runVs(task) {
  const home = mkdtempSync(join(tmpdir(), 'vsbt-'));
  const m = new Mcp(VS, ['mcp'], { HOME: home, VS_CALLER: 'tokens-bench' });
  try {
    return await runVsSteps(m, task);
  } finally {
    m.stop();
    // vs mcp started a daemon for this home; stop it with the run.
    spawnSync(VS, ['serve', '--stop'], { env: { ...process.env, HOME: home }, stdio: 'ignore' });
  }
}

async function runVsSteps(m, task) {
  await m.start();
  const steps = [];
  const step = async (label, name, a) => { const r = await m.call(name, a); steps.push({ label, bytes: r.bytes, error: r.error }); return r; };
  await step('session', 'vs_session', { isolated: true });
  const opened = await step('open', 'vs_open', { url: task.url });
  const page = (opened.text.match(/p_[0-9a-f]+/) || [])[0];
  const view = await step('view (full tree)', 'vs_view', { page, full: true });
  const ref = vsFind(view.text, task.link);
  if (ref == null) throw new Error(`vibesurfer: no link matching ${task.link} on ${task.url}`);
  await step('click', 'vs_act', { page, ref, op: 'click', token: token(view.text) });
  await step('view (new page)', 'vs_view', { page });
  await step('session close', 'vs_session', { op: 'close' });
  m.stop();
  return { tool: 'vibesurfer', toolChars: m.toolChars, toolCount: m.toolCount, steps };
}

// Playwright MCP 0.0.86 answers navigate and click with a link to a
// snapshot file; the agent reads that file to see the page. Counted here as
// the file's bytes (a browser_snapshot call returns the YAML inline too,
// and was larger in our runs, so the file is the cheaper path for it).
async function runPw(task) {
  const out = mkdtempSync(join(tmpdir(), 'pwbt-'));
  const m = new Mcp('npx', ['-y', '@playwright/mcp@0.0.86', '--headless', '--isolated', '--output-dir', out, '--file-paths', 'absolute'], {});
  await m.start();
  const steps = [];
  const step = async (label, name, a) => { const r = await m.call(name, a); steps.push({ label, bytes: r.bytes, error: r.error }); return r; };
  const read = (label, text) => { const yml = pwSnapshotFile(text); steps.push({ label, bytes: Buffer.byteLength(yml), error: !yml }); return yml; };
  const nav = await step('navigate', 'browser_navigate', { url: task.url });
  const snap = read('read snapshot file (page)', nav.text);
  const link = pwFind(snap, task.link);
  if (!link) throw new Error(`playwright: no link matching ${task.link} on ${task.url}`);
  const click = await step('click', 'browser_click', { element: `${link.label} link`, target: link.ref });
  read('read snapshot file (after click)', click.text);
  await step('close', 'browser_close', {});
  m.stop();
  return { tool: 'Playwright MCP', toolChars: m.toolChars, toolCount: m.toolCount, steps };
}

const kb = (b) => `${(b / 1024).toFixed(1)} KB`;
const tok = (b) => Math.round(b / 4).toLocaleString('en');

const results = [];
for (const task of TASKS) {
  for (const run of [runVs, runPw]) {
    try {
      const r = await run(task);
      const total = r.steps.reduce((s, x) => s + x.bytes, 0);
      results.push({ task: task.name, ...r, total });
      console.log(`\n${task.name} — ${r.tool} (${r.toolCount} tools, ${r.toolChars.toLocaleString('en')} chars of definitions)`);
      for (const s of r.steps) console.log(`  ${s.label.padEnd(30)} ${kb(s.bytes).padStart(9)}  ~${tok(s.bytes).padStart(6)} tokens${s.error ? '  (error)' : ''}`);
      console.log(`  ${'results total'.padEnd(30)} ${kb(total).padStart(9)}  ~${tok(total).padStart(6)} tokens`);
    } catch (e) {
      console.log(`\n${task.name} — ${run === runVs ? 'vibesurfer' : 'Playwright MCP'}: ${e.message}`);
    }
  }
}
if (OUT) writeFileSync(OUT, JSON.stringify(results, null, 2));
process.exit(0);
