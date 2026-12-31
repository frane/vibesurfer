# Changelog

All notable changes to vibesurfer are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the project uses
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.4.0] - 2026-12-30

### Added
- `vs serve --http ADDR`: the daemon over the network, for servers and clusters. One listener, three doors on the same primitives: `POST /v1/render` (a URL in; HTML, text, tree, screenshot, HTTP status out), every MCP tool as `POST /v1/tools/{name}`, MCP over streamable HTTP at `/mcp`, and `POST /v1/wire` for the CLI. Every request needs a bearer token (`VS_TOKEN`, or `--token-file` with one `name:secret` per line, re-read on `SIGHUP`), on loopback too, since the browser shares the host's loopback. Sessions belong to the token that opened it; another token's sessions, pages and files answer `NOT_FOUND`. See `docs/container.md`.
- Egress policy for remote sessions: no loopback, private, CGNAT, link-local or cloud metadata addresses, whatever the URL, redirect or DNS answer. Every connection goes through a per-session proxy that resolves once, checks every address (IPv4-mapped, NAT64, 6to4 and Teredo forms included) and connects only to a checked one; TLS is tunnelled untouched. A refusal fails the load with `? egress_blocked <class> <host> <addr>`. `--egress-allow` / `--egress-deny` adjust it. Local sessions are unchanged.
- `VS_REMOTE=<url>` with `VS_TOKEN`: the CLI and the skill against a remote daemon. Files move with the call: captures, downloads, recordings, traces and HARs land locally; `vs drop` and HAR replay upload first.
- Container image (`Dockerfile`) and Kubernetes manifests (`deploy/k8s`: one replica, restricted Pod Security profile, no service account token, NetworkPolicy refusing the private ranges at the network layer).
- `--sandbox auto|require|off` (Linux): `vs serve` probes bubblewrap before WebKit starts. Where user namespaces are refused (most containers) the daemon died on the first `open`; now it runs WebKit without its sandbox, says so in the log and in `/health`, or with `require` refuses to start.
- Remote callers get limits per token: sessions, pages, requests in flight, session lifetime, file quota (`--max-*` flags).

### Fixed
- `vs inspect eval` with a string result that has a line break (an HTML document has them) ended the reply early at the first blank line, and the rest arrived as the next reply's head. Such a string now goes out JSON-quoted on one line.
- A page whose web content process died answers `! ENGINE_CRASH` on every later call, on all three platforms. Calls failed with whatever the engine call happened to fail with ("eval failed: Unsupported result type").

## [0.3.8] - 2026-12-07

