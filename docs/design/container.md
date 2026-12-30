# Container image and remote access (design)

**Status:** Implemented (steps 1 to 3), unreleased. Section 14 lists
where the build differs from this design and what testing found.
**Request:** #vibesurfer 01MB2ZD, approved in 01MB3PXE.

vibesurfer gets an official container image and a daemon that can be
reached over the network: plain HTTP, MCP over streamable HTTP, and the
`vs` CLI pointed at a remote daemon. Today the daemon only listens on a
socket that only its own user can open, and the threat model in
`SECURITY.md` assumes no remote peer. This document changes that
assumption, so most of it is about security.

## 1. Threat model

| Attacker | Wants | Main defence |
| --- | --- | --- |
| Network peer without a token | Drive the browser, read pages | Token on every door, also on loopback (2.1) |
| Token holder (a client) | Reach cluster services or cloud metadata through the browser; read the container's files; reach other clients' sessions | Egress filter (4), file confinement (3.3), session ownership (3.1) |
| A web page the browser loads | Same as above, plus calling the daemon's own HTTP port from inside the pod | Egress filter blocks loopback and private ranges; token required on loopback |
| A web page with a WebKit exploit | Code execution in the container | WebKit sandbox when available; otherwise pod hardening and NetworkPolicy (5, 8) |
| Operator mistake | Daemon exposed without a token, stale WebKit with known holes | Refuse to start without tokens; image rebuild cadence (7) |

Two facts shape the rest:

- **The browser shares the pod's loopback.** Any page can make the
  browser request `http://127.0.0.1:8080/...`. "No token on loopback"
  would hand every visited page the control API. So the HTTP doors
  require a token on every address, and the egress filter refuses
  loopback as well.
- **Without WebKit's sandbox, a renderer exploit runs as the daemon's
  user.** It can then read anything the daemon can read and open
  sockets directly, past the in-process egress filter. One deployment
  is therefore one trust domain when the sandbox is off. Session
  ownership keeps clients apart from each other's mistakes, not from an
  exploit. The NetworkPolicy is the egress layer that still holds then.
  `/health` and the log say which case applies.

## 2. Architecture

One process, as today. `vs serve --http <addr>` adds an HTTP listener
next to the local socket.

```
             ┌────────────────────────── vs serve ───────────────────────────┐
local socket │ Caller::Local ─┐                                              │
 (0600)  ────┤                ├─▶ Daemon::dispatch_as(caller, req)           │
             │ HTTP listener  │      │ remote policy (3): allowlist,         │
 :8080 ──────┤  auth (2.1) ───┘      │ ownership, paths, limits              │
             │  /v1/wire              ▼                                       │
             │  /v1/tools/{name}   handlers ─▶ engine thread ─▶ WebKit        │
             │  /v1/render                          │                         │
             │  /mcp                                ▼                         │
             │                       per-session filtering proxy (4) ─▶ net  │
             └───────────────────────────────────────────────────────────────┘
```

- `Caller` is new: `Local` (socket, behaviour unchanged) or
  `Remote { principal }`. Policy is enforced in the daemon on
  `Caller::Remote`, not in the HTTP layer, so a mapping bug in a door
  cannot skip it.
- The CLI's command code gets a transport trait with three
  implementations: local socket (today), HTTP (remote CLI), and
  in-process with a `Caller` (used by `/v1/tools` and `/mcp`). MCP tools
  already run through `commands::run`, so all doors share one code path
  and one set of tool schemas.
- HTTP server: `hyper` 1.x on the existing tokio runtime. Optional TLS
  with `rustls`, which is already a dependency.

### 2.1 Authentication

- Tokens come from a file (`--token-file`, `VS_TOKEN_FILE`; a mounted
  Kubernetes Secret). One `name:secret` per line. `name` is the
  principal. `VS_TOKEN` (single token, principal `default`) for
  `docker run`.
- The daemon refuses to start the HTTP listener with no token, or with
  a secret under 32 bytes (`openssl rand -base64 32` gives 44).
- Secrets are held as SHA-256 digests and compared in constant time.
  The file is re-read on `SIGHUP`, so two tokens can overlap during
  rotation.
- Only `Authorization: Bearer`. A token in a query string is rejected
  and never logged.
- Requests carrying an `Origin` header are rejected unless the origin
  is listed in `--allow-origin`. The `Host` header must match
  `--allow-host` when set. Both close DNS rebinding against the API
  (the MCP spec asks for the Origin check).
