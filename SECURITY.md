# Security Policy

## Supported versions

vibesurfer is pre-1.0; only the latest released version receives security
fixes. Update to the newest release before reporting.

| Version  | Supported |
| -------- | --------- |
| latest   | yes       |
| older    | no        |

## Reporting a vulnerability

Please **do not open a public issue** for security findings.

Report privately via one of:

- GitHub private vulnerability reporting:
  <https://github.com/frane/vibesurfer/security/advisories/new>
- Email: <frane.bandov@gmail.com> (subject line starting with
  `[vibesurfer security]`)

Include a reproduction if you can. You should hear back within a week;
fixes for confirmed issues are released as soon as practical and credited
in the CHANGELOG unless you prefer otherwise.

## Scope notes

By default vibesurfer is a local daemon: it listens only on a local
socket / named pipe that only its user can open, and the attacker is a
web page the agent visits or another local user. Reports about pages
escaping the engine sandbox, other local users reaching the daemon
socket or the on-disk store (`~/.vibesurfer`), or secrets leaking into
logs or audit rows are in scope.

With `vs serve --http` (the container image) it also listens on the
network, and a remote peer is in the threat model too. In scope as
well:

- any request served without a valid bearer token, other than `/health`;
- one token reaching another token's sessions, pages or files;
- a remote session reaching loopback, private, link-local or cloud
  metadata addresses despite the egress policy;
- a remote caller reading or writing a file outside its session
  directory, or running a primitive the remote allowlist refuses.

The threat model and its limits (one deployment is one trust domain
when WebKit's sandbox cannot run) are in
[`docs/design/container.md`](docs/design/container.md).