### Fixed
- Windows: opening a page no longer holds up every other call. Starting a page's browser and controller takes seconds on a busy machine, and the engine thread waited it out, so calls on other pages queued behind it: on CI, four pages opening at once stalled a locator for 23 s and timed a test out. An open now finishes between other calls, as on Linux.
- Linux and Windows: opening a page leaves the focus of the other pages alone. The new page took the input focus (on Linux its window took the display's, on Windows the web view moved the native focus to itself), and the element focused in the page that had it got a `blur`, so tests running side by side saw focus they set disappear. Windows pages now count as focused through Chromium's focus emulation instead. Cell `cell_new_page_keeps_focus_in_the_newest_page`.

## [0.3.7] - 2026-12-04

### Fixed
- A video recording survives the page changing size while it records. The first frame fixes the video's size, and a later frame of another size (a blank page, then the loaded one at its viewport) failed the whole recording at once, so `vs record stop` answered with an error and test clients got no file (Linux, where frames are polled). Frames are now cropped or padded to the first one's size.
- `isMobile` emulation sets the right zoom when two layouts of the same page overlap. The screen width is the measured `innerWidth` times the stored zoom, and a second run that measured after the first had set its zoom, but read the zoom from before, laid a 390 px phone out 2462 px wide. Layouts now run one at a time.
- The daemon log's `dispatch end` line reports an error reply as `ok=false` with its code. It logged `ok=true` for every reply that was produced at all, so a refused call looked like a success.

## [0.3.6] - 2026-12-04

### Fixed
- Linux: a `vs_wheel` right after a load waits for the view's next drawn frame, as macOS does since 0.3.5. The wheel could reach a page that had not drawn yet and scroll nothing.
- `vs record stop` keeps trying to capture the page for up to 5 s when a short recording on a busy machine got no frame in (it tried for 1 s), and its error now names why the capture failed instead of only "no frames captured".
- `vs serve --stop` waits up to 30 s for the daemon to exit. A daemon with many live pages took longer than 5 s, and the command reported a failure for a stop that then completed.

## [0.3.5] - 2026-12-04

### Added
- `vs mouse-down` / `vs mouse-up` (wire `vs_mouse_down` / `vs_mouse_up`, MCP `vs_pointer` ops `down` and `up`): press or release one button at a point, with `--button` and `--modifiers`. Moves in between drag with the button held, as Playwright's `mouse.down()`/`mouse.up()`; a held press is `click({delay})`. On macOS the page now reads `buttons` right on moves while a button is held (WebKit read the hardware state, so it was always 0). Cell `cell_mouse_down_holds_until_mouse_up`.
- `vs drag --modifiers shift,ctrl,alt,meta`: the keys are held for the whole drag on all three engines, and the drag events carry them. Cell `cell_drag_holds_its_modifiers`.

### Fixed
- `cargo install vibesurfer` builds again. rustls 0.23.48 deprecates its ring provider, and the deprecation warning failed the build of a fresh install, which resolves the newest rustls.
- `vs_goto` to the page's URL with a new `#fragment` scrolls in place and returns at once, on all three engines. It waited for a load that a fragment navigation never starts and answered `! TIMEOUT`. A goto to the URL the page shows, fragment included, scrolls to the fragment again without a reload, as browsers do; the same URL without a fragment still reloads. Cells `cell_goto_fragment_scrolls_in_place` (also through the intercept proxy) and `cell_open_with_fragment`.
- `vs prompt-form-wait` (MCP `vs_prompt` op `wait`) fills the form in the session its page lives in. A wait from another client, such as the MCP server waiting on a form the CLI made, failed with `NOT_FOUND session`.
- `vs pending list` lists each `vs prompt-form` form as `form <id> <page> pending|submitted <labels>` until a wait collects it. A form whose id was lost could not be found, and once submitted its values were stranded.
- CLI output no longer ends with the wire's blank end-of-response line, so `PAGE=$(vs open URL | tail -1)`, as the skill shows it, gets the page id instead of an empty line.
- A click on a link (or an uncancelled submit) waits up to 5 s for its navigation to start, so it still answers with the new page on a loaded machine. It gave the navigation 150 ms to begin, and under load the reply came back with the old page.
- macOS: a `vs_wheel` right after a load waits for the view's next presentation update. About one in seven such wheels was dropped, because WebKit's scrolling tree was still empty.
- `vs drag` over a draggable element follows the HTML drag-and-drop processing model. The page saw the engine's trusted `dragstart` (cancelled), then `mouseup`, then the whole chain again untrusted, with one `dragover`, a new `DataTransfer` per event (the drop read empty data) and a `drop` whether or not the target accepted. Now the trusted `dragstart` reaches the page uncancelled with one `DataTransfer` for the whole drag, each move fires `drag`, `dragenter`/`dragleave` as the element under the pointer changes and `dragover` on it, the release drops only where the last `dragover` was cancelled (else `dragleave`), and `dragend` reports the effect. Moves, release and click no longer reach the page during a drag. A document-start shim drives it from the native moves on every engine. Cells `cell_html5_drag_follows_the_processing_model`, `cell_html5_drag_leaves_and_skips_a_refusing_target`.
- `vs drop` carries any MIME type (`text/url`, `application/x-...`) in `DataTransfer.items` and `getAsString` as well as `types` and `getData`, and `dragenter`/`dragover` list the types. Capybara reads drops through `items`, which had only the types the OS pasteboard knows. Cell `cell_drop_carries_custom_mime_types`.
- Events sessions: a click on the `<label>` of a file input reaches the input. The file chooser shim cancelled the label's click, so the input and its listeners never got one; it now catches the chooser at the input's own click. Cell `cell_file_chooser_through_a_label_reaches_the_input`.
- macOS: a click on a link, image or draggable element could become a drag and never click. AppKit gave WebKit the hardware cursor's place (`+[NSEvent mouseLocation]`, `-[NSWindow mouseLocationOutsideOfEventStream]`) for the moves it makes up itself, and one made between our press and release moved the pointer to wherever the user's mouse was: a drag for WebKit, which the input shim then ran. Both now answer with vibesurfer's own pointer. Cell `cell_click_on_draggables_stays_a_click` (under CPU load, with 300 ms holds).
- `vs type` returns as soon as the page has every keyup instead of after a fixed 150 ms settle (macOS and Linux), so a short text no longer costs as much as a long one. The wait allows a second plus 100 ms a key (at most 10 s), and a count read that fails under load is read again rather than taken as done. Cell `cell_type_returns_once_keys_land`.
- Intercept sessions on macOS: a form that uploads a file to a loopback server sent an empty body (`Content-Length: 0`). WebKit gives the loopback scheme handler no body when it holds a blob, so a page-side shim now sends the form's bytes ahead and the handler puts them on the form's POST; `fetch` and XHR bodies with a `Blob` or a `FormData` holding a `File` go as bytes. Cell `cell_intercept_uploads_keep_their_body`.
- Intercept sessions on macOS: a redirect from a loopback page dropped the URL fragment (`/r#frag` ending on `/landed`, not `/landed#frag`). A `Location` without a fragment now keeps the request's, as browsers do. Cell `cell_intercept_redirect_keeps_the_fragment`.
- Intercept sessions on macOS: a loopback document without a `Content-Type` (Puma's plain error pages) became a download instead of rendering. Such a document now gets a sniffed type (HTML, text, or binary), as the network path does. Cell `cell_intercept_untyped_document_renders`.
- Intercept proxy: HTTPS responses failed now and then with `received plaintext buffer full` (about 3 in 8 loads of a script from cdnjs). The proxy fed rustls a whole socket read at once, which could decrypt more than rustls holds unread; it now feeds more only once the decrypted bytes are drained.

## [0.3.4] - 2026-12-03

### Changed
- New README demo: a real interactive Claude Code session opens Hacker News, clicks into the top story's comments and reports the top comment, next to vibesurfer's recording of the page it drives. `docs/demo/record.sh` records a new take. The README's token claim is now the measured one from `bench/tokens`.
- The skill's `PAGE=$(vs open URL)` examples take the last line (`| tail -1`): the first is the state token.

### Fixed
- A click (`vs_act` click, key or submit, `vs_click_at`) that follows a link now waits for the navigation it started, up to 5 s, and answers with the new page. It used to return before the navigation began, so a `vs_view` right after still showed the page being left. A click that starts no navigation waits at most 150 ms. Test clients' locator clicks are unchanged. Cell `cell_act_click_on_link_returns_new_page`.
- `vs view P | head` and other early-closing pipes no longer make the client panic on a broken pipe; it exits quietly.
- Every primitive now reports a page that lives in another session as `WRONG_SESSION` naming that session; some (`vs_read`) said `NOT_FOUND`, which hid where the page was.
- A command that names a page but no session now reaches the page's own session instead of failing with `WRONG_SESSION`. An agent's tool calls can each run in a new shell session, so its remembered session was a different one on every call; the CLI now resends to the page's session and keeps it.
- `--token` accepts the token as the envelope prints it, with the leading `@`. Agents copy it that way, and got `bad --token`.
- `vs_capture` with `--scale` or `--clip` (test libraries) no longer computes the `viewport WxH scale=S` row added in 0.3.2: those callers set the image geometry themselves, and the row cost every screenshot an extra page round trip, enough to starve a short screencast of frames on a loaded runner.

## [0.3.3] - 2026-12-02

### Added
- `vs session-open --lean` (MCP `vs_session` `lean`): the session's pages load no images, fonts or media, blocked inside the engine on all three platforms (a WebKit content rule list on macOS, a WebKitGTK content filter on Linux, WebView2 resource filters on Windows). For reading pages: on sharp-search's 61-page bot benchmark, 5 pages at a time, peak memory fell from 4.5 GB to 3.4 GB and the median fetch from 6.3 s to 4.9 s, with the same 47 pages passing. Screenshots show the gaps. Cell `cell_lean_session_blocks_images`.

### Fixed
- macOS: every navigation after a page's first waited about a second (up to ten seconds on some days) before it started, on Macs running Microsoft Defender's endpoint-security and network extensions. The delay followed the executable's name: the same binary run as anything but `vs` started navigations in 3-10 ms. `vs serve` now runs itself through a symlink named `vibesurfer` (`~/.vibesurfer/bin/daemon/vibesurfer`, same binary, same PID). In-page `goto` went from ~1 s to single-digit milliseconds for a local page.

### Changed
- MCP tool definitions shrank from 40 tools and 27,254 characters to 20 tools and about 9,700, a cost every agent pays on every request. Related commands share one tool with an `op`: `vs_session`, `vs_pointer` (move, click, hover, drag, wheel, drop), `vs_prompt` (form, wait, input, confirm, pending_url), `vs_record`, and `vs_open`, `vs_view`, `vs_mark`, `vs_viewport`, `vs_inspect`, `vs_auth` and `vs_status` take over goto, read and extract, annotate, layout, init scripts, cookies, and log and skill. The long how-to moved to the skill. The per-command tool names still work, so agents and saved tool permissions that use them are unaffected; the wire protocol and the CLI are unchanged.

## [0.3.2] - 2026-12-02

### Added
- `vs_capture` adds a `viewport WxH scale=S` row after the path. Divide image pixels by `S` to get the CSS pixels `vs_click_at` and the other coordinate primitives take; the ratio is measured, and it is not always the screen's backing scale. Cell `cell_capture_reports_css_scale`.

### Fixed
- macOS 27: clicking or typing into a text field put the page's window on screen. AppKit's Writing Tools affordance attached a child window to the page window, and adding a child orders the whole group in through paths that skipped vibesurfer's ordering overrides. Writing Tools is now off for pages, the page window takes no child windows, and it is transparent and lets clicks through in case anything else orders it in. Captures and input never used the on-screen window.
- `vs_read` returned the same 200-character cut as the tree. It now returns the whole text of any label the tree cut, up to 100,000 characters, with a marker past that. Cell `cell_read_returns_text_the_tree_cut`.
- `vs_status` kept the URL of the document a page had before a click or a script navigated it. It now reads each live page's URL. Cell `cell_status_url_follows_in_page_navigation`.

## [0.3.1] - 2026-12-02

### Fixed
- A video recording stopped before a single capture got through (a short recording on a busy machine) failed with "no frames captured". `vs record stop` now tries a few more captures first, so the video holds at least the page as it is.

## [0.3.0] - 2026-12-01

Test clients (testsurfer for Node, and its Rust port) now run their locators, waits, assertions, page events, emulation, API requests, clock, aria snapshots, HAR and traces in the daemon, so every client behaves alike and stays small.

### Added
- The page engine that resolves Playwright-style locators now lives in vibesurfer (`engine/`, embedded in the daemon), and two primitives drive it: `vs_engine` runs one call into it, and `vs_locate` runs a locator request and, with `wait`, retries it in the daemon until the element is attached, visible, enabled and not covered, more than one matches, a locator handler's overlay appears, or time runs out. Chains continue into cross-origin frames. Clients need one round trip per action instead of one per attempt: testsurfer's bench suite took 284-300 ms on it against 526-537 ms before, on the same machine. CLI `vs engine` and `vs locate`; flag `locate`; spec in docs/PRIMITIVES.md 19c and ADR 0009. Cells `cell_locate_*`, `cell_engine_awaits_promises_and_reports_errors`.
- Web-first assertions in the daemon: `vs_locate` op `expect` reads the element, judges the value in the page (text, regex, lists, attributes, checked state, classes, counts, viewport ratio, JS properties), and the daemon polls until the assertion holds; a timeout returns the last reading for the message.
- Page events for test clients: `vs_session_open --events` (or `vs_events on`) gives a session's pages the page shims, which moved from testsurfer to `engine/shims`, and the daemon drains what they record (console messages, page errors, the document lifecycle, binding calls, WebSocket, worker and file chooser events) onto the `vs_net_poll` stream as `ev` lines, and each file a page saves as a `download` line. A client reads one stream and never polls a page. A session without the proxy gets a stream of its own (page events, popups, dialogs, downloads), and `vs_events sync <token>` takes every page queue at once and then queues a marker, so a client knows it has every event raised before it asked. Cells `cell_page_events_reach_the_session_stream`, `cell_page_events_without_the_proxy`, `cell_page_downloads_reach_the_session_stream`, `cell_events_sync_follows_the_events_before_it`.
- `--css` on `vs_move_to`, `vs_click_at`, `vs_hover_at`, `vs_drag` and `vs_wheel`: the points are CSS px of the page, scaled by its `isMobile` zoom. Cell `cell_click_at_css_scales_by_the_mobile_zoom`.
- Clicks in one call: `vs_locate` with `click` waits for the element, clicks with native input, settles focus, and repeats a click a re-render swallowed. Cell `cell_locate_clicks_the_point_it_finds`.
- `vs_emulate` (CLI `vs emulate`): Playwright's context options as session options. User agent, locale, time zone, touch, geolocation, permissions and the online state apply in the page from each document's start; the User-Agent and Accept-Language headers, extra headers, HTTP credentials, offline failures, and JavaScript off or CSP bypass are done by the intercept proxy, so a client needs no route round trip for them. Media features (`page.emulateMedia`) apply per session or, with `--page`, per page, stylesheets from other origins included (the daemon adopts a readable copy); `isMobile` lays pages out by their viewport tag. A session without the proxy gets the page side alone and refuses the options that have none. Flag `emulate`; spec in docs/PRIMITIVES.md 19d. Cells `cell_emulate_sets_page_and_request_options`, `cell_emulate_is_mobile_follows_the_viewport_tag`, `cell_emulate_media_reaches_a_cross_origin_sheet`, `cell_emulate_without_the_proxy_is_page_side`.
- `vs_request` (CLI `vs request`): HTTP from the daemon for test clients' API requests. It follows redirects as Playwright does (past `maxRedirects` is an error) and keeps cookies in the session's jar (shared with its pages both ways) or in a named in-memory jar. Flag `request`; spec in docs/PRIMITIVES.md 19e. Cells `cell_request_follows_redirects_with_a_jar`, `cell_request_redirect_limit`.
- `vs_clock` (CLI `vs clock`): Playwright's Clock (fake `Date`, timers, animation frames, `performance.now`) for the session's pages or one page, kept across navigations; the page script moved from testsurfer. Flag `clock`; spec in docs/PRIMITIVES.md 19f. Cell `cell_clock_drives_date_and_timers`.
- `vs_capture --scale=<dpr>|device --clip=x,y,w,h`: screenshots at the page's device scale, cropped to a CSS-px box, done in the daemon (test clients decoded and resized the PNG themselves). Cell `cell_capture_scales_and_clips`.
- `vs_aria` (CLI `vs aria`): the page's or an element's accessibility subtree as template text, and a template matched against it with retries (Playwright's `ariaSnapshot` and `toMatchAriaSnapshot`), moved from testsurfer. Flag `aria`; spec in docs/PRIMITIVES.md 19g. Cell `cell_aria_renders_and_matches`.
- `vs_net_har` (CLI `vs net har`): the proxy records a session's exchanges to a HAR (or a `.zip` with the bodies beside it) and answers requests from one, before any route (Playwright's `recordHar` and `routeFromHAR`). Flag `har`. Cell `cell_har_records_and_replays`.
- `vs_trace` (CLI `vs trace`): Playwright traces recorded in the daemon. Every action primitive becomes a named call with a screenshot after it, the proxy keeps the network, the events pump the console messages, and `stop` writes the trace viewer's zip (`chunk` writes one and goes on). A client that knows its API calls marks them with `call`/`end` instead, and `--snapshots` adds the DOM before and after each. Flag `trace`; spec in docs/PRIMITIVES.md 19h. Cells `cell_trace_records_actions_screenshots_and_network`, `cell_trace_client_calls_snapshots_console_and_chunks`.

### Fixed
- An aborted request on macOS (route abort, or a proxy failure) no longer looks like a response to a same-origin `fetch`: the abort sent a `200` head before closing, and `fetch` resolves on the head, so only reading the body failed. It now sends a redirect back to the proxy, which drops it, and `fetch` rejects. Cross-origin fetches hid this, since CORS rejected the `200`.
- A navigation that fails (unreachable host, offline, an aborted document) is an error on Linux and Windows too, as on macOS. WebKitGTK ends a failed load with `Finished` after `load-failed`, and that overwrote the failure; WebView2's completion status was not read. A navigation that turns into a download, that another navigation replaces, or that got an HTTP error page, still succeeds.
- `vs serve --stop` returns once the daemon process has exited, not only once its socket is gone, and an auto-spawn that loses the instance lock to a daemon on its way out starts another. Commands run right after a stop could wait out the 60 s start budget and fail.

## [0.2.22] - 2026-11-27

### Changed
- Linux: with Xvfb installed, the daemon runs page windows on an X display of its own. On the host display they showed on the user's screen, trusted input moved the user's pointer, and on any monitor too small for several 1600x1000 page tiles the windows stacked at one spot, where pages took each other's clicks and hover. The private display is sized for 25 tiles (`VS_XVFB_SCREEN=WxH` to change; about 150 MB, since Xvfb allocates it up front), needs no `DISPLAY`, and gives pure Wayland sessions trusted input without portal consent. It exits with the daemon, also when the daemon is killed. `VS_DISPLAY=host`, or no Xvfb, keeps the host display. The Linux engine job now runs every cell under a 1280x1024 host screen, so `cell_pages_keep_their_own_hover` holds on it.

### Fixed
- `vs auth webauthn` works on Linux and Windows. It returned `ENGINE_UNSUPPORTED` there; the virtual authenticator is now added as a document-start script on every engine, and its test runs on all three.
- Windows: closing a page destroys its hidden host window. Every closed page, and every page that failed to open, left one behind for the daemon's lifetime. Each page now owns its window. Unit test `closing_pages_leaves_no_host_window`, run by the Windows engine-tests job.
- Windows: no WebView2 call waits forever any more. `open`, `goto`, scripts, DevTools calls, cookies and captures waited for their completion with no deadline, so one that never came (a server that accepts and never answers was enough) stopped the daemon's main thread and every later call queued behind it. Navigation now has the 15 s budget macOS and Linux use (`VS_NAV_BUDGET_MS`), with a page that has started loading counted as open, as on macOS; starting the browser has 45 s, other calls 30 s. Unit test `open_on_a_server_that_never_answers_times_out`.
- Windows: every script run leaked a copy of its source (the `view` snapshot script each time), and so did each `goto` URL and prompt answer. Strings passed to WebView2 are now freed.
- Windows: `open` created a new WebView2 environment for every page. Pages now share one (a proxied session keeps its own, released when the session closes), so an open no longer pays to set up the browser again. With several test files opening pages at once this was the difference between a goto taking under a second and 26s. Unit test `pages_share_one_environment`.
- macOS: an intercept page lost its viewport when `goto` moved it between a loopback host and a named one. That move swaps the page's web view (see the loopback scheme handler), and the new view took the size of its host window, so a page set to 500x500 laid out at the screen's size. The new view now keeps the old one's frame and zoom. Playwright's `should return bounding box` spec failed on it most runs. Cell `cell_viewport_survives_a_goto_between_loopback_and_named_hosts`.
- Linux and Windows: `vs serve --stop` stopped nothing. It checked the instance lock first, found the running daemon holding it, and exited with "already running". Cell `cell_serve_stop_stops_the_daemon`.
- A daemon started by `vs` logged nowhere, and `vs` gave up on it after 10s. A cold start on a CI runner took longer, and a daemon that crashed at start left no trace. Its stderr now goes to `~/.vibesurfer/daemon.log`; `vs` waits for it while it runs (up to 60s) and, if it exits with an error, fails at once with the end of the log. Test `auto_spawn_reports_a_daemon_that_dies`.

## [0.2.21] - 2026-11-26

### Added
- MCP tools `vs_net` (poll, route, continue, fulfill, abort, fetch, body, dialog), `vs_inspect` (eval, response, dom, console and the rest, `frame` for subframes) and `vs_init_script`, and `zoom` on `vs_viewport`. An MCP agent could open an intercept or popups session but had no way to use it. A unit test now fails when a CLI command has no MCP tool.
- `server.json` and the npm package's `mcpName`, for the official MCP registry.

### Changed
- Linux and Windows: `vs act click` on a ref is a native click (`isTrusted = true`), as on macOS, through the same input path as `vs click-at`. It was a JS `click()`, which trust-checking pages and widgets ignore. Linux without a working input path (pure Wayland, no portal consent) keeps the JS click. Cell `cell_act_click_is_trusted` now runs on every engine.
- The README is short; install, usage and stealth detail moved to `docs/install.md`, `docs/usage.md` and `docs/stealth.md`.

### Fixed
- `vs net dialog` on a dialog that was no longer open (already answered, or dismissed after 10 s) reported success though the page never got the answer. It is now `NOT_FOUND`.
- Several `vs` calls at once on a home with no daemon each spawned one, and a later daemon took over the socket of an earlier one, stranding the clients already connected to it (a cold parallel test run failed a third of its tests). `vs serve` now holds a lock next to the socket for its lifetime; a second one exits and leaves the first one's socket and PID file alone. Cell `cell_second_daemon_leaves_the_first_alone`.
- `vs drop`: a handler that read a dropped string after an `await` could get an empty string when WebKit had garbage-collected the `DataTransfer` wrapper in between. The drop's data is now held with the wrapper.

### Changed
- Building from source needs Rust 1.89 (was 1.85).

## [0.2.20] - 2026-11-24

### Fixed
- Linux (and any engine whose network stack asks a proxy for `ws://` URLs): WebSockets in intercept sessions failed; the proxy now forwards a handshake asked as `GET ws://…` or `wss://…`. Cell `cell_intercept_passes_websockets`, on a named host and on loopback.
- macOS before 26: cookies a loopback page's responses set never reached the jar (`setCookies:` is macOS 26+); they are stored one at a time. The Mac engine tests now run on macOS 15 as well as the latest.
- macOS: an action whose script opens a dialog no longer times out while the dialog waits for its answer; the eval budget leaves out the time a dialog is up. A script returning something other than a string no longer crashes the daemon.

## [0.2.19] - 2026-11-24

### Added
- macOS: intercept sessions see pages served from `localhost`, `127.0.0.1` or `::1`. WebKit sends loopback around any proxy whatever its configuration, so a page on a loopback host gets a web view whose `http`/`https` loads go through a `WKURLSchemeHandler` that hands them to the session's proxy. It keeps the jar in step (a `Cookie` header from `WKHTTPCookieStore`, every `Set-Cookie` written back before WebKit sees the response), reports redirects so the page lands on the final URL, captures downloads, and fails aborted requests as network errors. A navigation between a loopback host and any other swaps the page's web view (same window, data store, scripts and delegate). Service workers do not control loopback pages on macOS. Cells `cell_intercept_loopback_by_engine`, `cell_intercept_loopback_cookies_and_redirects`; the fulfill, abort and download cells run on both kinds of host.
- `vs wheel <PAGE> <X> <Y> <DX> <DY>` (`wh`): a trusted wheel turn at a point. macOS posts a pixel-unit `CGEvent` scroll; Windows sends `SendMouseInput` wheel events; Linux sends one XTest wheel click and has WebKit's scroll handler take it as the whole turn, so the page sees the exact delta (the RemoteDesktop portal path sends axis events). Cell `cell_wheel_scrolls_what_is_under_the_pointer`.
- `vs cookies <PAGE> list|set|clear` (`ck`): the page's jar, HttpOnly cookies included, as one JSON line. Cell `cell_cookies_list_set_clear`.
- `vs click-at --button left|right|middle --count 1..3 --modifiers shift,ctrl,alt,meta`: right, middle, double and modified clicks as native events (`NSEvent`/`CGEvent`, XTest buttons and keys, DevTools input on Windows), with `detail` and the modifier flags set. Linux and Windows show no native context menu, which used to take the next click. Cell `cell_click_variants_are_trusted`.
- `vs viewport <PAGE> keep --zoom Z`: page zoom on all three engines; the page lays out `width / Z` CSS px wide, as a mobile browser fits a wide layout to the screen. Cell `cell_viewport_zoom_lays_out_wider`.
- `vs session-open --intercept --ignore-https-errors`: the proxy accepts any upstream certificate (self-signed dev servers). Cell `cell_intercept_ignore_https_errors`.
- Intercept sessions report the responses a service worker builds or takes from its cache (`sw <base64 JSON>` on `vs net poll`): the proxy puts a small prelude in front of worker scripts. Worker scripts get one that runs code on request and passes console messages on. Cell `cell_intercept_reports_service_worker_responses`.
- A page whose web content process dies is reported as `crash <page>` on `vs net poll` (`--popups` sessions), on all three engines. Cell `cell_crash_is_reported`.
- `vs record start --format webm`: VP8 in WebM, the format Playwright writes, encoded with libvpx. Release binaries link libvpx statically; building from source needs libvpx and clang (`brew install libvpx`, `apt install libvpx-dev libclang-dev`). MP4 stays the default. Cell `cell_record_formats`.
- `vs drop <PAGE> <X> <Y> --file PATH --data MIME=VALUE` (MCP `vs_drop`): files and strings dropped from another application as native input, so the page sees trusted `dragenter`, `dragover` and `drop` and real files. macOS feeds WebKit's drag-destination methods a pasteboard; Windows uses the composition controller's `DragEnter`/`DragOver`/`Drop` with a shell data object; Linux on X11 runs the XDND protocol as the drag source. MIME types the OS pasteboard has no slot for travel with the drop by script. A pure Wayland session has no protocol for an outside drag and reports `UNSUPPORTED`. Cell `cell_drop_is_native`.
- vs-record generates its libvpx bindings with current bindgen; the libvpx-sys crate's older bindgen produced an empty encoder config against newer libclang.
- macOS shows no native context menu either, so a right-click can't stall the main thread in AppKit's menu loop.

### Fixed
- macOS wheel input at a point on the view's edge reached nothing.

## [0.2.18] - 2026-11-23

### Added
- Linux: every page has its own pointer, as every Playwright page does. X has one pointer and one stacking order, and XTest input goes by screen position, so pages open at once took each other's clicks and hover state, and a page could open already hovered. On a display large enough for several (the CI Xvfb is 8016x5016, room for 24; the tile at the origin stays free for windows still loading), each page window gets a 1600x1000 screen tile; each page gets an XInput2 master pointer of its own (`vs-ptr-<k>`, claimed through the `VS_PTR_<k>` selection and reused across daemons, never removed: removing a master device while GTK runs crashes it), parked off its window when the page opens; input finds the window by its title (`vs-page-<pid>-<n>`, cached) and puts it back into its tile if GTK moved it. Typing goes through the core keyboard (GTK takes keys from it only), whose pointer is parked past every tile afterwards. On a smaller display the windows stay at the origin and input raises its window first. Cell `cell_pages_keep_their_own_hover`.
- Linux: `--popups` sessions get real popups and JavaScript dialogs, as on macOS. A `target="_blank"` link or form, or `window.open()`, opens a page of its own on a related web view (same network session and web process, so `window.opener` works), reported as `page <opener> <page> <url>` on `vs net poll` before its first request; `window.close()` reports `close <page>` and releases it; `alert`/`confirm`/`prompt` are reported as `dialog` lines and held for `vs net dialog`, or dismissed after 10 s. Pages without the flag still load new windows in place and dismiss dialogs. `cell_popups_open_their_own_page` and `cell_dialogs_wait_for_an_answer` now run on Linux.
- Linux: `vs inspect <PAGE> eval <EXPR> --frame=<URL|#N>` evaluates in a subframe, cross-origin ones included. WebKitGTK evaluates in the main frame only, so every subframe runs an agent: a document-start user script in an isolated world of its own (the page's CSP does not apply there) that keeps one message to the engine pending; the reply is the code to run. `cell_inspect_eval_in_cross_origin_frame` now runs on Linux.
- Windows: the same three. A `--popups` session's new window is a page of its own: a composition controller in the opener's environment and profile, created under a deferral of `NewWindowRequested` and handed back with `SetNewWindow`, so `window.opener` works; `WindowCloseRequested` reports `close`. Dialogs go through `ScriptDialogOpening` (default dialogs off): held for `vs net dialog` with a deferral, answered by a Win32 timer, or dismissed after 10 s; in a page without the flag they are dismissed at once. `vs inspect eval --frame` runs the frame's own `ExecuteScript` (`FrameCreated`, URL from the frame's `NavigationStarting`). All three cells now run on macOS, Linux and Windows.

### Fixed
- `vs auth webauthn` (macOS): the virtual authenticator's `create()` and `get()` were set on the `navigator.credentials` object only. WebKit can collect that wrapper and hand out a fresh one without them, so now and then the page reached the native authenticator and failed with `NotAllowedError`; on macOS 27 it did most of the time. They are now defined on `CredentialsContainer.prototype` as well. This was the intermittent `cell_auth_webauthn_virtual_authenticator` failure.
- `vs drag` over a draggable element (Linux, Windows): trusted `dragstart` events are now cancelled on every engine, as they already were on macOS. On Linux GTK started its own drag after `vs drag` had released the button, and that drag took the next button release on the display, so a later click on any page lost its mouse-up (a checkbox clicked twice stayed checked).
- Windows: popups no longer hang while their scripts are registered, and pages make no SmartScreen lookups (Edge's own requests showed up among the page's in intercept sessions).

### Changed
- Linux: the daemon serves other pages while a new page's first load runs. A new web view's web process takes about 70 ms to start, during which the engine thread used to wait and every other page's call queued behind it. The testsurfer lab runs in 12 s instead of 15. New windows show at the screen's origin until they move to their tile, so no page keeps that tile: a page there could take a click meant for it on the window opening on top. A 5x5 tile screen now holds 24 pages.
- Engine waits end when they are due. On macOS the run loop was pumped in fixed 50 ms slices that only ended early when some source fired, so a 2 ms settle could take 50 ms; every click paid about 60 ms for it. Slices now stop at the deadline: a robotic `click-at` takes about 10 ms instead of 65, and a navigation about 25 ms instead of 75. On Linux the loop slept 10 ms whenever nothing was ready, which delayed every eval result and event; it now blocks on the main context until a source fires or the slice ends. Robotic clicks on Linux settle 2 ms and 6 ms (they slept 15 and 30 in every mode).
## [0.2.17] - 2026-11-23

### Fixed
- Linux: with several pages open, `click-at`, `drag`, `move-to`, `hover-at` and `type` reached whichever page's window was on top, not the page they named. Every host window sits at the screen origin and XTest input goes by position, so the newest window took it. Each host window is now titled `vs-page-<n>`, and the input path raises the named page's window before dispatching. Cell `cell_click_at_reaches_its_page_under_another`.

## [0.2.16] - 2026-11-23

### Added
- `vs inspect <PAGE> response` (`i <PAGE> res`, wire `vs_inspect response`) reports the HTTP response of the page's last main-frame navigation: `url=` (after redirects), `status=`, `status_text=`, then one `h <name>: <value>` line per header with lower-cased names. The body is `none` for `data:`, `about:blank`, `file:` or a failed load. Page script cannot read the status, so each engine records it: `decidePolicyForNavigationResponse` on macOS, `load-changed` at commit on Linux, `NavigationCompleted` plus `WebResourceResponseReceived` on Windows. macOS folds repeated headers into one comma-joined value and has no server reason phrase, so the standard one is used there and on Linux. Fixture routes `/missing` and `/redirect-static`; cell `cell_inspect_response`.
- `vs session-open --isolated` (wire flag `isolated`, MCP `vs_session_open` `isolated: true`) opens a session with its own in-memory cookie and storage jar: cookies, localStorage and IndexedDB are shared by that session's pages and seen by no other session, isolated or not. The jar is discarded when the session closes. The flag is stored on the session row, so after a daemon restart rebuilt pages are still isolated, but their storage starts empty. `vs status` marks such sessions `isolated`. `vs auth save/load` read and write the page's own jar. macOS uses one `WKWebsiteDataStore.nonPersistentDataStore()` per session, Linux one ephemeral `NetworkSession`, Windows an InPrivate profile named after the session. Default sessions are unchanged. Cells in `m6/isolation.rs`.
- `vs session-open --intercept` (wire flag `intercept`, MCP `vs_session_open` `intercept: true`) routes a session's pages through a per-session HTTP proxy in the daemon, so every request is visible and routable: documents, iframes, scripts, stylesheets, images, fetch and XHR, each redirect hop separately. It implies a private jar, as `--isolated`. New primitives, CLI `vs net <sub>`: `vs_net_poll [--wait-ms=N]` drains `req`/`res`/`fin`/`fail` event lines with `h <name>: <value>` header lines; `vs_net_route on|off` holds every request until `vs_net_continue <id>` (optional `--url`, `--method`, `--headers`, `--body-b64`), `vs_net_fulfill <id>` (`--status`, `--headers`, `--body-b64`) or `vs_net_abort <id> [--error]`, and continues it after 30 s without a decision; `vs_net_fetch <id>` performs a held request and returns the response without delivering it; `vs_net_body <id>` returns a delivered response body (newest 16 MiB kept). macOS sets `WKWebsiteDataStore.proxyConfigurations` (an HTTP CONNECT proxy, macOS 14+), Linux the network session's proxy settings, Windows `--proxy-server` with `<-loopback>` on a per-session environment. WebKit on macOS never proxies `127.0.0.1` or `localhost`; use a `*.localhost` name, which the proxy resolves to loopback. `vs status` marks such sessions `intercept`. Fixture route `/echo-headers`; cells in `m6/net.rs`.
- Intercept sessions see https too. The proxy answers the browser's TLS inside `CONNECT` with a per-host leaf from a daemon CA (`~/.vibesurfer/intercept-ca.pem` and `intercept-ca.key`, made on first use, key 0600), offers only http/1.1, and records, holds, fulfills, aborts, continues and fetches https requests like plain ones, with `https://` URLs. A fulfilled request never touches upstream, so a page can fetch a host that does not exist. Upstream TLS is verified against the Mozilla roots plus `VS_INTERCEPT_EXTRA_ROOTS` (a PEM file); a failure is `fail <id> tls: ...`. Engines trust the CA for intercept sessions only: macOS answers the navigation delegate's server-trust challenge with the CA as an extra anchor (subresources get the challenge too), Linux sets `TLSErrorsPolicy::Ignore` on the session's network session, Windows passes `--ignore-certificate-errors-spki-list` and allows `ServerCertificateErrorDetected`. WebSocket upgrades over TLS are piped. New dependencies: rustls (ring), rcgen, webpki-roots. Cells `cell_intercept_fulfills_https_without_upstream`, `cell_intercept_records_a_real_https_response`.
- `vs session-open --popups` (wire flag `popups`, MCP `vs_session_open` `popups: true`) gives a session real popup windows: a `target="_blank"` link or form, or `window.open()`, opens a new page in the session, with `window.opener` set where the page asked for one, and the clicked page stays where it was. `vs status` lists the popup like any page. A page that calls `window.close()` is closed and leaves the session. An `--intercept` session also gets `page <opener> <page> <url>` and `close <page>` lines on `vs net poll`; the proxy holds a main-frame navigation until the daemon has taken in every popup the engine reported, so a popup's `page` line comes before its first request. Without the flag, new windows still load in place. macOS only for now: the engine builds the window in the UI delegate's `createWebView` and reports it on a thread-safe feed, so the daemon adopts it while the click that opened it is still running; WebKitGTK and WebView2 keep loading in place. The flag is stored on the session row (migration `0004_session_popups`). Cell `cell_popups_open_their_own_page`.
- JavaScript dialogs in `--popups` sessions. `alert()`, `confirm()` and `prompt()` are reported as `dialog <page> <id> <kind> <message-b64> <default-b64>` on `vs net poll` (intercept sessions) and held until `vs net dialog <id> accept|dismiss [--text T]` (wire `vs_net_dialog`); an accepted prompt with no text gets its default. A dialog nobody answers is dismissed after 10 s; one in a session with no event stream is dismissed at once, as before. The page's script is blocked meanwhile, often inside the click that opened the dialog, so the answer travels through the engine's thread-safe feed and a main-run-loop timer applies it within that wait; the click returns after the answer. macOS only; the other engines keep dismissing dialogs. Fixture `dialogs.html`; cell `cell_dialogs_wait_for_an_answer`.
- `vs inspect <PAGE> eval <EXPR> --frame=<URL>` (wire flag `frame`) evaluates in one subframe, cross-origin ones included, which the page's own script cannot reach. `--frame=#N` picks the Nth subframe, newest first. macOS reports every subframe through a document-start script message, whose `WKFrameInfo` is what `evaluateJavaScript:inFrame:inContentWorld:` takes. An unknown frame is `! NOT_FOUND frame=<URL>`; Linux and Windows answer `! ENGINE_UNSUPPORTED`. Fixture `frame-xo.html`; cell `cell_inspect_eval_in_cross_origin_frame`.
- `vs goto <PAGE> <URL> --html <FILE>` (wire flag `html`, base64) loads that HTML as the page's document under URL instead of fetching it: the document has URL's address and origin, nothing is requested and no response headers apply. A test runner uses it to serve a routed main document for a host the intercept proxy cannot see, such as `localhost` on macOS. `loadHTMLString:baseURL:` on macOS, `load_html` on Linux; Windows answers `! ENGINE_UNSUPPORTED`.

### Changed
- Refs are no longer written into the page as `data-vs-ref` attributes. The walker keeps them in its own maps (element to ref, ref to element), so a page's markup, `outerHTML`, attribute selectors and mutation observers never see them, and a page cannot read or forge one. `window.__vsRefOf(el)` gives an element's ref to scripts that need it. Cell `cell_refs_stay_out_of_the_markup`.

### Fixed
- Intercept proxy: one request per browser connection. WebKit retried a request whose reused connection closed without a response, so `vs net abort` turned into a second attempt that went through.
- `vs net abort` is final on macOS. CFNetwork retried an aborted idempotent request once even on a fresh connection, and the retry got the next decision, so an aborted fetch succeeded. The proxy now answers an aborted request with a response that promises a body and closes before sending it, an error CFNetwork reports without retrying. A held request the page gives up on (aborted fetch, removed frame, navigation away) is dropped as `fail <id> cancelled`, and a late decision for it gets `NOT_FOUND`. Cell `cell_intercept_abort_is_not_retried` (three equal fetches, continue/abort/continue, over http and https).
- Linux: pointer input lands after `vs viewport`. A viewport smaller than the 1280x800 host window left the web view centered in it, while `click-at`, `move-to` and `drag` assumed it sat at the window's top-left, so they missed by the gap. The view is now pinned to the window's top-left. Cell `cell_click_at_lands_after_viewport_resize`.
- `npx vibesurfer` installs on Windows under Git Bash, as on GitHub's Windows runners. The launcher unpacked the release zip with whatever `tar` came first on the PATH; there that is GNU tar, which reads the `C:` in the archive path as a remote host and fails with `Cannot connect to C: resolve failed`. It now runs the system bsdtar (`System32\tar.exe`).
- `vs move-to` and `vs hover-at` hover on macOS. The trusted mouse moves went to `-[WKWebView mouseMoved:]`, which never reaches the page, so there was no `mousemove`/`mouseover`/`mouseenter` and `:hover` never matched; clicks and drags were unaffected. Moves now go to the owner of WebKit's tracking area, the object AppKit messages for a real cursor. The lead-in moves before `click-at` and ref clicks take the same path. Fixture `hover.html`; cell `cell_move_to_hovers_with_trusted_events`.

## [0.2.15] - 2026-11-20

### Added
- `vs init-script <PAGE> <SOURCE|@FILE>` (wire `vs_init_script`) runs a script at document start in every frame of every later document in the page, before the page's own scripts, like Playwright's `addInitScript`. Page CSP does not apply to it. The current document is not touched. The daemon keeps the page's scripts and installs them again when it rebuilds a dormant page, before that page loads. Cells `cell_init_script_runs_at_document_start` and `cell_init_script_ignores_page_csp`.
- Same-origin iframes are part of the tree. Their content appears as the `ifr` node's children with ordinary refs; `act`, `layout`, `click-at` and the macOS native click reach them, with rects offset by the frame's position and border so coordinates land in the right place. A change inside a frame invalidates the cached view. Action scripts bind DOM constructors to the element's own window, so fills on framework-controlled inputs work inside frames. Cross-origin frames stay leaves carrying their URL. Fixtures `frames.html`, `frame-inner.html`; cell `cell_same_origin_frame_is_in_the_tree`.
- `vs socket` prints the address a client in another language connects to: the socket path on Unix, the named pipe on Windows, whose name is a hash of the path.

### Fixed
- The view no longer goes stale after `document.open()`. The walker caches its result until a MutationObserver sees a change, and `document.open()` replaces the document while keeping the window, so the observer stayed on the old root: after the first walk of the rewritten page, clicks and fills changed the page but `vs view` kept returning the first result. The observer now re-attaches when the root element changes. Cell `cell_view_tracks_a_rewritten_document`.

## [0.2.14] - 2026-11-19

### Fixed
- `vs download` catches files the server sends as attachments. An export button whose form POST answers with `Content-Disposition: attachment`, the same POST aimed at a hidden iframe, or a link to a file the engine cannot render never reaches page script, so the capture shim never saw it, and with no download handler WebKit cancelled the response. `vs download` timed out and `--list` was empty. Each engine now turns such a response into a native download (WKDownload on macOS, the WebKitGTK download API on Linux, `DownloadStarting` on WebView2), writes it to a temp file, and puts the bytes in a buffer that `vs download` drains together with the shim's. The page stays where it was, and a `goto` to an attachment URL returns ok. WebView2 no longer drops such files in the user's Downloads folder. Seen on Scopus "Export to RIS". Cells `cell_download_captures_form_post_attachment` and `cell_download_captures_iframe_attachment`. (Reported via `#vibesurfer`, 01M7TG.)
- A save made with `a.dispatchEvent(new MouseEvent('click'))` on a detached anchor, the FileSaver.js pattern, is captured. Cell `cell_download_captures_dispatched_click`.
- A click that re-renders a large subtree returns the full tree, not a delta twice its size. Re-created elements get fresh refs, so the delta removed and re-added every node; on the Scopus results page one click cost about 25k tokens. When a delta is over 2 KB and longer than the tree, the full tree is sent instead, which is also a valid re-baseline.

## [0.2.13] - 2026-11-19

### Fixed
- A click no longer waits 250ms for a new window that is not coming. 0.2.10 made every click, submit and Enter pump for up to 250ms in case a `target="_blank"` link or `window.open` had asked for a window, because that request can arrive after the click returns; ordinary clicks paid the whole wait, and a four-click flow got a second slower. The document-start shim now flags a blank-target link or form, `form.submit()` with a target, and `window.open`, and the engine reads that flag after the click (one eval) and waits only when it is set, for up to 1s. Measured by the testsurfer benchmark on a GitHub macOS runner.
- `vs serve` exits on SIGTERM (and `vs serve --stop`) again. Since 0.2.7 the session reaper's thread held a strong handle to the daemon, so after the server stopped the engine channel never closed and the main run loop waited forever; the daemon needed `kill -9`, which skips the engine teardown and orphans each open page's web-content process. The reaper now holds a weak handle. The m6 harness stops each daemon with SIGTERM and falls back to SIGKILL after 3s, so every cell since 0.2.7 paid that wait and leaked its render processes, which is most of why the Mac engine job went from ~14 to ~30 minutes. Cell `cell_sigterm_stops_the_daemon`.

## [0.2.12] - 2026-11-19

### Added
- The tree carries `level=N` on headings (h1-h6 or `aria-level`), `checked=1` on a checked checkbox or radio, and `lbl=<text>` on a form field labelled by a `<label>` (for or wrapping) or `aria-labelledby`. A field's node label stays its value, which is what an agent reads to see what was typed; the label text was not in the tree at all, and a checkbox showed only its value (`on`). A client can now filter headings by level, assert checked state, and find a field by its label without an eval. Cell `cell_view_heading_level_and_checked`.

## [0.2.11] - 2026-11-19

### Fixed
- `vs view` no longer fails with `invalid snapshot json: unexpected end of hex escape`. Labels are capped at 200 UTF-16 units, and a cap that fell inside an emoji left half a surrogate pair; a page string can carry a lone surrogate as well. `JSON.stringify` escapes a lone surrogate and serde_json rejects the escape, so the whole view failed. The walker now replaces a lone surrogate with U+FFFD before serializing. Seen on a ScienceDirect article page. Fixture `surrogate.html`, cell `cell_view_survives_lone_surrogates`.
- `vs prompt-form-wait <FORM>` (alias `pfw`) is listed in `--help`. It was hidden as MCP-only, so a CLI agent whose `prompt-form` wait timed out, or that used `--no-wait`, had no documented way to park again on the same form. The timeout message names the command.

## [0.2.10] - 2026-11-18

### Fixed
- A `target="_blank"` link or form, or `window.open()`, now navigates. The headless page has no second window: WebKit on macOS and WebKitGTK on Linux dropped the navigation, so the click returned ok and the tree did not change, and WebView2 on Windows opened a separate popup the agent could not address. ScienceDirect's institution login is a blank-target form, so an agent could not sign in through it. Each engine now parks the request, and the `act`, `click-at` or `type` call that caused it loads it in the same page and returns after that navigation. The WebKit engines keep method and body; WebView2 exposes only the URL, so a POSTed form arrives as a GET on Windows (`docs/known-issues.md`). A popup the page opens on its own is not followed by the next unrelated click. Fixture `popup.html`, cell `cell_new_window_navigation_loads_in_place`.

## [0.2.9] - 2026-11-12

### Fixed
- A trusted drag or click on a draggable element no longer hangs the macOS daemon or puts a window on the user's screen. A synthesized `mouseDown:` plus `mouseDragged:` over a link, an image, `draggable="true"` or a React Flow node can make WebKit start a real system drag (seen on macOS 26 and 27). The window server then showed a drag window over the desktop, the session waited for a hardware mouse-up that never came, and every later vs call hung. A document-start script now cancels every trusted `dragstart`, which stops WebKit before it starts the drag on every version; nobody uses this web view by hand, so every trusted drag there came from vs. As a backstop the web view refuses a drag session that starts anyway, and ends WebKit's drag state on the synthesized mouse-up. The HTML5 chain from `vs drag` is untrusted and delivers the drop as before. The headless host window also refuses to be ordered on screen: it reports itself visible to keep timers running, and AppKit had taken that at its word. Fixture `native-drag.html`, cell `cell_drag_native_draggable_does_not_wedge`. (Reported via `#vibesurfer`, 01M75J1S and 01M75X.)
- `cargo install vibesurfer` builds again. interprocess 2.4.8 deprecated `Stream::split`, which the daemon used, and a fresh resolution under `-D warnings` failed. The connection handler now reads and writes through `&Stream`.

## [0.2.8] - 2026-09-24

### Fixed
- `vs open` no longer spends its 15s navigation budget on spawning the web-content process. A cold `WKWebView` — the first open after the daemon starts, or the first open after idle pages have starved the process pool — can take longer than that just to launch, and the call came back `! TIMEOUT 15000ms open` for a navigation that had not begun. The process now has 45s to accept the load, and the 15s clock starts at provisional navigation. A document that has committed is returned even if a subresource never finishes. A web view that does time out is torn down, instead of leaking a process that starves the next open. The error names the phase: `web process did not start` or `navigation did not finish`. (Reported via `#vibesurfer`, 01M37ST.)
- `vs mcp` returns a tool error with the message intact. A CLI failure such as "no active session" was a JSON-RPC error, which hosts surface as "Tool execution failed" and drop the text. A wire error (`! TIMEOUT …`) is `isError: true` as well. An automatic session open that the daemon refuses is returned as that refusal, not replaced with "no active session" and then discarded.

## [0.2.7] - 2026-09-22

### Added
- The daemon reaps what agents abandon. `vs serve` is auto-spawned and long-lived, and its callers are agents: one that crashes, times out or is killed never reaches `vs_session_close`, which is the ordinary way an agent run ends. Nothing ever brought the count back down. On the author's machine that reached 48 sessions and 162 open pages over four days — 173 WebKit processes, around 8.6 GB, a load average of 40 on ten cores, and a laptop nobody could work on; the only remedy was killing the daemon, which took live authenticated pages with it. Two stages now, because they cost different things. A page untouched for 30 minutes drops its web view and goes dormant: the row keeps its url, tree and token, and the next call rebuilds the view exactly as a session resurrected from SQLite does, so the agent sees a re-baselined view and nothing else. A session untouched for 24 hours is closed outright. Both windows are env-tunable (`VS_PAGE_IDLE_SECS`, `VS_SESSION_TTL_SECS`, `VS_REAP_SWEEP_SECS`) and `VS_REAP=0` restores the old behaviour. Cell `cell_idle_pages_are_reaped_and_recreated`. (Reported by mild-dove-37c0 via `#vibesurfer`.)
- `vs session-close --all` and `--idle-for=<2h|90m|30s>` sweep a workspace instead of one session, and `vs status` reports what a workspace actually costs: `sessions=N pages=M live=K` overall, plus `live=` and `idle=` per session and per page. `sessions=48` read as an ordinary number for four days; `live=162` would not have. Cell `cell_session_close_sweeps_idle_sessions`.
- `vs act` takes a mark where it takes a ref: `vs act <PAGE> mark:NAME <OP>`, and `vs_act` over MCP takes a `mark` property. Acting on a mark returned `NotImplemented` on every real backend, so a mark could be taken and listed but never used, and the agent still had to carry the ref — the thing a mark exists to stop it carrying. Marks are a store concept scoped to a session, so the daemon resolves one to a live ref before the engine is called and `ActTarget::Mark` is gone from the engine entirely. The recorded ref is a hint, checked by role: refs are sticky, and a label is what an element says rather than what it is, so a button that relabels itself every 250ms must not break its own mark. When the recorded ref no longer holds, the tree is searched for the captured role and label, and the answer comes back with `? mark_reaimed ref=N` — a mark that moved is when an agent most wants to look before it clicks. An unknown name is `! NOT_FOUND mark=NAME`, and a mark addressed through the wrong page is refused rather than silently re-pointed. Fixture `mark-reaim.html`, cell `cell_act_on_a_mark`.
- `vs auth save` carries IndexedDB, and `vs auth load` restores it. The blob held cookies plus local and session storage, so a site that keeps its session in IndexedDB — a local-first store, a Firebase or Supabase client — restored as logged out from a blob that reported success, which is the worst shape for this to fail in: the next call acted as though it had a session. None of the three engines can await a promise inside one `evaluateJavaScript`, so both directions are kickoff-and-poll scripts driven to completion by the host, with each backend handing in the same run-loop pump it already gives `run_wait`. Without that pump the polls spin through in microseconds while the database's callbacks, which need turns on that same thread, never run. A record JSON cannot carry (a `Blob`, a `File`, a typed array) is counted and reported as `? storage_partial indexeddb_records=N` instead of restored as an empty object. Restoring into a database that already exists at the captured version reopens one version up, since an object store can only be created in an upgrade transaction. Cell `cell_auth_carries_indexeddb`, verified on macOS.

### Fixed
- `vs inspect <PAGE> eval` no longer crashes the daemon's dispatch task on a non-ASCII expression. `redact_string`, which scrubs casually-pasted credentials out of the audit log, walked the expression byte by byte and sliced at each index, so the first multi-byte character — an em-dash in a comment, an accented string literal, any CJK text — panicked mid-codepoint and came back to the agent as `! ENGINE_CRASH` on a perfectly valid call. Characters that did not panic were rebuilt byte-as-char, which is mojibake for everything above ASCII. It now walks char boundaries. The two `vs_inspect request` body truncations that sliced at a fixed byte offset now route through `truncate_on_boundary`, next to which they sat, and whose comment already claimed every such truncation went through it.
- A `vs prompt-form` entry link shows its own fields and no others. The page rendered the whole pending queue, and a form's entries deliberately outlive the waiter that enqueued them, so an agent whose `vs_prompt_form_wait` ran out of budget and asked again left the first form pending and the human opened the new link to the same two fields twice, then three times, with nothing on the page saying which pair the agent was actually waiting on. The nonce minted by `vs_prompt_form` is now bound to that form: the GET renders only its entries and the POST fulfills only its ids. `vs pending url` is unscoped as before and still shows everything queued. Cell `cell_prompt_form_link_is_scoped_to_its_form`.
- A superseded `vs prompt-form` is cancelled instead of lingering. A form outlives the waiter that enqueued it (by design — an MCP host's tool-call cap routinely kills the first wait while the human is still typing), so an agent that asked again left the first one queued for its 30-minute orphan TTL, where nobody could ever collect it: the only caller who knew its id had moved on. It still showed on `vs pending list` and on the unscoped `vs pending url` page, which is the same duplicate-fields symptom through the other door. An identical ask — same page, same refs, in order — now cancels the older form, so the waiter still parked on it is told `was cancelled` rather than waiting out the TTL. A form with any field already fulfilled is never superseded: those values are the human's typing, and `restore` exists precisely so they are handed back rather than destroyed.
- The browser entry form has a Cancel button. Closing the tab told nobody anything: the agent stayed parked until its own budget ran out, unable to tell a human who had walked away from one still typing, and the entries sat in the queue until the orphan TTL. Cancel ends the form's entries at once, so `vs_prompt_form_wait` returns `was cancelled` — an answer the agent can act on. It carries `formnovalidate`, since the browser's own "please fill this in" would otherwise block the one button whose point is that the human does not want to fill it in, and it is scoped like the rest of the link: a form link cancels its own form and nothing else. Cell `cell_prompt_form_cancel_from_the_browser`.

## [0.2.6] - 2026-09-17

### Added
- `vs goto` works on Linux and Windows. It was implemented on the Cocoa backend only; the other two returned `NOT_IMPLEMENTED`, while the docs sold it as the fast path for successive navigations — it reuses the web view instead of spinning up a browser — so on two of three engines an agent following the docs got an error and fell back to `open`. Both new implementations are the navigation half of that backend's own `open`, against a WebView that already exists; document-start scripts survive a navigation, so neither reinstalls the inspector bridge or the download shim. Windows unsubscribes its `NavigationCompleted` handler whether or not the navigation worked, since returning early on failure would leave a handler firing into a dropped channel for every later navigation. `cell_goto_navigates_in_place` loses its macOS gate.

### Fixed
- One more m6 cell stopped asserting on speed. `cell_wait_token_change_pre_wait_and_navigation` gave a real navigation plus a fresh document 5s to move the token, and failed about one run in two on a loaded machine. It asserts that token-change survives a document being replaced, not how quickly, so it gets 15s. Same reasoning as the three cells fixed in 0.2.5.
- WebAuthn is verified again, on every runner. `cell_auth_webauthn_virtual_authenticator` had been skipped on CI for a year, documented as the hosted macOS runner's WebKit never completing the authenticator's `crypto.subtle` sign/verify. The flow never reached `crypto.subtle`: it failed at `create()` with "the effective domain of the document is not a valid domain", because the fixture server is addressed by IP and a WebAuthn relying-party id has to be a registrable domain. macOS 27 forced the issue by rejecting `127.0.0.1` where earlier WebKit allowed it, which broke the cell on a real Mac too — the one place the docs said to verify the feature by hand, leaving it unverified everywhere. The cell asks for the fixture as `localhost` now, passes in under 3s where it timed out at 20s, and runs unskipped on all three runners. The "known CI-only gaps" section of REALITY_CHECK.md is empty as a result.

## [0.2.5] - 2026-09-17

### Added
- Trusted typing on Linux and Windows. `vs type` has been macOS-only since v0.1.27; the other two engines returned `ENGINE_UNSUPPORTED`, so "verified on all three engines" held for every primitive except the one that puts text into a framework-controlled editor, which is the case `act fill` cannot serve and the reason the primitive exists. Linux goes through the same dispatcher the cursor primitives use: XTest names keycodes rather than characters, so instead of hunting for the keycode that happens to produce a character on this layout and working out its modifiers, it borrows a keycode the keymap leaves empty, binds it, and gives it back afterwards, including when a run fails halfway. Two details decide whether that works at all: the press has to be preceded by pumping GLib rather than sleeping, because the toolkit learns about the new keymap by processing an event on the same thread the call runs on; and X routes keys by focus, which a headless session with no window manager never sets, so the window under the pointer is focused first. Wayland sessions use the RemoteDesktop portal's `notify_keyboard_keysym` and now ask for a keyboard alongside the pointer. Windows uses the DevTools protocol: WebView2's visual hosting has `SendMouseInput` but no keyboard equivalent, and expects the host to forward Win32 key messages, which a headless daemon with no focused window cannot do. `cell_type_trusted_into_contenteditable` loses its macOS gate, so all three are held to the fixture's `isTrusted`-only mirror.

### Fixed
- A `vs_prompt_form_wait` fill that fails no longer destroys what the human typed. `wait_form` takes the form out of the queue before the fills run, so any error in the fill loop — a ref that has gone, a page that navigated, a caller addressing the wrong session — took the values with it. The human's password was gone, and the agent's retry was told the form was unknown, which reads as "you imagined it"; the only way back was to ask them to type it again. Their typing is the one thing here that cannot be recreated, so it now goes back in the queue on any error and the retry picks up where the failed call left off, without the human touching anything. The error reported is still the real one (`WRONG_SESSION`, `NOT_FOUND`), because that is what the caller has to fix. Cell `cell_prompt_form_survives_a_failed_fill`.

### Changed
- `open` and `goto` read `VS_NAV_BUDGET_MS` for how long they wait on a navigation, default unchanged at 15000. Three m6 cells were failing on timing rather than behaviour, one of them on the v0.2.4 release commit itself: a cold engine start on a runner building three engines and running eighty cells back to back genuinely exceeds the budget a person waiting on a page should get. Raising the default would make a truly hung page take longer to report for everyone, so the m6 harness buys itself 45s instead. `cell_act_submit` also settled for 2s and then read the title once, asserting how quickly the navigation committed as well as whether it did; it polls to a deadline now. macOS and Linux only, because Windows bounds no navigation at all — it waits on `NavigationCompleted` with no deadline, which is an older and separate gap.

## [0.2.4] - 2026-09-17

### Fixed
- A `vs prompt-form` entry URL survives the trip to the human. Two separate things made a live link look burned. The surface matched the nonce against the raw request target, so `/entry/<nonce>?utm_source=…` or a trailing slash missed the map and answered 410 — and the 410 page said "used or expired", which reads as "the nonce was spent". Anything that decorates a URL in transit (a chat client, an opener, a paste that picked up a trailing character) produced that. The path is now normalised: query string and fragment dropped, one trailing slash tolerated. A GET never consumed the nonce and still does not; the reported prefetch theory was wrong, but the symptom was real. The two dead-link pages are also distinct now: a spent link says the values were already submitted, an unknown one says the address is not valid here, so a human can tell "you are done" from "that address is wrong". HEAD is answered like GET with the body stripped, instead of 404, because link checkers HEAD before a human ever clicks. (Reported via `#vibesurfer`.)
- `vs_prompt_form_wait` says which of the three things happened. One message covered all of them — "form <id> cancelled, timed out, or unknown" — and the common case by far is the harmless one: the MCP host caps the tool call below the wait budget while the human is still typing. Agents read that as a dead form, told the human the link was burned, and started over or gave up, for a form that was still live and still waiting for them. A waiter running out of budget now returns `! TIMEOUT <budget> vs_prompt_form_wait "form <id> still waiting on the human…"`, a code a caller can branch on; cancellation and an unknown form stay `BAD_REQUEST` and say which they are. The queue already left a timed-out form alone (0.2.3); this makes the wire say so. The MCP tool description and SKILL.md carry the same rule. (Reported via `#vibesurfer`.)

## [0.2.3] - 2026-09-01

### Fixed
- Secure credential entry works against framework-driven login forms. `vs_prompt_form_wait` filled each value using the page token captured when `vs prompt-form` was called — before the human had even opened the entry URL. They then take seconds or minutes to type, and any re-render in that window (validation, focus, timers: constant on a React or Vue login) advances the token, so the fill failed the stale-token check and silently never ran. The pending entry was consumed, the form reported fulfilled, and the field stayed empty. The first field now reads the page's current token instead; later fields still chain off the preceding fill, which is the write they are genuinely sequenced after. A ref that no longer exists still fails loudly with `NOT_FOUND`. (Reported via `#vibesurfer`.)

## [0.2.2] - 2026-08-31

### Fixed
- Each engine now presents as the browser it actually is. One Safari-on-macOS User-Agent was stamped onto all three backends, which on Windows put a Safari string on Chromium — WebView2 *is* Chromium, so the UA contradicted `navigator.platform`, the presence of `window.chrome` and the Chromium-only APIs, and the JS engine's own behaviour. On Linux it claimed `Macintosh` while `navigator.platform` reported Linux. A User-Agent that disagrees with the engine underneath it is the loudest inconsistency a fingerprinter can find, and this one was self-inflicted: the constant was added to avoid looking like a default WKWebView, then applied everywhere without checking whether it was true. macOS keeps the Safari string, Linux gets the same family with an `X11; Linux x86_64` OS token, and Windows overrides nothing because Chromium's own default is already correct. The `fingerprint` cell now asserts both halves — UA OS token against `navigator.platform`, and that a runtime exposing `window.chrome` or `navigator.connection` does not claim Safari.

### Changed
- The Linux and Windows daemons wait instead of polling, matching the macOS fix in 0.2.1. Linux blocks in `MainContext::iteration` and workers call `MainContext::wakeup`; Windows waits in `MsgWaitForMultipleObjectsEx` and workers post `WM_NULL` via `PostThreadMessageW`. Both replace an unconditional 10ms sleep, and both keep a 250ms backstop bounding staleness if a wakeup were missed. Idle CPU was measured only on macOS (1.5% → 0.00%); the other two are verified by the engine-test suites running at unchanged speed, which is what a broken wakeup would show up as.
- `~/.vibesurfer/callers/` reaps bindings nothing has used in 30 days, when a new one is written. It had no reaper, so every key that ever ran `vs` left a file behind permanently — 301 of them on the author's machine.

### Fixed
- `P=$(vs open URL)` followed by `vs view $P` no longer fails with `! WRONG_SESSION`. The per-caller key was `<parent_pid>-<parent_start_time>`, and a command-substitution subshell is a different process from its shell — so the most natural way to script this tool gave every invocation its own auto-session. Each call also leaked a session row and a file under `~/.vibesurfer/callers/` (301 of them, and 53 live sessions, on the author's machine). The key is now the POSIX session id, which is the OS's own notion of "the shell I belong to": identical across command substitution, nested shells and pipelines, still distinct between terminals and separately-launched agents. `VS_CALLER` is unchanged and still takes precedence. Unix only — Windows has no session id, keeps the parent-pid key, and so keeps this behaviour; set `VS_CALLER` there. (Reported via `#vibesurfer`.)

## [0.2.1] - 2026-08-31

### Changed
- The macOS daemon no longer burns CPU while idle. The Cocoa main thread drove the engine by waking every 4ms to poll an mpsc queue — an mpsc send is not a run-loop source and cannot wake a sleeping loop, so idle CPU and job-pickup latency were traded against each other. Workers now signal a real `CFRunLoopSource` when they queue a job, so the main thread sleeps until there is work. Idle CPU drops from ~1.5% to 0.00%, and because the poll's average 2ms queue wait is gone, every operation also got faster rather than this being a trade: `view` 10.5ms → 7.5ms, `read` 8.3ms → 6.6ms, `goto` 15.5ms → 13.4ms, `capture` 54ms → 50ms, `open` 97ms → 87ms (release build, median wall clock, ~6.5ms of which is CLI process start). Linux and Windows have the same polling shape and are untouched; the `Waker` hook on `EngineRuntime` is platform-agnostic so both can adopt it the same way.

### Fixed
- Upgrading vibesurfer now refreshes the SKILL.md copies it installed. `SKILL.md` is baked into the binary, but the copies `vs skill install` writes into each agent's skills directory are just files, and nothing rewrote them — so after `brew upgrade` / `npx` / `cargo install`, every agent kept reading the instructions from whichever version last ran the installer. That is worse than a stale binary: the instructions are what the model acts on, so agents went on describing primitives that had changed and never learned about ones that had been added. `vs skill install` now records what it wrote in `~/.vibesurfer/skill-install.json`, and any `vs` invocation whose version differs from the stamp rewrites those files and says so. Deliberately narrow: it only touches paths the installer recorded, never adds newly-supported agents on its own, and leaves a skill file the user deleted deleted.
- A page gated by a bot challenge no longer looks like an ordinary page. Turnstile / hCaptcha / reCAPTCHA widgets now appear in the a11y tree as a labelled node carrying `challenge=<provider>:<state>`, and `vs view` raises `? captcha_visible <provider> <state>` — a warning the protocol has reserved since M0 and never implemented. Previously the challenge container was a bare `<div>` the role table ignored, a widget that failed to render left no iframe, and the only surviving trace was a hidden input that read as an anonymous `tf ... hid=1`. An agent filled the form, submitted, and got refused by the server with nothing in the tree to explain why. The `unrendered` state specifically means the provider's script ran but produced no widget, so neither the agent nor a human can complete it; that is now stated rather than left to be inferred. Verified against a local fixture, plus real Turnstile on staging and production. (Reported via `#vibesurfer`.)

### Added
- `vs download <PAGE> [<URL>]` (alias `dl`, MCP `vs_download`): save a file out of a page to `~/.vibesurfer/downloads/`, response carrying the path rather than the bytes. Given a URL, the page fetches it from inside itself, so session cookies, referer, and same-origin rules apply and a file behind a login comes down. Given no URL, it drains the newest download the page started on its own. `--list` enumerates what is captured and waiting, `--id=N` picks one, `--dest` overrides the name, `--timeout-ms` the budget.

### Fixed
- Downloads are no longer discarded without a trace. A headless `WKWebView` / WebKitGTK / WebView2 has no download delegate, so a `download` link, a viewer's Save button, or a `blob:` navigation produced nothing at all: no file, no error, no audit row, and no way for the agent to get at the bytes by another route. Every frame now runs a document-start shim that intercepts those three shapes, reads the payload *at intercept time*, and parks it in a bounded per-page buffer that `vs download` drains. Reading at intercept time is what makes the embedded-viewer case work — pdf.js and friends revoke the object URL a tick after clicking their synthetic anchor, so anything that waits and fetches later finds it already gone. Failures (HTTP error, revoked blob, over the 64 MiB cap) surface as errors naming the cause instead of as silence. (Reported via `#vibesurfer`.)
- `<iframe>` / `<frame>` / `<embed>` / `<object>` appear in the a11y tree as an `ifr` node whose label is the resolved `src`. The walker gives a frame no role and cannot cross into it, so it had no children either and got dropped entirely — taking with it the URL of whatever was embedded, which was often the only thing an agent could act on. That URL now feeds straight into `vs download`. (Reported via `#vibesurfer`.)
- A `vs prompt-form` form now survives a waiter timing out. `vs_prompt_form_wait` deleted the form's pending entries when its own budget expired, but that budget is not the form's lifetime: an MCP host caps a tool call around 60s, so the first wait routinely died while the human was still typing. It took the form with it — the human's submit landed on nothing, and the agent's retry was told the form was "cancelled, timed out, or unknown" for a form that was still live. Entries now leave the queue only on submit, on cancel, or via the 30-minute orphan TTL, so any number of waiters can park on the same form. (Reported via `#vibesurfer`.)
- **Windows engine-tests were never actually passing.** `vs serve` died with `STATUS_STACK_OVERFLOW` (0xC00000FD) at startup on Windows: the platform reserves 1 MiB for a process's main thread against 8 on Unix, and `serve` does its whole startup there (store open, WebView2 backend, engine runtime, daemon), which a debug build does not fit into. The daemon crashed before binding its named pipe, so all 71 m6 cells failed at the test harness's 10s spawn deadline — and 71 × 10s pushed the job past its own 12-minute cap, killing it before the failure summary could print. The crash was invisible and `docs/REALITY_CHECK.md` claimed `yes` for every Windows cell on the strength of it. The binary now links with an 8 MiB stack reserve, the harness inlines `daemon.log` on spawn failure, and the job cap is 25 minutes. Windows is now genuinely green: 71/71.
- `vs wait` no longer fails on a merely-slow page. `run_wait` handed its 150ms poll interval to the predicate eval as a hard deadline, so one slow poll returned `! TIMEOUT 150ms eval` and aborted the whole wait. Poll pacing and per-eval budget are now separate, and a poll that times out is retried rather than fatal — only the wait's own budget ends the loop. This was the long-standing flakiness in `cell_wait_gone`, which had been written off as CI noise rather than the product bug it was.
- A page-supplied download filename (`Content-Disposition`, a `download="..."` attribute) is reduced to a single path component before anything is written, so a hostile `../../.ssh/authorized_keys` lands as `authorized_keys` inside the downloads directory. Repeat downloads of the same name get a `-1`, `-2`, … suffix instead of overwriting.

## [0.2.0] - 2026-07-26

### Added (0.2)
- `vs auth import <NAME> <FILE>` (MCP `vs_auth` sub `import`): import a session captured outside vibesurfer. This is the passkey/WebAuthn fallback. When an origin requires a passkey login the headless engine cannot drive, the human logs in in their own browser, exports the session (cookies + local/session storage) as a v2 auth-blob JSON, and imports it; `vs auth load` then injects it into a headless page. The blob is validated (v1 or v2 accepted, normalized to v2) and stored AES-256-GCM at rest like a saved blob. The CLI reads the file and ships it base64-encoded so the JSON body cannot break the line protocol.

- `vs flow run <FILE>`: run a declarative flow. The file is a JSON array of steps; each step is an array of `vs` arguments. Steps run in order in one session, reusing the normal command dispatch. `` expands to the last page an `open`/`goto` step produced, and `` to that page's current state token (fetched with a `vs_view` right before the step), so scripted login-and-drive flows need no manual id/token threading. Stops at the first step that returns an error.

- `vs goto <PAGE> <URL>` (alias `g`, MCP `vs_goto`): navigate an existing page in place. It reuses the page's web view (and web-content process) instead of opening a new page, so it skips the ~90ms browser spin-up; a goto costs ~15ms vs ~90ms for open on the same content. The page id is unchanged and refs are re-baselined (the next view is a full tree). `--view` appends a fresh view, like `vs open --view`.

- `vs record start <PAGE> [--fps N] [--width PX] [--retina]` and `vs record stop <PAGE>` (alias `rec`) capture a page to an H.264 MP4 while the agent works. Frames are grabbed at every input step (mouse move, keystroke, click) *during* automation rather than by a poller, so the video shows continuous motion instead of a before/after slideshow; the cursor is composited on (a headless snapshot carries no OS pointer) and follows the real `vs_humanize` path. Downscaled to 960px wide by default (`--width` sets another size, `--retina` keeps full device resolution); `--fps` 1..=30, default 24. Encoding is real-time H.264 via openh264 (new `vs-record` crate) muxed to MP4 with pure-Rust muxide, so the file plays natively everywhere with no ffmpeg. rav1e/AV1 stays as a portable fallback. One recording per page; `stop` prints the path (`~/.vibesurfer/captures/rec-<page>.mp4`). MCP: `vs_record_start` / `vs_record_stop`.
- `vs_humanize` mouse paths now use a minimum-jerk (smootherstep) velocity profile: pointer motion accelerates from rest, peaks mid-path, and eases to a stop instead of gliding at near-constant speed. More human, and it makes recordings look natural.
- `vs prompt-scan <PAGE>` (alias `ps`): show the human a live view of the headless page and block until they confirm, so QR-based 2FA and other visual out-of-band steps work. Mints a live-view URL and waits. Over MCP, compose `vs_watch` + `vs_prompt_confirm`.
- `vs status` now opens with a `daemon` line carrying the daemon version, protocol level, and the capability flags a client can auto-negotiate (`flags=actDeltas,clickVia`), so tools like testsurfer enable those paths from the running daemon instead of pinning a hardcoded version.

### Changed (0.2)
- Recording is memory-bounded and light. Three fixes stop it from being a memory hog: the screen-capture path rendered a full uncompressed retina bitmap per frame via `TIFFRepresentation` that AppKit never freed (~100 MB/s leak), now it renders to a CGImage once; the encoder no longer buffers an unbounded window of uncompressed frames; and render (`WebContent`/`GPU`) processes are reaped on daemon shutdown instead of leaking. Combined with the 960px default downscale, a recording that grew without bound now stays flat.
- Legacy Gemini CLI install channel removed. Google Antigravity supersedes it and already reads native `SKILL.md` from `~/.gemini/skills/` with its own MCP config, so the `GEMINI.md` + `gemini-extension.json` manifest hack is gone.
- Building now requires `nasm` and a C compiler (openh264 compiles from vendored source). CI installs nasm on all three platforms; `cargo install` and Homebrew-from-source users need `nasm` on PATH. This is the one build-tool cost of moving recording off the pure-Rust-but-slow rav1e path.

- `vs act` folds its post-action snapshot into the same engine main-thread hop as the input dispatch (new `EngineRuntime::act_and_snapshot`). Every action snapshots right after acting; doing both in one dispatch removes a full engine round trip (~10ms) per action. Robotic click dropped from ~47ms to ~35ms. The remaining cost is native trusted input (NSEvent through the responder chain, settle, rAF flush, snapshot) — the mechanism behind `isTrusted=true`.

- `vs view` folds the console-error check into the snapshot's own engine hop. It used to fire a separate `inspect_console` engine dispatch (and write a `vs_inspect` audit row) on every view once armed, which dominated view latency; steady-state view dropped from ~157ms to ~50ms on a warm daemon. The `? console_error` warning behaves the same.

### Fixed (0.2)
- The snapshot walker no longer emits ref 0 for a roleless structural wrapper. Ref 0 is the tree-delta grammar's ROOT sentinel, so a real node at ref 0 made `+`/`@` parent references ambiguous. Every emitted node now gets a real ref. (Reported via `#vibesurfer`.)





## [v0.1.28] - 2026-07-24

### Added
- Run vibesurfer with `npx vibesurfer <args>`, no install. The new `vibesurfer` npm package is a thin launcher. It downloads the prebuilt binary for your platform from the matching GitHub release, verifies its SHA-256 against `checksums.txt`, caches it under `~/.vibesurfer/bin/<version>/`, and execs it. Later runs are instant and offline. `npx vibesurfer@<version>` pins the exact build. Documented on the npm page, the README (now the first "try it" option), and SKILL.md.
- `vs skill install` now targets Google Antigravity (the Gemini CLI's successor). It writes the native SKILL.md to `~/.gemini/skills/vibesurfer/SKILL.md` and the MCP server to `~/.gemini/config/mcp_config.json` (`mcpServers.vibesurfer = {command: "vs", args: ["mcp"]}`). Antigravity reads plain SKILL.md with frontmatter, so no GEMINI.md/manifest hack is needed (the legacy Gemini CLI target stays for anyone still on it). Detected via `~/.gemini/antigravity[-cli]` or an `antigravity` binary. Verified end-to-end against a real Antigravity install.

### Fixed
- The SKILL.md frontmatter `version` and `gemini-extension.json` version were stuck at 0.1.21 (hand-maintained, never bumped at release); now 0.1.27 and in the release runbook so they track going forward. This is user-visible in skill registries like Antigravity's.
- `vs type` now drains the run loop repeatedly after the last keystroke so the web-content process finishes delivering the `keyUp`, `beforeinput`, and `input` events before the call returns. A single drain was not enough under load, so a fast follow-up read (or a `vs view`) could miss the last character or two. The regression cell also polls for the text rather than reading once.


## [v0.1.27] - 2026-07-16

### Added
- Trusted keyboard typing: `vs type <PAGE> <TEXT>` (MCP `vs_type`) sends real per-character key events into the focused element (`isTrusted=true` keydown → beforeinput → input). Rich-text editors — DraftJS, ProseMirror, contenteditable — and framework-controlled inputs ignore the prototype-setter `fill` path but accept this; `act fill` and synthetic `act key` were no-ops in X's composer, which is what prompted it. Place the caret first (`vs click-at`), then type. `--secret` redacts the text in the audit log (length only); `-M {human,careful,robotic}` sets cadence. macOS only for now (native `NSEvent` KeyDown/KeyUp); Linux/Windows keyboard dispatch returns `ENGINE_UNSUPPORTED` until the XTest/libei and WebView2 paths are wired — `act fill` still covers plain inputs there. Reported via `#vibesurfer`; cell `cell_type_trusted_into_contenteditable`.
- Windows install: `irm https://raw.githubusercontent.com/frane/vibesurfer/main/install.ps1 | iex`. The repo shipped only `install.sh` (curl → sh), and its Windows branch pointed at the wrong triple/extension (`pc-windows-gnu` `.tar.gz` vs the published `pc-windows-msvc` `.zip`); the PowerShell installer downloads the correct asset, falls back to `cargo install`, and nudges about PATH.

### Changed
- SKILL.md scopes the credential guidance. It said "never `act fill` a credential — always `prompt-input --secret`", which drove agents to bounce even a test password THEY invented back through the human (pure friction, no security). Now: secrets the human holds go through `prompt-input`/`prompt-form`; credentials the agent owns (test users it created, seeded fixtures, its own env/config) get filled directly with `act fill` or `vs type`.



## [v0.1.26] - 2026-07-16

### Added
- `VS_CALLER=<name>`: a durable caller identity. Session affinity was keyed to the caller's process id, so a restarted agent or host app silently got a fresh session while its old one — fully alive in the daemon — was never looked at again. Same name, same session, across restarts. Pid behavior unchanged for unnamed callers.

### Changed
- Resurrected pages are dormant until first use: daemon startup no longer reopens every page's webview up front (15 pages made the daemon unreachable long enough to look dead), and zombie sessions never cost a webview. The engine page is created on the first call that touches the page.

### Fixed
- `is_listening` on Unix now actually connects instead of checking that the socket file exists. A killed daemon leaves its socket file behind; clients took that as "daemon up", skipped auto-spawn, and every call failed with "connection refused" — which reads exactly like lost sessions. Auto-spawn's socket wait also grew 2s → 10s.



## [v0.1.25] - 2026-07-16

### Added
- Sessions survive daemon restarts. On startup the daemon rebuilds open sessions and their pages from `state.db` — same session and page ids, each page reopened at its last URL (cookies from the engine's persistent store, or `vs auth load`; re-`view` for a fresh baseline). Open sessions with no page activity in 24h are closed in the store instead. Before this, a restart stranded parked agents in `WRONG_SESSION` and cost a re-login. Cell `cell_session_resurrection_across_daemon_restart`.
- Hidden interactive refs are visible as such: the walker marks invisible or zero-size interactive elements with `hid=1` in the tree, and `vs act` on such a ref warns `? hidden_target ref=N` (the event still dispatches). Sites keep dead duplicates of buttons in the DOM; agents can now tell them from the live one before clicking into a void.

### Fixed
- `vs wait token-change` now means what agents assume: "the state token differs from the last one this page handed out." It was a MutationObserver installed when the wait started — blind to changes landing between an action and the wait, and its state died with the document on real navigation (the biggest change of all), so post-login waits timed out while the page had long since moved on. The daemon now polls real snapshots and compares real tokens. Cell `cell_wait_token_change_pre_wait_and_navigation`; reported from an x.com login flow via `#vibesurfer`.
- macOS: `vs act click` on a zero-size element no longer ACKs without effect. Sites keep visually-hidden 0x0 duplicates of buttons in the DOM (x.com login); the native NSEvent path aimed at the empty box and hit nothing. Zero-size targets now fall back to the JS event path, which dispatches on the element regardless of geometry. Cell `cell_act_click_zero_size_target`.

### Changed
- One-line description unified across GitHub, crates.io, and the brew formula/cask: "A browser for LLMs, not humans." (Was three different phrasings of marketing filler.) Cask copy lands with the next cask bump.

## [v0.1.24] - 2026-07-15

### Added
- MCP Apps live panel (SEP-1865). In hosts that support MCP Apps — Claude Desktop, ChatGPT, VS Code Copilot — calling `vs_watch` now renders an inline live view of the page next to the conversation, like Claude-in-Chrome's browser card. The panel is a self-contained `ui://vibesurfer/live-panel` resource (`text/html;profile=mcp-app`, no external origins, no CSP grants) that polls ~0.8 fps frames over the postMessage bridge via a new app-only tool `vs_live_frame` (`_meta.ui.visibility: ["app"]`, so the model never sees or pays for frames). The Apps wiring is gated on the client declaring the `io.modelcontextprotocol/ui` extension at initialize — other hosts see the exact same tool list as before and still get the `vs watch` URL line. `vs mcp` also gained `resources/list`/`resources/read`.

### Fixed
- Panel frames and action thumbnails no longer depend on the MCP process's session context. They routed through the session-addressed capture path, which failed when the caller-session state was stale (e.g. after a daemon restart) — the panel showed "view ended" immediately. New sessionless wire op `vs_frame <page>`: the daemon resolves the owning session by page id, returns a transient PNG path the caller reads and deletes.

### Fixed
- `vs mcp` now honors its global flags (`--home`, `--socket`, `--session`) when dispatching tool calls. They were parsed but dropped — every MCP tool call connected to the default `~/.vibesurfer` daemon regardless, which made isolated/test setups silently talk to the wrong daemon.



## [v0.1.23] - 2026-07-14

### Added
- Live view: `vs watch <PAGE>` (MCP `vs_watch`) prints a read-only loopback URL where a human can watch the agent's browser work — an HTML page polling ~1 fps viewport screenshots. Same capability-URL model as the entry form (256-bit nonce, here 30 min and not consumed by use; the page is bound to the nonce at mint). Frames bypass the audit log and the captures-dir retention — each is captured, streamed, and deleted, so watching leaves no rows and no files. A closed page ends the view with 410. `--open` launches the default browser. Cell `cell_watch_live_view`.

### Added
- MCP screenshots are now real image content blocks. `vs_capture` used to ship its `base64=<png>` body line as *text* content — hundreds of KB of base64 fed to the model as text tokens; the PNG now arrives as an MCP image block (hosts like Claude Desktop render it inline, and the model pays vision-token rates instead). New: `capture: true` on `vs_act`/`vs_open` attaches a ~400px JPEG thumbnail (~100 vision tokens) to the action result for visual confirmation without a separate round-trip; `VS_THUMBS=1` on `vs mcp` forces it for every act/open. Off by default — thumbnails are opt-in, per the token-economy rule. Thumbnail failures degrade to text-only; they never fail an action that succeeded.

### Added
- Browser-based sensitive-data entry. The tty was the only way for a human to hand values to a parked prompt — no password manager, one field at a time. The daemon now serves a loopback web form instead: `vs prompt-form <PAGE> --field <REF>=<LABEL>[,secret] ...` (alias `pf`) enqueues all fields at once, prints a single-use `http://127.0.0.1:<port>/entry/<nonce>` URL (`--open` launches the browser), parks until the human submits, and fills each ref in order. `vs pending url` (`pe u`) mints the same kind of URL for anything already pending, and the no-tty `vs prompt-input` note now includes one. Over MCP it's a two-step dance so the agent can relay the URL: `vs_prompt_form` returns `form` + `url` immediately, `vs_prompt_form_wait` parks. Security: the listener binds 127.0.0.1 only and starts lazily; the URL is the auth — 256-bit nonce, 10-minute TTL, consumed on submit; secret fields render as password inputs (autocomplete-tagged, so password managers autofill); values go browser → daemon → page and never transit the agent channel, responses, or logs. New wire ops `vs_prompt_form`, `vs_prompt_form_wait`, `vs_pending_url`; cells `cell_prompt_form_browser_flow`, `cell_pending_url_empty_queue`.



## [v0.1.22] - 2026-07-14

### Fixed
- The `~/.vibesurfer/key` master-key fallback is now honored for the formats people actually produce. `MasterKey::from_file` accepted only 32 raw bytes — a file made with `openssl rand -base64 32 > ~/.vibesurfer/key` (44 bytes of text) was rejected, and the startup log then claimed the file was "not present" even though it existed, because every resolve error collapsed into one message. The key file now accepts 32 raw bytes, 64 hex chars, or base64 of 32 bytes (surrounding whitespace ignored), and a present-but-unusable file is logged with the real parse error instead of "not present". Reported via `#vibesurfer`.

### Fixed
- `vs inspect <page> storage indexeddb` no longer returns a permanently empty list when first queried before the page finished creating its databases. The async `indexedDB.databases()` snapshot was armed once and cached forever — an empty first resolution was sticky. Every call now re-arms the refresh, so the established call → settle → call pattern converges on fresh data. All backends (shared probe JS). Surfaced by `cell_inspect_storage_indexeddb` flaking under full-suite load; the cell now polls with a deadline instead of fixed sleeps.

### Added
- The daemon self-provisions a master key on first start: if neither the OS-keyring entry nor `~/.vibesurfer/key` exists, `vs serve` generates a fresh AES-256 key and persists it to the fallback file (mode 0600). Previously nothing ever created a key — there was no keygen command and no auto-generation — so `vs auth save|load` was unusable on any machine without a hand-provisioned key. Cross-agent auth handoff (agent A saves an authed page, agent B loads it) now works out of the box.



## [v0.1.21] - 2026-07-04

### Fixed
- Linux `cargo install vibesurfer` no longer fails to compile `webkit6 0.6.1` (`cannot find type Accessible in crate gtk`). webkit6's bindings reference `gtk::Accessible` (gated behind gtk4 `v4_10`) but nothing enabled it; the pinned workspace lock masked it in CI while a fresh install resolved to the latest webkit6 and hit it. Fixed by enabling `gtk4/v4_10` directly on `vs-engine-webkit` — the *minimum* that provides `Accessible`, so it still builds on GTK 4.10+. (webkit6 only forwards `gtk_v4_18`, which would demand GTK ≥ 4.18 and break Ubuntu 24.04 / GTK 4.14 — verified in a container.) A new `install-check` CI job builds the crate with fresh dependency resolution to guard this class of bug. GitHub #5.
- `vs act fill` on a `<select>` now works. It matches an `<option>` by its visible label (or value), sets the select via the native `HTMLSelectElement` value setter, and dispatches a bubbling `change` so React `onChange` fires. Previously it assigned `el.value` to the raw string — which never matches an option's value when you pass the label — so the dropdown silently stayed put. Regression cell `cell_act_fill_select`; reported via `#vibesurfer`.

## [v0.1.20] - 2026-07-02

### Fixed
- CLI `vs prompt-input` (incl. `--secret`) no longer hard-errors with a raw `read secret: Device not configured` when there's no controlling terminal. Without a tty (the common agent case — a non-interactive shell has no `/dev/tty`), it now enqueues a pending entry and parks until a local human runs `vs pending fulfill`, mirroring the MCP `vs_prompt_input` path — so the CLI secure-input flow works headlessly instead of being unusable. It prints a one-line note pointing at the pending queue. Reported via `#vibesurfer`.
- Page-addressed ops on a page that exists in a **different** session now return `! WRONG_SESSION page=<p> addressed=<sid> page_session=<sid>` instead of a misleading `! NOT_FOUND page=<p>`. Page ids are globally unique, so a miss in the addressed session that hits another session tells the caller to switch rather than implying the page was lost (which sent an agent down the wrong debugging path). New wire code `WRONG_SESSION`; regression cell `cell_view_wrong_session`.

## [v0.1.19] - 2026-06-29

### Fixed
- macOS: `vs act` no longer leaves Radix UI / Floating-UI dropdowns wedged. A headless WKWebView reports its page hidden, so the web-content process pauses `requestAnimationFrame` — and rAF-deferred teardown (Floating-UI popper unmount, the rAF-based scroll-lock that sets `body{pointer-events:none}`) never runs, so after a `Select`/menu commit the page stayed locked to all further input. A document-start shim now queues `requestAnimationFrame` callbacks (still forwarding to the real rAF, so platforms where it fires are unchanged) and exposes `window.__vsFlushRAF()`, which the macOS backend calls after each `act` to drain pending callbacks. The host window also now reports itself visible (`VsHeadlessWindow` overrides `isVisible`/`occlusionState`) so `document.visibilityState`/`visibilitychange` read as foreground for headless pages — still never ordered on screen. Guarded by `cell_act_flushes_raf_teardown`. (Linux/Windows were unaffected and are untouched.)

### Fixed
- `vs act <ref> click` on the JS dispatch path (Linux/Windows — macOS already used native NSEvents) now emits a full pointer/mouse event sequence (`pointerover → mouseover → pointermove → pointerdown → mousedown → focus → pointerup → mouseup → click`, center coords, real button/buttons semantics) instead of a bare `el.click()`. Libraries that gate behavior on pointer events — Radix UI's Select/DropdownMenu/Combobox/Popover most visibly — select on `pointerup` and dismiss on `pointerdown`; with a click-only synthetic event the value committed but the popover never closed and its focus-trap overlay then swallowed every subsequent click, wedging the page. Falls back to `el.click()` if `PointerEvent` can't be constructed. Reported via the `#vibesurfer` channel; guarded by a new `cell_act_click_fires_pointer_sequence` cell across all backends.

## [v0.1.17] - 2026-06-25

### Fixed
- Windows (WebView2): sequential `vs capture` no longer hangs the daemon. The offscreen composition controller was left with `IsVisible = false` (the default), which suspends rendering — a single `CapturePreview` caught the post-load frame, but after a `viewport`/`SetBounds` the WebView had to re-render and an invisible controller never does, so the next `CapturePreview` completion handler never fired and the call blocked forever. The controller is now marked visible at setup (offscreen composition, nothing shown on screen), so `CapturePreview` always has a current frame to read.
- Windows (WebView2): multiline / statement-block `vs inspect eval` now works. `ICoreWebView2.ExecuteScript` returns the JSON string `"null"` when a script fails to compile, whereas WKWebView/WebKitGTK return an error; `run_eval` only fell back to program mode on an error, so on WebView2 a statement block came back as `"null"` and surfaced as a failure. The program-mode fallback now triggers on any non-parseable expression-mode result.

## [v0.1.16] - 2026-06-24

### Added
- Screenshot retention. `vs capture` used to write a PNG per shot to `~/.vibesurfer/captures/` and never delete any, so the directory grew without bound (63 MB / 268 files on one dev box). Now the daemon auto-caps the directory after every capture — keep the newest 200, drop anything older than 30 days, logged not silent — and the just-written file is always retained. A new `vs capture clean` subcommand prunes on demand: `--all` wipes everything, `--older-than <7d|12h|30m|90s>` drops by age, `--keep <N>` keeps the newest N; with no flags it applies the same default cap. The command is a pure local filesystem op (no session, no daemon) and only ever touches `*.png` files, so anything else in the directory is left alone.

## [v0.1.15] - 2026-06-23

### Fixed
- `vs capture` no longer wedges to `TIMEOUT` on fully-loaded static pages under sequential automation (macOS WKWebView). The snapshot was taken with the default `afterScreenUpdates = YES`, which blocks the completion handler until the next *on-screen* rendering update — but the WKWebView lives in an offscreen `NSWindow` that's never ordered on-screen, so no such update is scheduled and the handler never fired (isolated runs only succeeded when they happened to race a pending paint). `capture` now passes a `WKSnapshotConfiguration` with `afterScreenUpdates = NO`, snapshotting the currently-rendered layer tree immediately. Regression-guarded by a new `cell_capture_sequential` cell that runs viewport→eval→capture five times back-to-back.
- `vs inspect eval` now accepts **multiline** expressions, statement blocks, and **literal double quotes**. Three bugs stacked here: (1) the line-framed wire transport split any arg containing a newline into bogus extra request lines, so a multiline expression came back as an opaque `BAD_REQUEST`; (2) the shared quoting substituted `"` → `'`, silently rewriting JS string literals like `querySelector("a")`; (3) the eval wrapper only handled a single *expression* (`return <expr>`), so a statement block like `const a=1; f(); a` was a parse error the inner `try/catch` couldn't see, surfacing as `eval failed: A JavaScript exception occurred`. Fixes: `Request::encode`/`parse` now use request-local, lossless backslash escaping (`\ " \n \r \t`) plus an escape-aware tokenizer — so args survive framing and carry `"` verbatim — while the shared tree/delta tokenizer (which relies on the `'`-substitution contract) is left untouched. And `run_eval` now falls back to program mode via indirect `eval` (REPL completion-value semantics) whenever expression mode fails to parse, which also turns malformed input into a clean `EVAL_SYNTAX`/`EVAL_ERROR` with a message instead of an opaque engine error. Expression mode still runs first, so CSP pages without `unsafe-eval` are unaffected for the common single-expression case.
- Engine operations that panic (e.g. a mid-codepoint byte slice) no longer take the daemon down or surface as a message-less `! ENGINE_CRASH`. The dispatch layer now wraps each engine job in `catch_unwind` and returns a clean `engine panicked: <msg>` error — important on macOS, where the job runs inside an Obj-C run-loop frame and an unwinding panic is undefined behavior that could leave the daemon unable to accept new connections.
- UTF-8 truncation in `vs inspect eval`/`storage`/`script` output (`result=…`, storage values, script source) now snaps to a char boundary instead of slicing mid-codepoint, which previously panicked on multi-byte content (and, per the above, manifested as a spurious `ENGINE_CRASH`).
- `vs close` now tears down the page's WKWebView and its offscreen host window explicitly (`stopLoading`, detach nav delegate, close window) instead of leaving teardown to handle-drop. Leaked windows + their WebKit auxiliary processes were accumulating across long sessions and eventually starving new navigations (`could not connect to the server`).

## [v0.1.14] - 2026-06-11

### Security
- File-permission hardening on Unix. The fallback AES-256 master key (`~/.vibesurfer/key`) is now created with mode 0600 (and tightened to 0600 when overwriting a pre-existing looser file); the daemon data directory (`~/.vibesurfer`) is created with / tightened to 0700; the daemon socket is chmod'd to 0600 after bind. Previously all three inherited the process umask, which typically left the key, the SQLite store (cookies + auth blobs), and the socket world-readable.
- Added `SECURITY.md` with a private vulnerability-disclosure path.

### Fixed
- Closed the check-then-act race in `vs_act`: a per-page mutation lock now covers the stale-token check → engine act → re-snapshot window, so two concurrent acts carrying the same `before_token` can no longer both pass the check. Regression test included.
- `vs serve --stop` on Windows no longer silently coerces an out-of-range PID to 0 before `OpenProcess`; it errors instead.
- A snapshot node whose ref exceeds `u32` is now dropped instead of silently aliasing `Ref(0)`.
- Engine completion paths (`open`/`capture`/`eval` on WebKitGTK and WKWebView) return an engine error instead of `unreachable!()` if the run loop ever reports completion without a result — an invariant break there no longer panics the daemon.
- `cargo fmt` / `clippy 1.94` violations that had crept into `vs-cli` and the v0.1.12 libei path.

### Changed
- Docs trued up against the code:
  - `docs/known-issues.md` no longer claims `NetIdle`/`TokenChange` waits and the Windows backend are unimplemented (all shipped; the M6 suite runs on real WebView2 in CI), and reflects host-side cookie capture (HttpOnly included).
  - The README's trusted-input section reflects the v0.1.11 state instead of announcing it as future work; the primitive count is corrected to 29 wire primitives; the stale README copies bundled with `vs-cli` / `vs-daemon` are re-synced.
  - `docs/PRIMITIVES.md` is scoped to the 19 core primitives it actually specifies, points at SKILL.md/CHANGELOG for the v0.1.8+ additions, and no longer claims `vs_auth save` captures IndexedDB (it doesn't).
  - `docs/ROADMAP.md` and `docs/M6_PLAN.md` are marked historical (M0–M6 shipped); the roadmap's "Beyond M6" list reflects that Windows and the MCP shim shipped.
  - `docs/DEVELOPMENT.md` no longer describes Windows as pending manual verification.
  - `dist/vibesurfer.rb` points at v0.1.13 with a real tarball SHA instead of v0.0.1 with a placeholder.


## [v0.1.13] - 2026-06-02

### Changed
- `SKILL.md` refresh — the bundled `crates/vs-cli/SKILL.md` (the one `include_str!`'d into the `vs` binary, so the version every `vs skill install` ships) was still describing v0.1.10 behaviour: claiming Linux + Windows return `ENGINE_UNSUPPORTED` for the cursor primitives, claiming "only the macOS engine routes `vs act click` through native input dispatch", and missing `vs capture --base64`, the v0.1.12 MCP pending-queue, the `vs pending` CLI, and the v0.1.11 HTML5 `DragEvent` synthesis. v0.1.13 is a docs-only release that rewrites those sections + the cross-platform capabilities table and bumps the bundled file to 0.1.13 so MCP-installed agents see accurate guidance.

## [v0.1.12] - 2026-06-02

### Added
- `vs capture --base64` (alias `--b64`): reads the on-disk PNG and emits `base64=<bytes>\npath=…` on the response body. Off by default for CLI users so they still get a path; ON by default for the MCP path so Claude Desktop / Codex agents can show the pixels inline.
- MCP pending-queue for `vs_prompt_input`. The `vs mcp` subprocess has no tty, so the v0.1.11 local prompt path didn't work for agents on Claude Desktop / Codex. Now the agent's `vs_prompt_input` call enqueues a pending entry on the daemon and parks on a Condvar; the local user runs `vs pending fulfill` interactively, types the value at the local tty (rpassword for `--secret`), and the agent's tool call returns with the new state token. Wire: `vs_prompt_input_queue`, `vs_pending_list`, `vs_pending_peek`, `vs_pending_fulfill`, `vs_pending_cancel`. CLI: `vs pending list/fulfill/cancel` (alias `pe`).
- Native input dispatch on pure Wayland Linux via the xdg-desktop-portal `RemoteDesktop` interface (`ashpd`). v0.1.11 left pure-Wayland users without Xwayland on `ENGINE_UNSUPPORTED`; v0.1.12's `LibeiDispatcher::try_new` actually opens a portal session, selects `DeviceType::Pointer`, and dispatches every cursor primitive via `notify_pointer_motion_absolute` + `notify_pointer_button`. Detection prefers libei when `XDG_SESSION_TYPE=wayland` so the upgrade flips on automatically. The compositor surfaces a one-time consent prompt at process startup; on denial / no portal, detection falls through to XTest as before. CI (xvfb) still exercises only the XTest path; libei is verified manually on a Wayland session (GNOME 41+, KDE 5.27+).

### Changed
- `vs_prompt_input` (MCP-only) route now goes through the pending queue instead of trying to read tty in the subprocess. Local `vs prompt-input` is unchanged.


## [v0.1.11] - 2026-06-02

### Added
- Trusted native input dispatch on Linux + Windows for the cursor primitives (`vs move-to`, `vs click-at`, `vs hover-at`, `vs drag`). All three engines now emit `MouseEvent`s with `isTrusted = true` in JS — anti-bot pipelines (Google, Cloudflare, hCaptcha) no longer flag clicks as automated. Coverage and approach per platform:
  - **Linux (WebKitGTK 6)** — XTest `FakeInput` over the pure-Rust `x11rb` client. Connection is opened once per process and cached in a `OnceLock`. Every WebView is now hosted in a hidden, decoration-off `gtk::Window` so the XTest event has a real `GdkSurface` on the X server to land on. Works under xvfb (CI) and any X11 / Xwayland session. Pure Wayland without Xwayland is detected and reserved for the v0.1.12 libei path (scaffold + detection live now; see `wpe_input::LibeiDispatcher::try_new`).
  - **Windows (WebView2)** — Migrated controller creation from `CreateCoreWebView2Controller` to `CreateCoreWebView2CompositionController` so the page exposes `SendMouseInput`, the Microsoft-documented input-injection API. DirectComposition wiring (device / target / visual created with `DCompositionCreateDevice2`) backs each page; every page also gets its own message-only HWND so DirectComposition doesn't reject the second target with `DCOMPOSITION_ERROR_WINDOW_ALREADY_COMPOSED`.
  - **macOS (WKWebView)** — unchanged; the existing NSEvent path from v0.1.8 already emitted trusted input.
- `vs drag` now also synthesizes the HTML5 drag-and-drop event chain (`dragstart` → `dragenter` → `dragover` → `drop` → `dragend`) with a real `DataTransfer` after the OS-level mouse path completes. The browser's HTML5 dnd pipeline only fires from real hardware input, so without this synthetic OS-level drag events (NSEvent / XTest / SendMouseInput) would miss `react-dnd`'s HTML5 backend, native `draggable="true"` widgets, and React-Flow nodes wired to HTML5 dnd. Targets that don't care (canvas drag, React-Flow pan, sliders) absorb the extra events as no-ops. If the source handler `preventDefault`s `dragstart`, the rest of the chain is skipped so we don't fabricate a drop the page opted out of.

### Changed
- `wpe.rs` open()/close() lifecycle: every WebView is parented to a hidden `gtk::Window` and dismissed via `Window::close()` on `Engine::close`. `set_viewport` resizes both the hidden window and the WebView's size request so responsive CSS still tests right at narrow widths.
- `webview2.rs` per-page state grows `comp_controller`, `_dcomp_device`, `_dcomp_target`, `_dcomp_visual`, `last_mouse`; the singleton `parent_hwnd` is replaced by a per-page HWND created via the same `vs-webview2-host` class.

### Dependency notes
- Linux gains `x11rb 0.13` (pure-Rust X11 client) with the `xtest` feature. No `unsafe`, no `dlopen`, no `libc` on Linux — the `#![forbid(unsafe_code)]` policy is preserved for the Linux backend.
- Windows gains the `Win32_Graphics_DirectComposition` feature on the `windows` crate.

### Compatibility
- No wire-protocol change. Cursor primitives that previously returned `ENGINE_UNSUPPORTED` on Linux / Windows now return the same `state_token` / success envelope they always have on macOS. Agents that branched on `! ENGINE_UNSUPPORTED` will see those branches stop firing.
- Pure-Wayland Linux without Xwayland still returns `ENGINE_UNSUPPORTED` for the cursor primitives. Agents on those hosts fall back to ref-based `vs act` exactly as before.

## [v0.1.10] - 2026-06-01

### Security
- Sensitive `<input>` values are now masked in the accessibility tree returned by `vs view`. Up through v0.1.9 the snapshot walker's `labelFor` read `el.value` for every input regardless of type — including `<input type="password">` — so any agent that called `vs view` after `vs prompt-input --secret` saw the cleartext password the user had just typed via tty. The `--secret` flag only suppressed terminal echo; the value still landed in the next snapshot. Fixed: inputs whose `type` is `password` or `hidden`, or whose `autocomplete` is `current-password` / `new-password` / `one-time-code` / `cc-number` / `cc-csc`, now report `***` in the tree if a value is set, or the placeholder if empty.

### Fixed
- Walker and ref-lookup helpers now pierce open shadow roots. OneTrust, Cookiebot, Sourcepoint, and most web-component-based UIs put their cookie consent buttons (and other actionable elements) inside a shadow root that `document.querySelectorAll` doesn't cross. v0.1.10's `visit()` recurses into `el.shadowRoot.children` alongside `el.children`, and the new `window.__vsFindRef(r)` global helper does a shadow-piercing lookup the act / wait / layout / inspect-dom JS now use. The five existing `document.querySelector('[data-vs-ref=...]')` call sites fall back to the document query if the helper isn't installed yet, so older pages still work.
- MCP `build_cli` arms for `vs_move_to`, `vs_click_at`, `vs_hover_at`, `vs_drag`, `vs_prompt_input`, `vs_prompt_confirm`. Without these the dispatch hit a catch-all "unknown tool" branch and Claude Desktop surfaced "Failed to call tool" with no underlying detail. `vs_prompt_input` still won't read from a tty when invoked via MCP (the `vs mcp` subprocess has none) — the pending-queue mechanism for that lands in v0.1.11. Cursor primitives work over MCP normally.


## [v0.1.9] - 2026-06-01

### Added
- `vs prompt-input <PAGE> <REF> --message="..." [--secret] --token=<TOK>` (short `pi`). The CLI reads a value from the local tty (`rpassword` for `--secret` so terminal echo is off), then ships it to the daemon, which fills the field via the existing trusted-prototype-setter path. The agent that issued the call never sees the bytes the user typed. Intended for any value the agent must not see: passwords, TANs, credit-card numbers, recovery phrases.
- `vs prompt-confirm <PAGE> --message="..."` (short `pc`). Blocks until the human at the local tty presses Enter; aborts on Ctrl-C / EOF. Use as a human-in-loop gate before a sensitive mutating click.
- MCP tools `vs_prompt_input` and `vs_prompt_confirm` with the same shape.
- SKILL.md gets a "Human-in-loop" section under the primitives table, explicitly directing agents to call `vs prompt-input` (not `vs act fill`) whenever a value should not enter the agent context.

### Compatibility
- No wire-protocol change. Both prompt primitives are pure CLI sugar: `prompt-input` synthesizes a `vs_act fill` request after reading the value; `prompt-confirm` returns locally without any wire call.


## [v0.1.8] - 2026-06-01

### Added
- Four coordinate-addressed cursor primitives: `vs move-to` (short `mt`), `vs click-at` (`ca`), `vs hover-at` (`ha`), `vs drag` (`dr`). Each takes `(x, y)` (drag takes `(x1, y1, x2, y2)`) plus `--mode={human,careful,robotic}` (short `-M`). Mutating ops (`click-at`, `drag`) also require `--token=<state token>`.
- `vs-humanize` is now wired through the engine. `vs act click` and the new cursor primitives on macOS dispatch a Bezier-pathed `MouseMoved` lead-in from the page's last-known cursor position to the target rect / coordinates before the trusted `mouseDown`/`mouseUp` pair. Every event keeps `isTrusted = true` in JS; the visible motion is indistinguishable from a real cursor reaching the target.
- Snapshot walker now consults the ARIA `role` attribute (Radix UI, Headless UI, Reach UI, every `<div role="button|option|menuitem|...">` pattern) before falling back to HTML tag names. A tabindex heuristic catches focusable div/span triggers that don't carry an explicit `role`. Modern React UIs surface as actionable refs without coordinate workarounds.
- MCP tool registrations for the four new primitives.
- README "Not detected as automated" section explaining the trust chain.

### Changed
- The 19-primitive line in SKILL.md is now 23 primitives. Lifecycle / Read / Mutate / Search / Capture sections unchanged; new "Cursor coordinates" section documents the four new entries.

### Known gaps
- Linux (WebKitGTK) and Windows (WebView2) backends still dispatch the existing `vs act click` through injected JS (`isTrusted = false`); the new cursor primitives return `ENGINE_UNSUPPORTED` on those engines. v0.1.9 wires native input on both: GDK `gdk_display_put_event` for WebKitGTK, CDP `Input.dispatchMouseEvent` for WebView2.


## [v0.1.7] - 2026-06-01

### Fixed
- Concurrent agents no longer collide on a single shared session. Up through v0.1.6 the CLI resolved the session id from a single `~/.vibesurfer/active-session` file; two agents both running `vs session-open` overwrote each other and every subsequent `vs view`/`vs act` from either side could land in the wrong session. The CLI now keys sessions by `<parent_pid>-<parent_start_time>` — two shells (or two agent processes) get independent sessions automatically and the active-session footgun is gone.

### Added
- `VS_SESSION` env var. When set, takes precedence over the caller-key auto-mapping but is overridden by an explicit `--session=<id>`/`-S`. Useful for shells that want to pin a session across invocations or share one across cooperating processes.
- Auto session-open. If a command needs a session and none has been resolved for the current caller, the CLI implicitly runs `vs_session_open` first and binds the new id to the caller key. Agents stop having to call `vs session-open` explicitly before the first `vs open`.
- `~/.vibesurfer/callers/<key>` files replace `~/.vibesurfer/active-session`. Each caller-key file stores one session id; the old single-tenant pointer file is no longer read or written.


## [v0.1.6] - 2026-06-01

### Fixed
- Cookies set via `Set-Cookie` on in-session fetches now persist in `WKHTTPCookieStore` on macOS. v0.1.5 left `WKWebViewConfiguration.websiteDataStore` to its default value; in headless Cocoa processes that default landed on a non-persistent or per-page store, and `Set-Cookie` from XHR/fetch responses got dropped silently between the network stack and the cookie jar. v0.1.6 explicitly assigns `WKWebsiteDataStore.defaultDataStore()` on every config so all pages share the same persistent jar.

### Added
- `vs serve --stop` reads `~/.vibesurfer/daemon.pid` and sends `SIGTERM` (Unix) / `TerminateProcess` (Windows), then waits up to 5s for the socket to disappear. The daemon writes the PID file on startup and removes it on graceful shutdown. Replaces the `pkill -f "vs serve"` ritual after `brew upgrade`.
- The daemon now also handles `SIGTERM` (in addition to `SIGINT`) as a graceful-shutdown signal.


## [v0.1.5] - 2026-05-19

### Fixed
- `vs inspect storage cookies` now sees HttpOnly cookies. The command used to enumerate `document.cookie` from injected JS, which by spec cannot read entries with the `HttpOnly` attribute, so any session cookie set by a real auth flow showed up as empty. The cookies scope now reads from the host-side cookie store (`WKHTTPCookieStore` on macOS, `WebKitCookieManager` on Linux, `ICoreWebView2CookieManager` on Windows) and reports `secure`, `httponly`, `samesite=...`, and `expires=...` flags inline.

### Added
- `cell_inspect_storage_cookies_includes_http_only` integration cell verifies the HttpOnly listing on each backend.


## [v0.1.4] - 2026-05-19

### Fixed
- crates.io now renders the project README on every published crate page. Previously the package tarballs shipped no README (the canonical one lives at the repo root, outside any single crate dir), so `crates.io/crates/vibesurfer` showed "no README.md file". Each crate now includes a mirrored copy of the root README and references it via `readme = "README.md"`. `scripts/sync-plugin.sh` keeps the mirrors aligned.


## [v0.1.3] - 2026-05-18

### Fixed
- `vs act fill` now reaches React-style controlled inputs. The primitive used to set `el.value` directly, which trips React's per-instance value-setter override and leaves the framework's internal state empty; the form would then submit with empty payloads. The fill JS now calls the original `HTMLInputElement.prototype` (or `HTMLTextAreaElement.prototype`) setter via `Object.getOwnPropertyDescriptor(..., 'value').set.call(el, …)` — the canonical Playwright / Puppeteer fix.

### Added
- `cell_act_fill_react_controlled_input` integration cell against a React-tracker fixture (`fixtures/react-form.html`); ensures the form actually POSTs the value rather than submitting an empty body.

### Changed
- Workspace crates published to crates.io. The CLI ships as the `vibesurfer` crate (binary stays `vs`); supporting crates `vs-protocol`, `vs-store`, `vs-engine-webkit`, `vs-daemon`, `vs-humanize` are publishable lib crates with version-pinned path deps. `cargo install vibesurfer` now works.

## [v0.1.2] - 2026-05-18

### Fixed

- `vs auth save/load` previously operated on `document.cookie` from injected JS. By spec that API cannot see or write cookies with the `HttpOnly` attribute, so every modern web app's session token silently dropped on save and the agent burned cycles wondering why protected pages kept redirecting to login. Save and load now route through the host-side cookie store on every backend: `WKHTTPCookieStore` on macOS, `WebKitCookieManager` on Linux, `ICoreWebView2CookieManager` on Windows. `localStorage` and `sessionStorage` still go through the JS shim since those buckets are JS-accessible by design.
- Auth-blob schema bumped to v2 with a structured `cookies` array (name, value, domain, path, expires_unix, secure, http_only, same_site). v1 blobs from v0.1.1 still decode for back-compat.

### Added

- New integration cell `auth::cell_auth_http_only_save_and_load` exercises an `HttpOnly` session cookie through save → load on a fresh page.
- New fixture routes `/login-httponly` (issues `HttpOnly` cookie) and `/dashboard-httponly` (gated on it).

### Changed

- License switched from MIT to Apache-2.0.


## [v0.1.1] - 2026-05-13

Memory-leak fix on the inspector capture path. v0.1.0 ring-buffered the console and network `Entry` lists at 1000 each, but the parallel `RequestDetail` and in-flight `NetworkPending` maps were unbounded `HashMap`s. A long-running page (any SPA with a chatty fetch loop, or a tab left open over a day) accumulated them indefinitely; one real-world session reached ~33 GB of resident memory in the daemon before being killed.

### Fixed

- `RequestDetailStore` and `NetworkPending` are now bounded FIFO maps at the same `DEFAULT_BUFFER_CAPACITY` (1000) as the ring buffers. Insertion past capacity evicts the oldest entry in O(n) on the order deque (n ≤ capacity). Five new unit tests in `inspector_bridge.rs` cover the eviction shape and the start/end pairing.
- `RingBuffer::push` now returns the evicted entry as `Option<T>` so callers maintaining side-tables can stay aligned without external bookkeeping.

### Compatibility

No wire-format change. No CLI change. `vs inspect request <seq>` may now return "not found" for a seq beyond the 1000-entry retention window (previously: would return any seq that had ever ended on this page). The retention window is configurable in code via `DEFAULT_BUFFER_CAPACITY`; a runtime knob is deferred.


## [v0.1.0] - 2026-05-11

First public release. The wire protocol is stable, the three engines (macOS WKWebView, Linux WebKitGTK 6, Windows WebView2) are all CI-verified by the same 48-cell integration suite on every push.

### Highlights

- **20 primitives** end-to-end on every backend (`session-open` / `session-close` / `open` / `close` / `view` / `read` / `act` / `find` / `wait` / `extract` / `mark` / `annotate` / `status` / `log` / `skill` / `capture` / `viewport` / `layout` / `auth` / `inspect`).
- **State-token concurrency** with `! STALE_TOKEN` on read-write conflicts; **tree-delta wire format** after the first snapshot; **audit-by-construction** — every primitive writes one row to `actions` before returning.
- **Trusted clicks on macOS** via native `NSEvent` dispatch (regression test pins `event.isTrusted = true`). Linux + Windows still route clicks through injected JS; native dispatch on those engines is the next milestone.
- **AES-256-GCM auth blobs** persisted via `vs auth save/load/list/clear`; keyring with `~/.vibesurfer/key` fallback.
- **CLI short-form aliases** for every primitive and frequent flag (`vs o`, `vs v`, `vs a`, `-S`, `-F`, `-s`, `-n`, `-P`, `-j`, …) — long forms remain, 35 parity tests pin them byte-for-byte.
- **MCP server** (`vs mcp`) exposes each primitive as an MCP tool. **`vs skill install`** writes the SKILL.md and MCP config into Claude Desktop, Cursor, Codex, Gemini, and OpenClaw.
- **Plugin manifests** for Claude Code marketplace, Codex CLI, Gemini CLI, and any MCP-aware agent in `plugin/` and `.claude-plugin/`.
- **Multi-platform release pipeline** at `.github/workflows/release.yml` builds `vs` for `{x86_64,aarch64}-apple-darwin`, `x86_64-unknown-linux-gnu`, `x86_64-pc-windows-msvc` on tag push.

### Known gaps

- Linux + Windows produce JS-synthetic clicks (`event.isTrusted = false`), so anti-bot pipelines will treat them as automated. Use the macOS engine for fingerprint-sensitive sites.
- `vs act mark:<name>` is the one remaining `NotImplemented` in the engine layer; today only `ref:<N>` targets work for mutations.
- The `vs-humanize` crate ships as pure math (Bezier paths, Fitts arrival times, lognormal keystroke timing, inertia scrolls) and is not yet wired into the engine layer.

### Detail by milestone

The chronological work log below covers M1 through M7 PR1, in the order it landed.

### Added
- M6 follow-up: Linux WPE primitives complete + Windows WebView2 skeleton.
  - **Linux WpeBackend full primitive set.** `act`
    (Click/Fill/Scroll/Key/Submit/Hover/Focus via JS dispatch), `wait`
    (Stable/Text/RefAppears/RefGone — JS poll), `capture`
    (`WebView::snapshot` → cairo `ImageSurface::write_to_png` →
    disk), `layout` (`getBoundingClientRect` per ref), `set_viewport`
    (`WebView::set_size_request`). Same JS injection pattern as the
    macOS backend; the DOM-walker payload is shared via the
    `snapshot_dom_walker.js` `include_str!`. Other primitives
    (`save_auth`, `load_auth`) stay `NotImplemented`.
  - **Linux `vs serve` wiring.** `vs-cli/src/serve.rs` now has a
    third platform path (`cfg(target_os = "linux")`): GTK4 init on
    the OS main thread, WpeBackend constructed with the `--home`
    captures dir, tokio runtime spawned on a worker thread,
    `MainThreadDispatcher` drains engine jobs between iterations of
    the GLib main context. Mirrors the macOS shape (NSApp +
    NSRunLoop) with the equivalent GTK/GLib primitives.
  - **Windows Webview2Backend skeleton** (`backend/webview2.rs`,
    new, `cfg(target_os = "windows")`). Real `webview2-com` +
    `windows-rs` deps wired in. Engine trait shape, `W2Page` state
    holder, `parse_role` + `parse_snapshot` + DOM walker
    `include_str!` are present. `open` and `snapshot` documented
    with the COM dance required (`CreateCoreWebView2Environment` →
    `CreateCoreWebView2Controller` → `Navigate` → `NavigationCompleted`
    → `ExecuteScript`) but currently return `NotImplemented` —
    the message-loop integration with `MainThreadDispatcher` is the
    last unimplemented piece. Linux + macOS builds verified clean
    with the Windows module gated out.
  - **Cargo dep coordination.** `webkit6 = "0.6"` pulls
    `gtk4 = "0.11"` transitively; vs-cli now matches that version
    (and `glib = "0.22"`) on Linux to avoid the `links = "gtk-4"`
    duplicate-package conflict. `webview2-com = "0.39"` and
    `windows = "0.62"` (with the Win32 features used by WebView2:
    Foundation, COM, Threading, WindowsAndMessaging, Graphics_Gdi)
    on Windows.
  - **Test count: 151.** Same as before; all gates green
    (fmt / clippy `-D warnings` / workspace test) on macOS. Linux
    and Windows paths are structurally complete, gated behind
    target cfg, and waiting for CI verification with the matching
    system packages installed.
- M6: real browser backends — no more stubs.
  - **macOS WkBackend** (`vs-engine-webkit/src/backend/webkit.rs`,
    new). Real `WKWebView` driven via `objc2` + `objc2-web-kit`.
    All seven primitives: `open` (real navigation, custom
    `WKNavigationDelegate` waiting on `didFinishNavigation:` /
    `didFailNavigation:`), `snapshot` (injected JS DOM walker stamps
    `data-vs-ref` attributes for stable refs across calls, parsed
    JSON → `Tree`), `act` (Click/Fill/Scroll/Key/Submit/Hover/Focus
    via JS dispatch on the ref'd element), `wait` (Stable, Text,
    RefAppears, RefGone — JS predicate poll), `capture` (real
    `takeSnapshotWithConfiguration:` → NSImage → NSBitmapImageRep
    → PNG, written to a configurable directory), `layout`
    (`getBoundingClientRect` per ref via JS), `set_viewport`
    (`setFrame:` on the WKWebView).
  - **macOS NSApp wiring in `vs serve`** (`vs-cli/src/serve.rs`,
    rewritten under `cfg(target_os = "macos")`). `NSApplication` now
    runs on the OS main thread; the tokio runtime is spawned on a
    worker thread. Engine calls flow from tokio → mpsc channel →
    main thread, where they're drained between `NSRunLoop`
    slices via the new `MainThreadDispatcher`. Existing 19-primitive
    e2e test (`vs-cli/tests/e2e_cli.rs`) now runs against the real
    WebKit-backed daemon and passes.
  - **`EngineRuntime::dispatcher`** (new constructor in
    `vs-engine-webkit/src/runtime.rs`). Builds a runtime handle
    paired with a `MainThreadDispatcher`; lets the daemon issue
    engine calls from tokio workers while the engine itself stays
    pinned to the OS main thread. Complements the existing
    `EngineRuntime::spawn` (worker-thread engine) for backends that
    don'`t require thread pinning.
  - **`Engine` trait dropped its `Send` bound.** WKWebView
    `Retained<>` types and `MainThreadMarker` are intentionally
    `!Send`; the engine never crosses threads in the
    `MainThreadDispatcher` mode, so the bound was unnecessarily
    restrictive.
  - **Linux WpeBackend** (`vs-engine-webkit/src/backend/wpe.rs`,
    new, `cfg(target_os = "linux")`). Real `WebKitGTK 6` via the
    `webkit6` + `glib` crates. Skeleton implements `open`
    (`load_uri` + `connect_load_changed` waiting for
    `LoadEvent::Finished`), `snapshot` (same JS DOM walker via
    `evaluate_javascript`), `close`. Other primitives return
    `EngineError::NotImplemented`. **NOT verified on macOS** — the
    file is excluded from compilation on non-Linux targets via
    `cfg`. Linux CI must validate the build with the matching
    `-dev` packages installed (`libwebkitgtk-6.0-dev`,
    `libgtk-4-dev`, `libsoup-3.0-dev`).
  - **DOM walker JS extracted to a shared file**
    (`crates/vs-engine-webkit/src/backend/snapshot_dom_walker.js`,
    new). Both backends `include_str!` the same payload; they can'`t
    drift out of sync.
  - **`EngineError::NotImplemented`** — new variant
    (`vs-engine-webkit/src/engine.rs`). Distinct from `Unsupported`:
    the platform *can* support the primitive, the port just
    isn'`t there yet. Used by both `WkBackend` and `WpeBackend` for
    primitives that aren'`t live in this milestone.
  - **`short_id` widened from 12 → 24 hex chars**
    (`vs-daemon/src/daemon/mod.rs`). The 12-char form lopped off
    everything after the v7 ms timestamp prefix and reproducibly
    collided when two ids minted in the same millisecond
    (`primitives_10_19::annotate_targets` was failing on every
    run). 24 chars include enough of `rand_b` (62 random bits) that
    same-ms collisions are vanishingly unlikely.
  - **`vs-engine-webkit/examples/wk_smoke.rs`** — runs the real
    WkBackend against a URL (default: `https://example.com`),
    exercises every primitive, prints the canonical `Tree` and
    writes two PNG screenshots. Verified live: example.com loaded,
    Hacker News loaded with full table+row+cell+lnk extraction,
    layout box for "Learn more" link returned `(256, 198, 82×18)`,
    desktop and mobile-viewport screenshots produced.
  - **Test count: 151.** All gates green: fmt, clippy
    `-D warnings`, workspace test. macOS path runs against real
    WebKit; Linux path is structurally complete and waiting for CI
    verification.
- M5 step 5: wire-level conflict tests + binary-driven e2e script.
  - **Two new wire tests** (`vs-daemon/tests/wire.rs`):
    - `wire_stale_token_rejected` — opens a session and a page, sends
      `vs_act` with a fabricated stale token, asserts the response is
      `! STALE_TOKEN <current> <reason>`. Validates the
      optimistic-concurrency contract over the real Unix socket.
    - `wire_idempotent_replay_returns_warning` — sends the same
      `vs_act` twice with the same before-token, asserts the second
      response carries the `? idempotent_hit` warning before the
      success envelope. Validates the audit/idempotency replay path
      end-to-end (CLI → wire → daemon → store).
  - **Binary-driven e2e script** (`vs-cli/tests/e2e_cli.rs`). Uses
    `env!("CARGO_BIN_EXE_vs")` to spawn the actual `vs` binary as
    `vs serve` against a temp $VIBESURFER_HOME, then drives the
    same binary as a CLI through every primitive (1–19, including
    open/close/session-close), then opens the persisted SQLite database
    read-only and asserts on row state: session/page closed, mark
    persisted, annotation attached, audit row for every primitive,
    `vs_act` row carries its `group=login-flow` label, captures
    directory holds at least one PNG. This is the milestone exit gate
    for the agent path: argv → wire → socket → daemon → store.
  - **Test count: 151 (was 148).** Wire tests: 1 → 3. CLI tests now
    include 1 binary-spawning e2e + 2 in-process smoke. All gates
    green: fmt, clippy `-D warnings`, workspace test.
- M5 step 4: file-split refactor + primitives-10-19 integration tests.
  - **Five oversized files split into directory modules.** No file in
    the workspace now exceeds 403 lines (was 1368).
    - `vs-daemon/src/daemon.rs` (1368) →
      `daemon/{mod, audit, responses, lifecycle, page_ops, store_ops,
      engine_ops}.rs`. Largest piece: `engine_ops.rs` at 271 lines.
    - `vs-daemon/src/server.rs` (902) →
      `server/{mod, helpers, lifecycle, page_ops, store_ops,
      engine_ops}.rs`. Largest: 263 lines.
    - `vs-store/src/store.rs` (855) →
      `store/{mod, sessions, pages, refs, marks, annotations,
      actions, auth_blobs, skill_cache, tests}.rs`. Largest: 246
      lines.
    - `vs-protocol/src/delta.rs` (1043) →
      `delta/{mod, apply, diff, tests}.rs`. Largest: 397 lines.
    - `vs-cli/src/commands.rs` (503) →
      `commands/{mod, dispatch, render}.rs`. Largest: 403 lines.
  - Each `Daemon` / `Store` method group lives in its own submodule
    contributing one `impl Daemon { ... }` / `impl Store { ... }`
    block; private helpers exposed as `pub(crate)` / `pub(super)`
    only where actually needed.
  - **Bug fix in `Daemon::viewport`.** Was consuming `force_full`
    inside its own re-snapshot, leaving the *next* `vs_view` as
    `NoChange` instead of `Full`. Now leaves `force_full=true` after
    apply, matching `docs/PROTOCOL.md`'s "next vs_view is a fresh
    full tree" contract. Caught by the new
    `viewport_rebaselines_view` integration test.
  - **13 new integration tests** in
    `vs-daemon/tests/primitives_10_19.rs` covering
    `vs_extract` (table schema + unknown-schema error),
    `vs_mark` (audit trail), `vs_annotate` (page + ref targets),
    `vs_log` (group filter), `vs_skill` (list/show, missing skill,
    real skill body), `vs_capture` (PNG header verification),
    `vs_viewport` (re-baseline regression test), `vs_layout` (one
    box per ref), and `vs_auth` (full save/list/load/clear cycle +
    no-master-key error).
  - **Test count: 148 (was 135).** All gates green: fmt, clippy
    `-D warnings`, test, build.
- M5 step 3: primitives 15–19 + StubEngine extension.
  - **`StubEngine` extension.** `with_capture_dir(path)` builder;
    `capture` writes a 1×1 transparent PNG (option (b) per the M5
    plan) to the configured directory, returns the on-disk path.
    `layout` produces synthetic stacked boxes (one per ref, 320×24
    each). `EngineCapabilities::STUB` updated to advertise
    `renders / honors_viewport / measures_layout / persists_auth`.
  - **`Daemon` configuration builders.** `Daemon::with_captures_dir`,
    `with_skills_dir`, `with_master_key`. Optional fields default to
    sensible values; production wiring lives in `vs-cli::serve` which
    resolves the master key via `MasterKey::resolve` (keyring →
    `~/.vibesurfer/key` fallback).
  - **Primitive 15 — `vs_skill list|show`.** Lists subdirectories of
    `~/.vibesurfer/skills/`; `show <name>` returns the body of
    `<name>/SKILL.md`. Execution dispatch is M6.
  - **Primitive 16 — `vs_capture`.** Wired through to
    `Engine::capture`. Stub returns a real PNG path on disk; M3b/M3c
    will produce real pixels.
  - **Primitive 17 — `vs_viewport`.** Sets viewport via the engine,
    invalidates the page baseline, re-snapshots, returns the new
    token plus a `? viewport_changed <W>x<H>` warning.
  - **Primitive 18 — `vs_layout`.** Computed boxes per ref. Stub
    renders synthetic positions; daemon emits one row per ref on the
    wire (`<ref> x=… y=… w=… h=… visible=… z=…`).
  - **Primitive 19 — `vs_auth save|load|list|clear`.** End-to-end
    auth blob persistence: engine `save_auth` → AES-256-GCM encrypt
    via `vs_store::Store::save_auth` (using the daemon's
    `MasterKey`); reverse on `load`. `load` invalidates the page
    baseline and emits `? auth_loaded <name>`.
  - Wire handlers for all five new primitives in `vs-daemon::server`,
    plus `parse_viewport_spec` covering both presets and `WxH` form.
  - Clap subcommands for all five in `vs-cli::commands`: `vs skill`,
    `vs capture`, `vs viewport`, `vs layout`, `vs auth`.
  - **All 19 primitives now reachable end-to-end** through the CLI
    against the in-process stub engine.
- M5 step 2: AuditGuard refactor + primitives 10–14.
  - **`AuditCtx` + `audit_call` helper.** Each primitive body runs
    inside a closure that receives `&mut AuditCtx`; the wrapper
    records exactly one row in `actions` regardless of `Ok`/`Err`,
    closing the audit-on-error gap flagged at M4 review. The
    13-arg internal `audit()` helper is gone; `audit_from_ctx`
    takes `&AuditCtx` instead.
  - **`ActCall` parameter struct.** `Daemon::act` no longer takes 8
    positional args; callers build an `ActCall { ... }` struct.
    `#[allow(clippy::too_many_arguments)]` retired honestly.
  - **All 10 existing primitives back-ported** to the new pattern:
    `vs_session_open`, `vs_session_close`, `vs_open`, `vs_close`,
    `vs_view`, `vs_read`, `vs_act`, `vs_find`, `vs_wait`, `vs_status`.
  - **Primitive 10 — `vs_extract`.** Schemas: `table` (walk
    `tbl→row→cell`, emit one record per row) and `list` (walk
    `lst→itm/li`, emit `[role, label]`). `form|jsonld|webmcp` return
    `BadRequest "not implemented in stub backend"`; unknown schemas
    error cleanly.
  - **Primitive 11 — `vs_mark`.** Persists `(session, page, ref,
    name)` via `Store::create_mark`. Synthesizes a stub `dom_path`
    of `<role>#<ref>`; real engines will replace this in M3b/M3c.
    Token-fresh check on entry.
  - **Primitive 12 — `vs_annotate`.** Targets `ref:N | mark:NAME |
    page`; thin wrapper over `Store::add_annotation`.
  - **Primitive 14 — `vs_log`.** Slice the audit log via
    `Store::list_actions`; CLI flags `--page`, `--group`, `--since`,
    `--limit` map onto `ActionFilter`.
  - Wire handlers in `vs-daemon::server` + clap subcommands in
    `vs-cli::commands` for all four new primitives.
  - **LSP / clippy now working.** Updated `~/.agented/config.json`
    with `ide.languages.rust.servers[].init_options` carrying
    `linkedProjects` (pointing at the workspace `Cargo.toml`) and
    `check.command = "clippy"`. Inline `diag` lines now surface
    clippy lints on writes (caught a missing match arm during this
    milestone before cargo would have).

  Remaining for M5: primitives 15–19 (skill, capture, viewport,
  layout, auth), end-to-end CLI script over the 19, wire-test
  additions for stale-token and idempotency.
- `vs-cli` crate (M5 step 1): CLI scaffolding.
  - `clap`-derived `Cli` with subcommands for primitives 1–9 plus
    `status`. Global flags: `--session`, `--socket`, `--home`,
    `--no-spawn`, `--json`.
  - `client::Client` — synchronous Unix-socket round-trip (one
    connection per CLI invocation), with `connect_with_retry` for
    immediate-post-spawn races.
  - `active_session` — `~/.vibesurfer/active-session` pointer
    read/write/clear; `vs session-open` writes it on success,
    `vs session-close` clears it.
  - `spawn::spawn_daemon` — detached `vibesurferd` launch (resolves
    the binary via `$VIBESURFERD_BIN`, sibling-of-`vs`, then `$PATH`),
    plus `wait_for_socket` polling.
  - `vs --help` works; `vs status` calls `Daemon::status` (newly
    added; primitive 13).
  - 4 tests: 2 CLI unit (`active_session`) + 2 CLI integration
    (`tests/cli_smoke.rs`) exercising the end-to-end dispatch path
    against an in-process daemon.
  - Deps: `clap` (derive + wrap_help), `anyhow`. Test-only:
    `tempfile`, `tokio` (multi_thread, time), and the daemon stack.

  Remaining for M5 (next iteration): AuditGuard refactor across
  primitives 1–9, primitives 10–19 (extract, mark, annotate, log,
  skill, capture, viewport, layout, auth), end-to-end CLI script
  exercising all 19, wire-test additions for stale-token and
  idempotency.
- M5 architectural cleanup (post-step-1 review):
  - **Single binary.** The `vibesurferd` binary is gone; the `vs`
    binary doubles as the daemon via `vs serve`. `[[bin]]` was
    removed from `vs-daemon/Cargo.toml` and `vs-daemon/src/main.rs`
    deleted. `vs-cli` gained `tokio`, `vs-daemon`, `vs-engine-webkit`,
    `vs-store`, `tracing`, `tracing-subscriber` as regular deps; the
    `serve` module hosts the daemon entrypoint. Auto-spawn re-execs
    `current_exe() serve` (with `$VS_DAEMON_BIN` as an explicit test
    override).
  - **Strict JSON.** `--json` output now goes through `serde_json`
    (RFC-8259 escaping, `to_string_pretty`); the hand-rolled encoder
    is gone. `serde_json` is added to `vs-cli` only — `vs-protocol`
    remains serde-free per ADR 0003.
- `vs-daemon` crate (M4): the integration layer.
  - `Daemon` struct owns a `Store` + `EngineRuntime` + per-session
    in-memory state. One method per primitive 1–9
    (`session_open`, `session_close`, `open`, `close`, `view`, `read`,
    `act`, `find`, `wait`).
  - `tokens::compute` derives the 8-byte `StateToken` from
    `blake3(canonical_tree || url || page_id)`, leveraging
    `vs_protocol::Tree::encode`'s deterministic ordering.
  - `page_state::PageState` tracks per-page caches (`last_tree`,
    `last_token`, `force_full`); `apply_snapshot` returns a
    `ViewForm` (`Full` / `Delta` / `NoChange`) for `vs_view`.
  - `redact::redact_args` masks flags whose names match
    `password|token|secret|key|auth` before the audit log.
  - Idempotency cache check on every `vs_act`; cache hits return
    `? idempotent_hit` without re-executing the engine work.
  - Token freshness check on every `vs_act`; mismatch yields
    `! STALE_TOKEN <current> mutate`.
  - Audit row written for every primitive call (success or failure)
    via `Store::record_action` before returning.
  - `server::serve` runs an async `tokio::net::UnixListener`,
    dispatching wire requests via `spawn_blocking` so the engine
    thread never blocks Tokio workers.
  - `vibesurferd` binary: tracing, store at `~/.vibesurfer/state.db`,
    `EngineRuntime::spawn(StubEngine::new)`, socket at
    `~/.vibesurfer/daemon.sock`. Real WebKit backends arrive in
    M3b / M3c.
  - 24 tests: 19 unit + 5 in-process integration
    (`tests/end_to_end.rs`) + 1 wire-level integration
    (`tests/wire.rs`) exercising actual Unix socket I/O.
  - Deps: `tokio`, `blake3`, `thiserror`, `anyhow`, `tracing`,
    `tracing-subscriber`, `uuid` (v7); test-only `tempfile` and the
    tokio test-util feature.
- `vs-engine-webkit` crate (M3a): the engine layer's architectural
  contract.
  - `Engine` trait + supporting types (`PageHandle`, `ActTarget`,
    `Action`, `WaitCondition`, `CaptureScope`, `Viewport` with M0
    presets, `LayoutBox`, `EngineCapabilities`, `EngineError`).
  - `EngineRuntime` pins the engine to a dedicated OS thread via
    `std::sync::mpsc` channels. Synchronous facade for every trait
    method; drop-safe shutdown joins the thread.
  - `backend::stub::StubEngine` — in-process placeholder that satisfies
    the trait. Lets M4 (daemon) proceed against a real `Engine` impl
    without WebKit on the developer's machine.
  - 18 tests: 16 unit + 2 integration (`tests/runtime_round_trip.rs`)
    exercising a full primitive sequence through the runtime + stub.
  - Real WebKit backends deferred to M3b (WPE on Linux) and M3c
    (system WebKit on macOS); ROADMAP updated.

- `vs-protocol` crate (M1): full encoder/decoder for the wire format.
  Modules: `codes` (Role, Op, ErrorCode, WarningCode), `tree` (Ref,
  Node, Tree, indented full-tree format), `delta` (DeltaOp + encode,
  parse, apply, diff), `envelope` (StateToken, Warning, Envelope,
  ResponseHead), `request` (Request line). 63 tests including 3
  proptest cases: tree round-trip, `apply(diff(A, B), A) == B` via
  random mutations, and DeltaOp encode round-trip. Workspace deps:
  `thiserror = "2"`, `proptest = "1"` (dev).
- `vs-store` crate (M2): SQLite-backed durable state.
  - Numbered migrations (`migrations/0001_initial.sql`) creating all
    eight tables (sessions, pages, refs, marks, annotations, actions,
    auth_blobs, skill_cache) plus `_migrations` bookkeeping. WAL mode,
    `synchronous=NORMAL`, foreign keys on.
  - Full CRUD via `Store` for every table, with typed domain mirrors
    in `vs_store::types`.
  - AES-256-GCM auth blobs via `ring`. `MasterKey` resolves OS keyring
    (service `vibesurfer`, account `default`) → `~/.vibesurfer/key`
    fallback. Inner bytes never reach `Debug`.
  - Idempotency cache: `Store::lookup_idempotent` matches on
    `(page_id, before_token, args_hash)` with a configurable TTL
    (`IDEMPOTENCY_TTL_SECS = 30`). Failed actions are never returned.
  - 24 tests: 21 unit (auth, sessions, pages, refs, marks,
    annotations, actions, idempotency, skill cache) + 3 file-backed
    integration tests under `tests/end_to_end.rs`.
  - Deps: `rusqlite = "0.39"` (bundled), `ring = "0.17"`,
    `keyring = "3"` (per-platform native features),
    `thiserror = "2"`, `tempfile = "3"` (dev).

## [0.0.1] - 2026-05-06

### Added

- Cargo workspace with five crate stubs: `vs-cli`, `vs-daemon`,
  `vs-protocol`, `vs-store`, `vs-engine-webkit`.
- GitHub Actions CI: fmt + clippy on Linux; test + build on a
  `[ubuntu-latest, macos-latest]` matrix. macOS is a peer first-class
  target from M0.
- MIT `LICENSE`.
- Documentation skeleton: `PROTOCOL.md`, `ARCHITECTURE.md`, `ROADMAP.md`,
  `PRIMITIVES.md`, `SKILL.md`, `codes.md`, and five ADRs in
  `docs/decisions/`.
- Empty placeholder directories for `fixtures/`, `tests/`, `skills/`, and
  `crates/vs-store/migrations/`.

This release intentionally contains no working browser code. The aim is to
establish the workspace shape and the documentation that drives every
subsequent milestone.