- `/health` is the only unauthenticated path. It answers
  `{"status":"ok","sandbox":"engine"|"container"}`, without version.
  `GET /v1/info` (authenticated) adds version, engine, limits and
  current counts.

## 3. Remote policy

### 3.1 Sessions and isolation

- `sessions` gets an `owner` column. A remote session belongs to the
  principal that opened it. Any request naming a session or page of
  another principal answers `! NOT_FOUND`, the same as a missing one.
- Every remote session is isolated (`DataStore::Isolated`, in memory)
  and goes through its own filtering proxy (4). `--isolated` is implied;
  the shared store is never used by remote callers.
- Named request jars (`vs_request jar <name>`) and marks are keyed by
  principal. `vs_log` returns only the principal's own sessions.
- The local socket still works inside the container, for
  `kubectl exec ... vs ...`. Exec rights already mean full control.

### 3.2 Primitives

Remote callers get an allowlist. A primitive without an entry is
refused, and a unit test fails when a dispatch arm has no entry, so a
new primitive cannot appear on the network unclassified.

| Class | Primitives |
| --- | --- |
| Allowed, own sessions only | session open/close, open, goto, init_script, close, view, read, act, find, wait, status, extract, mark, annotate, viewport, layout, inspect, engine, locate, aria, events, emulate, clock, cursor ops, type, cookies, request, net poll/route/continue/fulfill/abort/dialog/fetch/body, skill (read only), log (filtered) |
| Allowed, paths confined (3.3) | capture, download, trace, net_har, drop, record |
| Refused in v1 | auth (logged-in sessions come later), prompt_form*, prompt_input_queue, pending_*, watch, frame (their links point at the daemon's loopback), debug_crash |

URL schemes for `vs_open`/`vs_goto` from remote callers:
`http`, `https`, `about`, `data`, `blob`. `file:` is refused, and the
navigation delegate refuses page-initiated navigations to `file:` for
remote sessions.

### 3.3 Files

Several primitives read or write server paths (`vs_capture`,
`vs_download --dest`, `vs_trace stop <path>`, `vs_net_har record
<path>`, `vs_drop` files, `vs_record`). Over the network that is
arbitrary file read and write. For remote callers:

- A path argument is a bare name, `[A-Za-z0-9._-]{1,128}`, no `/`, not
  `.` or `..`. It resolves inside the session's directory
  `<state>/remote/<principal>/<session>/`, created 0700. Files are
  opened with `O_NOFOLLOW`.
- Replies that carry a server path give the bare name instead.
- `PUT|GET|DELETE /v1/sessions/{sid}/files/{name}` moves bytes. Quota
  per session (default 256 MiB). The directory is removed when the
  session closes or is reaped.
- The remote CLI uploads before a call that reads a file and downloads
  after a call that writes one, so a skill still gets a local path.
  `/mcp` keeps returning images inline, as stdio MCP does.

### 3.4 Limits

Defaults, all configurable:

| Limit | Default |
| --- | --- |
| Sessions per principal | 8 |
| Pages per principal / per daemon | 16 / 32 |
| Idle page timeout (reaper) | 10 min |
| Session lifetime | 1 h |
| Request time | 120 s (`/v1/render` 60 s) |
| Request body | 1 MiB (file uploads: session quota) |
| Concurrent requests per principal | 8 |
| `/v1/render` HTML or text in reply | 16 MiB |

Over a limit answers `429` with the limit's name. Memory is bounded by
the container's cgroup limit; WebKit's memory pressure handler runs
inside it.

## 4. Egress filter

**Goal:** no remote session reaches loopback, private networks or cloud
metadata, whatever URL, redirect or DNS answer it gets.

- **One chokepoint.** All daemon-side upstream connections already go
  through `net::proxy::connect` (proxy upstream, `vs_request`,
  `vs_net_fetch`). It becomes `egress::connect(host, port, policy)`:
  resolve once, drop every address in the deny set, connect to a
  vetted address. No second lookup, so DNS rebinding has no window.
- **All browser traffic of a remote session goes through its proxy.**
  New store variant `DataStore::Filtered { key, port }`: the proxy
  tunnels `CONNECT` without terminating TLS (no CA, no trust change)
  and checks the target on connect. Intercepting sessions keep MITM and
  pass the same check upstream. With a proxy set, libsoup sends the
  host name to the proxy, so the browser does no lookup of its own for
  fetches.
- **Deny set** (after normalising IPv4-mapped, IPv4-compatible, NAT64
  `64:ff9b::/96`, 6to4 and Teredo forms to the embedded IPv4):
  `0.0.0.0/8`, `127.0.0.0/8`, `10.0.0.0/8`, `100.64.0.0/10`
  (includes Alibaba's `100.100.100.200`), `169.254.0.0/16` (metadata),
  `172.16.0.0/12`, `192.0.0.0/24`, `192.168.0.0/16`, `198.18.0.0/15`,
  `224.0.0.0/4`, `240.0.0.0/4`, `::/128`, `::1/128`, `fc00::/7`
  (includes `fd00:ec2::254`), `fe80::/10`, `ff00::/8`.
  `--egress-deny <cidr>` adds ranges (a cluster with public pod CIDRs);
  `--egress-allow <cidr|host>` opens a deliberate exception.
  `localhost` is no longer special-cased for remote sessions.
- **Refusals** show as a failed load with a warning naming the blocked
  address class (`egress_blocked metadata 169.254.169.254`), never as a
  silent hang.
- **Channels outside the proxy.** WebRTC is disabled for remote
  sessions (`enable-webrtc=false`, also the WebKitGTK default). DNS
  prefetch can leak names but cannot connect. A test opens a page that
  tries every channel (fetch, XHR, WebSocket, `<img>`, service worker,
  redirect to `169.254.169.254`, DNS name resolving to `10.x`) and
  asserts nothing arrives at a listener on a private address.
- **Second layer.** The shipped NetworkPolicy allows egress to
  `0.0.0.0/0` except the private, CGNAT and link-local ranges, plus DNS
  to the cluster resolver. It is what still holds after a renderer
  exploit.

Desktop and local-socket use stay unfiltered, as today.

## 5. Sandbox

`--sandbox auto|require|off`, image default `auto`.

- At start the daemon runs `bwrap` with the namespace set WebKit uses
  (`--unshare-user --unshare-pid --unshare-ipc --unshare-net
  --ro-bind / / true`).
- Success: WebKit's own sandbox stays on. `sandbox: engine`.
- Failure under `auto`: the daemon sets
  `WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS=1` before WebKit starts,
  logs one `WARN` line with the reason bwrap gave, and reports
  `sandbox: container`. Under `require` it exits with that reason.
- The image never creates `/run/.containerenv`. WebKit would then turn
  its sandbox off without telling anyone, which is the case this probe
  exists to avoid.
- Getting `webkit` in a pod: a `Localhost` seccomp profile that allows
  user namespaces, still within the restricted profile. Shipped as an
  optional file with instructions, not the default, since node setup
  differs per cluster.

## 6. Doors

| Door | Path | Body | For |
| --- | --- | --- | --- |
| Render | `POST /v1/render` | `{url, wait, timeout_ms, viewport, want:[html,text,tree,png], full_page}` | One-shot fetch of a rendered page |
| Tools | `POST /v1/tools/{name}` | the MCP tool's arguments | Scripts, one endpoint per tool |
| Tool list | `GET /v1/tools` | | Same list and schemas as MCP `tools/list` |
| Wire | `POST /v1/wire` | one wire request line | Remote CLI and skill |
| Files | `/v1/sessions/{sid}/files/{name}` | bytes | 3.3 |
| MCP | `POST /mcp` | JSON-RPC, streamable HTTP | MCP clients |
| Health | `GET /health`, `GET /v1/info` | | Probes, operators |

`/v1/render` opens an owned session, opens the page, waits, collects,
and closes the session in every outcome. Its reply:
`{status, final_url, title, html?, text?, tree?, png?, warnings,
elapsed_ms}`. A bot challenge it cannot solve is a warning
(`captcha_visible turnstile pending`), as today. The main document's
HTTP status is new to the engine (`webkit_web_resource_get_response`
on Linux; the response policy callback on macOS and Windows) and goes
into `vs_status` on all three platforms.

`/v1/tools/{name}` replies with the `-j` JSON shape
(`{warnings, envelope, body}`). HTTP status is 200 for a wire
envelope of either kind; 4xx/5xx are for transport, auth and limits.

`/mcp` implements the streamable HTTP transport (protocol `2025-03-26`
or later, negotiated) with plain JSON replies, `Mcp-Session-Id`, and
the same tools as stdio. MCP sessions map to the token's principal.

## 7. Image

- `ghcr.io/frane/vibesurfer:<version>` and `:latest`, `linux/amd64`
  and `linux/arm64`.
- Base `ubuntu:24.04` (see 14). Packages: `libwebkitgtk-6.0-4`,
  `glib-networking`, `gstreamer1.0-plugins-base`, `xvfb`, `xauth`,
  `bubblewrap`, `xdg-dbus-proxy`, `fonts-liberation2`,
  `fonts-dejavu-core`, `fonts-wqy-microhei`, `fonts-noto-color-emoji`,
  `ca-certificates`, `tini`. Documentation, translations, systemd, the
  D-Bus daemon and extra icon themes are removed after install; the
  binary is stripped. About 630 MB unpacked, 200 MB to pull. Mesa with
  LLVM (about 180 MB) stays: WebKit's web process aborts without an EGL
  display, tested.
- `vs` comes from the release tarball of the same tag, checksum
  verified in the Dockerfile. The image build compiles nothing, so the
  arm64 leg under QEMU stays fast.
- User `vs` (uid 10001), `WORKDIR /var/lib/vibesurfer`, state under
  `VS_HOME=/var/lib/vibesurfer`. Writable paths: `/var/lib/vibesurfer`,
  `/tmp` (Xvfb socket), `/dev/shm`. Everything else works read-only.
- `ENTRYPOINT ["tini","--","vs","serve"]`, default args
  `--http 0.0.0.0:8080 --sandbox auto`. `GTK_A11Y=none`,
  `WEBKIT_DISABLE_DMABUF_RENDERER=1`, `GDK_BACKEND=x11`.
- `docker run` needs `--shm-size=1g` (WebKit uses shared memory; the
  Docker default of 64 MiB crashes larger pages). Documented, and the
  daemon warns at start when `/dev/shm` is under 256 MiB.
- **Rebuild cadence.** A browser image with an old WebKit is a
  security problem. WebKitGTK security fixes arrive through Debian
  updates, so `:latest` and the newest version tag need a scheduled
  rebuild (weekly) on top of release builds. See open question 2.

## 8. Kubernetes

Plain manifests under `deploy/k8s/` (kustomize-friendly), Helm later
if asked.

- `Deployment`, `replicas: 1`, `strategy: Recreate` (sessions live in
  the daemon).
- Pod: `automountServiceAccountToken: false` (nothing in the pod should
  carry cluster credentials), `runAsNonRoot`, `runAsUser: 10001`,
  `readOnlyRootFilesystem`, `allowPrivilegeEscalation: false`,
  `capabilities.drop: [ALL]`, `seccompProfile: RuntimeDefault`. This
  meets the restricted Pod Security profile.
- Volumes: `emptyDir` for `/var/lib/vibesurfer` and `/tmp`,
  `emptyDir {medium: Memory, sizeLimit: 1Gi}` for `/dev/shm`, the
  token Secret read-only at `/run/secrets/vibesurfer`.
- Resources: requests 1 CPU / 1.5 GiB, limits 2 CPU / 3 GiB as a
  start; documented per expected page count.
- Probes: liveness `GET /health`, which also round-trips the engine
  thread with a 5 s timeout, so a wedged GLib loop restarts the
  container. Readiness the same plus "engine started".
- `Service` type `ClusterIP`, port 8080.
- `NetworkPolicy`: ingress only from pods with label
  `vibesurfer-client: "true"` (adjustable); egress as in section 4.

## 9. Remote CLI and skill

- `VS_REMOTE=https://vs.example:8080` with `VS_TOKEN` or
  `VS_TOKEN_FILE`. Set, the CLI uses the HTTP transport and never
  spawns a local daemon.
- The active-session file is kept per remote
  (`~/.vibesurfer/remote/<host-hash>/active-session`), so local and
  remote session ids never mix.
- On first call the CLI compares its version with `/v1/info` and warns
  on a mismatch.
- The skill needs no change: same commands, local paths for captures
  and downloads (3.3).

## 10. Failure

- A WebProcess crash ends that page with `! ENGINE_CRASH`; the daemon
  keeps serving. Covered by a container test with `vs_debug_crash`
  (enabled only with `--debug`).
- A daemon crash ends the container; Kubernetes restarts it. Clients
  get `! NOT_FOUND` for old sessions and open new ones. State is in
  `emptyDir` and starts fresh.
- Shutdown on `SIGTERM`: stop accepting, wait up to 10 s for in-flight
  requests, close pages, exit.

## 11. Changes to the sketch in 01MB2ZD

1. **Token on loopback too.** The sketch exempted loopback. In a pod the
   browser is on loopback, so the exemption would expose the API to
   every page.
2. **Step 1 carries the security work.** `/v1/render` is already a
   network door, so token auth, session ownership, the egress filter
   and limits ship with step 1, not later.
3. **Isolation is stated honestly.** Without the WebKit sandbox, one
   deployment is one trust domain; per-client sessions keep clients
   apart, not exploits.
4. **Plain manifests instead of Helm** for v1.
5. **"Per client" means per token.** Clients that need to be kept
   apart get separate tokens.

## 12. Plan

**Step 1** (unblocks WattCard)

1. `Caller` and `dispatch_as`; `owner` column (migration); remote
   allowlist with the coverage test.
2. `egress` module: deny set, normaliser, `connect`; unit tests for
   every encoded form; `DataStore::Filtered` on Linux (macOS and
   Windows too, for the same `--http` behaviour off Linux).
3. Main-document status in the engine, all three backends.
4. HTTP listener: auth, Origin/Host checks, limits, `/health`,
   `/v1/info`, `/v1/render`, `/v1/tools`, files API.
5. Sandbox probe and modes.
6. `Dockerfile`, `deploy/k8s/`, `docs/container.md`, `SECURITY.md`
   scope update.
7. Tests: unit (policy, egress, paths, auth), daemon end-to-end over
   HTTP, and a container run in the local Docker setup with
   `--security-opt seccomp=default`, read-only root, non-root, plus the
   egress probe page against a listener on a private address. One pod
   on a managed cluster under the restricted profile before release.

**Step 2:** `/mcp` streamable HTTP.
**Step 3:** `/v1/wire`, HTTP transport in the CLI, `VS_REMOTE`, file
round trips, parity test (same page via skill, HTTP and MCP gives the
same tree).

## 13. Open questions

1. **arm64 Linux binaries.** Answered: amd64 first, arm64 later.
2. **Image publishing.** Pushing to ghcr needs a release-workflow step,
   and the weekly security rebuild needs a scheduled job. Both are new
   CI work. OK, or rebuild only on releases?
3. **macOS and Windows.** Built on all three (`DataStore::Filtered`).

## 14. As built

Differences from the sections above, and what testing found.

- **Session owner in memory, not a column.** A remote session's owner
  lives in the daemon's session map. A daemon restart loses the pages
  anyway; a session resurrected from the store has no owner and is
  reachable only over the local socket. Fails closed, no migration.
- **Main-document status existed** (`vs_inspect response`, all three
  platforms); `/v1/render` reads it. No engine work was needed.
- **Base image `ubuntu:24.04`**, not Debian: the release binary is built
  and tested there, and Ubuntu ships WebKitGTK security updates to the
  LTS. The binary comes from the release tarball, or from a named build
  context (`--build-context vsbin=<dir>`) for development. amd64 first,
  as agreed in 01MB3PXE.
- **In-process doors refuse client-side file access.** `/v1/tools` and
  `/mcp` run the CLI's command code inside the server, where commands
  like `init-script @file`, `goto --html <file>` and `capture clean`
  would read or delete the server's files before any request reached
  the gate. `Command::remote_refusal` stops them first.
- **`vs_session_close` takes its session as an argument**, and `--all` /
  `--idle-for` sweep every session; the gate checks the argument and
  refuses the sweeps. Found while writing the gate.
- **macOS sends some loads past the store's proxy.** A top-level load of
  a link-local literal (`http://169.254.1.1/` reached a router on the
  test machine's network) and `.local` names went direct. Filtered
  stores on macOS get a content rule list blocking link-local and
  `.local` hosts. Loopback and private addresses do reach the proxy
  there, so `--egress-allow` still decides for them.
- **Linux in a container:** with bubblewrap refused (Docker's default
  seccomp, no capabilities, read-only root, non-root), the probe turns
  WebKit's sandbox off and the daemon serves; before, it died on the
  first `open`. Every refused target was tested from inside the
  container (loopback in all spellings, `host.docker.internal`, the
  Docker bridge network, metadata), by navigation, image, iframe,
  fetch, XHR, WebSocket, beacon, stylesheet, meta refresh and script
  navigation; a listener on the bridge network saw no request, and the
  same request over the local socket reached it.
- **Two bugs fixed on the way.** `vs inspect eval` sent a string with a
  blank line raw, ending the reply early (any HTML document). A page
  whose web process died answered later calls with unrelated errors; it
  now answers `! ENGINE_CRASH` on all three platforms.
- **Still open:** pushing the image to ghcr and a scheduled rebuild for
  WebKitGTK security updates (new CI work, question 2); arm64 later; a
  pod on a managed cluster under the restricted profile before release.
