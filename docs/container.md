# vibesurfer in a container

The image runs the daemon with WebKitGTK 6 on a private Xvfb display and
serves it over HTTP. Clients reach the same primitives three ways:

- **HTTP**: a one-shot `/v1/render`, and every MCP tool as `/v1/tools/{name}`
- **MCP** over streamable HTTP at `/mcp`
- **`vs` CLI and skill**, pointed at the daemon with `VS_REMOTE`

The design and threat model are in [`design/container.md`](design/container.md).

## Run

```sh
docker run --rm -p 8080:8080 --shm-size=1g --read-only \
  --tmpfs /tmp --tmpfs /var/lib/vibesurfer:uid=10001,gid=10001 \
  -e VS_TOKEN="$(openssl rand -base64 32)" \
  ghcr.io/frane/vibesurfer:0.4.0
```

`--shm-size=1g` matters: WebKit keeps shared memory in `/dev/shm`, and
Docker's default of 64 MiB crashes larger pages.

The image is about 630 MB unpacked and 200 MB to pull. Most of it is
WebKitGTK itself and Mesa with LLVM, which WebKit needs for an EGL
display even when it renders on the CPU. Fonts are kept small
(Liberation, DejaVu, WenQuanYi Micro Hei for CJK, Noto Color Emoji):
pages lay out as on a desktop, with Linux glyph shapes.

On Kubernetes:

```sh
kubectl create secret generic vibesurfer-tokens \
  --from-literal=tokens="myclient:$(openssl rand -base64 32)"
kubectl apply -k deploy/k8s
```

[`deploy/k8s`](../deploy/k8s) has a Deployment (one replica, restricted
Pod Security profile, no service account token), a ClusterIP Service and
a NetworkPolicy. Client pods need the label `vibesurfer-client: "true"`.

## Tokens

Every request needs `Authorization: Bearer <secret>`, on every address,
loopback included: the browser shares the container's loopback, so any
page could otherwise call the daemon. `/health` is the one exception.

- `VS_TOKEN=<secret>`: one token, named `default`.
- `--token-file FILE`: one `name:secret` per line. `name` is the
  principal; sessions belong to it, and clients with different names
  cannot see each other's sessions, pages or files. `SIGHUP` re-reads the
  file, so an old and a new token can overlap while you rotate.

Secrets must be at least 32 bytes (`openssl rand -base64 32` gives 44).
The daemon does not start the HTTP listener without a valid token.

## HTTP

```sh
curl -s -H "Authorization: Bearer $VS_TOKEN" \
  -d '{"url":"https://example.com","want":["text","png"]}' \
  http://localhost:8080/v1/render
```

`POST /v1/render` takes `url` and optionally `wait` (`load`, `idle`,
`stable`, `text:<text>`), `timeout_ms` (at most 60000), `viewport`
(`{"w":1280,"h":800}`), `want` (`html`, `text`, `tree`, `png`; default
`html`) and `full_page`. It answers `{status, final_url, title, html,
text, tree, png, warnings, elapsed_ms}`. `png` is base64. A bot
challenge the page shows comes back as a warning (`captcha_visible`),
as everywhere else in vibesurfer.

`GET /v1/tools` lists the MCP tools with their schemas.
`POST /v1/tools/{name}` runs one with the tool's arguments as the JSON
body and answers the `-j` shape (`{warnings, envelope, body}`). Pass the
session as a `session` argument or a `Vs-Session` header:

```sh
H="Authorization: Bearer $VS_TOKEN"
S=$(curl -s -H "$H" -d '{}' localhost:8080/v1/tools/vs_session_open | jq -r '.body[0]')
curl -s -H "$H" -H "Vs-Session: $S" -d '{"url":"https://example.com"}' localhost:8080/v1/tools/vs_open
```

Files a call writes (captures, downloads, HARs, traces) stay in the
session's directory. Replies name them; fetch them with
`GET /v1/sessions/{session}/files/{name}`, upload with `PUT` (for
`vs_drop`), list with `GET /v1/sessions/{session}/files`. They go when
the session closes.

