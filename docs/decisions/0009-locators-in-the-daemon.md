# 0009 — Locators resolve and wait in the daemon

**Status:** Accepted (0.3.0).
**Date:** 2026-12-01.

## Context

testsurfer resolved Playwright-style locators with a JavaScript engine
it bundled and injected through `vs_inspect eval`, and did all of the
waiting itself: every retry of an action (is the element attached,
visible, enabled, not covered?) and every poll of an assertion was a
round trip from the client. testsurfer is to get ports in Rust, Go,
Ruby, Python, Java and .NET. Each would have had to ship the engine
and reimplement the waiting rules, and small differences between them
would make the same test pass in one language and fail in another.

## Decision

The page engine lives in vibesurfer (`engine/`, bundled into the
daemon). Two primitives serve client libraries: `vs_engine` runs one
call into it, and `vs_locate` runs a locator request and, when asked,
retries it in the daemon until the element is ready, more than one
element matches, a locator handler's overlay appears, or time runs out.
Clients send the chain and read one reply per action.

Both answer `result=<json>`, like `vs_inspect eval`. ADR 0003 keeps
JSON off the agent hot path because agents pay for every token; these
primitives are read by test libraries, not by a model, and a locator
chain and its reply are structured data that every client language
already parses as JSON.

## Consequences

- A port is a thin client: the locator API, its option names, and
  messages in the language's conventions. Waiting rules and element
  checks are shared.
- One round trip per action instead of one per attempt.
- The engine's behavior is versioned with the daemon. A client checks
  the `locate` flag in `vs_status`.

## Rejected

- Each client ships the engine and waits itself: six copies of the
  same rules, drifting apart.
- Expose the waits through `vs_wait`: its conditions address the
  accessibility tree by ref, and most of the DOM a locator targets
  never appears in that tree.
