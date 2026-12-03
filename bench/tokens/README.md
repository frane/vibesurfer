# Token cost: vibesurfer vs Playwright MCP

Same tasks, same calls, driven by a script instead of a model, through both MCP servers. Each task: open a page, read it, click a named link, read the result.

```sh
node bench/tokens/run.mjs [--vs path/to/vs] [--json results.json]
```

What is counted: the bytes of every tool result the model reads, and the tool definitions sent with every request. Tokens are estimated as bytes / 4.

- **vibesurfer** (0.3.3+): `vs_open`, `vs_view` (full tree), `vs_act` click, `vs_view`. A click that follows a link answers with the new page's tree; one that changes part of a page answers with a delta.
- **Playwright MCP** (0.0.86): `browser_navigate` and `browser_click` answer with a link to a snapshot file, which the agent reads. Counted as the file's bytes, the cheaper of the two ways to see the page (`browser_snapshot` inline was larger in our runs).

## Results (2026-12-03, macOS)

| Task | vibesurfer | Playwright MCP | |
|---|---|---|---|
| Wikipedia: WebKit article, then the Safari article | 630 KB | 744 KB | −15% |
| Hacker News: front page, then the top story's comments | 68 KB | 122 KB | −45% |
| MDN: `Array`, then `Array.prototype.map()` | 106 KB | 211 KB | −50% |
| Hacker News thread: collapse a comment, in place | 7.6 KB | 14.8 KB | −49% |
| Tool definitions, sent with every request | 9,149 chars, 20 tools | 21,199 chars, 25 tools | −57% |

A full page costs about as much as Playwright's snapshot of it, and on long articles both are large: the Safari article alone is ~460 KB as a vibesurfer tree. The savings come from reading less: deltas after in-place actions, and smaller trees on menu-heavy pages. Live sites change, so expect the numbers to move between runs.