| Path | |
| --- | --- |
| `GET /health` | `{"status":"ok","sandbox":"engine"\|"container"}`, no token; 503 when the engine stops answering |
| `GET /v1/info` | version, sandbox, limits, your sessions and pages |
| `POST /v1/render` | one-shot render |
| `GET /v1/tools`, `POST /v1/tools/{name}` | MCP tools as HTTP |
| `POST /v1/wire` | one wire request line, as on the local socket |
| `GET\|PUT\|DELETE /v1/sessions/{s}/files/{name}` | session files |
| `POST\|DELETE /mcp` | MCP |

## MCP

Point the client at `http://<host>:8080/mcp` with the bearer header. In
Claude Code:

```sh
claude mcp add --transport http vibesurfer http://localhost:8080/mcp \
  --header "Authorization: Bearer $VS_TOKEN"
```

Each MCP session gets a vibesurfer session of its own, opened on the first
call that needs one and closed when the MCP session ends.

## Remote CLI and skill

```sh
export VS_REMOTE=http://localhost:8080 VS_TOKEN=...
vs open https://example.com
vs capture "$PAGE"      # the PNG is downloaded; the path printed is local
```

With `VS_REMOTE` set, `vs` never starts a local daemon. The skill works
unchanged.

## What is not offered over the network

Refused with `! POLICY_DENY remote ...`:

- `vs auth` (logged-in sessions come later)
- `vs prompt-*`, `vs pending`, `vs watch`: their links point at the
  daemon's own loopback, which a remote human cannot open
- `vs session-close --all` / `--idle-for`, which reach every session
- `file:` URLs, and path arguments that are not bare file names

## Egress

Remote sessions cannot reach loopback, private networks (RFC 1918, CGNAT,
ULA), link-local addresses or cloud metadata endpoints: every connection
of a remote session goes through a per-session proxy that resolves the
name once, checks every address, and connects only to a checked one.
A refusal fails the load and adds a warning:

```
? egress_blocked metadata 169.254.169.254 169.254.169.254
```

`--egress-allow <cidr|host>` opens a deliberate exception (an internal
service the browser must reach); `--egress-deny <cidr>` adds ranges, for
clusters whose pod or service networks use public addresses. TLS is not
touched: the proxy tunnels it, and the browser checks certificates as
usual.

The NetworkPolicy in `deploy/k8s` refuses the same ranges at the network
layer.

## Sandbox

WebKitGTK runs its web processes in a bubblewrap sandbox, which needs
user namespaces. Most container runtimes refuse them (the default
seccomp profile, AppArmor on Ubuntu hosts). At start the daemon tries
bubblewrap:

- it works: WebKit's sandbox stays on, `/health` says `"sandbox":"engine"`;
- it fails: with `--sandbox auto` (the image default) the daemon runs
  WebKit without its sandbox, logs a warning with bubblewrap's reason,
  and `/health` says `"sandbox":"container"`. With `--sandbox require` it
  exits instead.

Without WebKit's sandbox, a page that exploits a WebKit bug runs code as
the daemon's user in the container. Treat one deployment as one trust
domain then: tokens keep clients apart in normal operation, not against
such an exploit. Keep the pod as shipped (non-root, read-only root,
no capabilities, no service account token) and keep the NetworkPolicy,
which still holds when the daemon does not. To get WebKit's sandbox in a
pod, allow user namespaces with a `Localhost` seccomp profile on the
nodes; that stays within the restricted profile.

## Limits

| Flag | Default | |
| --- | --- | --- |
| `--max-sessions` | 8 | sessions per token |
| `--max-pages` | 16 | open pages per token |
| `--max-pages-total` | 32 | open pages in all |
| `--session-lifetime` | 3600 | seconds a remote session lives |
| `--max-concurrent` | 8 | requests in flight per token |
| `--file-quota-mb` | 256 | files per session |

Over a limit: `! POLICY_DENY limit <name>`. Request bodies are capped at
1 MiB (uploads at the file quota). Memory is bounded by the container.

## TLS

The daemon speaks plain HTTP unless given `--tls-cert` and `--tls-key`
(PEM). In a cluster, terminate TLS at the ingress or mesh. It warns at
start when it listens on a non-loopback address without TLS.

## Updates

WebKitGTK security fixes reach the image through Ubuntu's updates. Use a
current image; a browser with known holes is the larger risk here.
