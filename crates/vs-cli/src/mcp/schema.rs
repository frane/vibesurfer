#![allow(clippy::too_many_lines)]
//! The JSON Schema of every MCP tool, for `tools/list`.
//!
//! Every definition is sent to the model on every request, so the list
//! is kept small: related commands share one tool with an `op`
//! (`vs_pointer`, `vs_prompt`, `vs_record`, `vs_session`, `vs_status`,
//! `vs_mark`), and the long how-to lives in the skill, not here.
//! [`super::tools::canonical`] maps each merged call onto the per-command
//! tool names, which `tools/call` still accepts.

use serde_json::{json, Value};

/// JSON Schema list for `tools/list`.
/// `ui` adds the MCP Apps wiring (SEP-1865): `_meta.ui` on vs_watch
/// pointing at the live panel, plus the app-only vs_live_frame tool
/// the panel polls. Off unless the client declared the
/// `io.modelcontextprotocol/ui` extension — no schema tax otherwise.
pub fn list(ui: bool) -> Vec<Value> {
    let mut tools = base_tools();
    if ui {
        for t in &mut tools {
            if t["name"] == "vs_watch" {
                t["_meta"] = json!({ "ui": { "resourceUri": LIVE_PANEL_URI } });
            }
        }
        let mut frame = tool(
            "vs_live_frame",
            "One live frame of a page as an image block. Polled by the live panel; not for the model.",
            obj(&[page()]),
        );
        frame["_meta"] = json!({ "ui": { "visibility": ["app"] } });
        tools.push(frame);
    }
    tools
}

/// URI of the live-view panel resource.
pub const LIVE_PANEL_URI: &str = "ui://vibesurfer/live-panel";

const MODE: &str = "human (default) | careful | robotic.";

fn page() -> (&'static str, Value) {
    ("page", str_prop("", true))
}

fn token() -> (&'static str, Value) {
    ("token", str_prop("State token from the last read.", true))
}

fn opt_token() -> (&'static str, Value) {
    ("token", str_prop("State token from the last read.", false))
}

fn base_tools() -> Vec<Value> {
    vec![
        tool("vs_session", "Open (default) or close a session.", obj(&[
            ("op", str_prop("open | close.", false)),
            ("isolated", bool_prop("Own in-memory cookie jar.", false)),
            ("lean", bool_prop("No images, fonts, media: less memory.", false)),
            ("intercept", bool_prop("Route through the daemon proxy for vs_net.", false)),
            ("popups", bool_prop("New windows become pages.", false)),
            ("ignore_https_errors", bool_prop("With intercept: accept any certificate.", false)),
            ("policy", str_prop("Policy id.", false)),
            ("all", bool_prop("close: every session.", false)),
            ("idle_for", str_prop("close: those idle this long (2h).", false)),
        ])),
        tool("vs_open", "Open a URL in a new page, or in `page` in place (faster).", obj(&[
            ("url", str_prop("", true)),
            ("page", str_prop("Navigate this page instead.", false)),
            ("capture", bool_prop("Attach a screenshot.", false)),
        ])),
        tool("vs_close", "Close a page.", obj(&[page()])),
        tool("vs_view", "A11y tree of a page: full first, deltas after. With ref, that node's full text; with schema (list | table, needs token), structured data.", obj(&[
            page(),
            ("full", bool_prop("", false)),
            ("ref", uint_prop("", false)),
            ("schema", str_prop("", false)),
            opt_token(),
        ])),
        tool("vs_act", "Act on a ref or mark: click | fill | scroll | key | submit | hover | focus.", obj(&[
            page(),
            ("op", str_prop("", true)),
            ("ref", uint_prop("Ref, or give `mark`.", false)),
            ("mark", str_prop("Mark name.", false)),
            ("value", str_prop("Text for fill, chord for key.", false)),
            token(),
            ("group", str_prop("Audit group label.", false)),
            ("mode", str_prop("careful (default) | human | robotic.", false)),
            ("capture", bool_prop("Attach a screenshot.", false)),
        ])),
        tool("vs_pointer", "Trusted mouse input at CSS px: move | click | hover | drag (to x2,y2) | down | up (press, release) | wheel (dx,dy) | drop (files, data).", obj(&[
            page(),
            ("op", str_prop("", true)),
            ("x", num_prop("", true)),
            ("y", num_prop("", true)),
            ("x2", num_prop("", false)),
            ("y2", num_prop("", false)),
            ("dx", num_prop("", false)),
            ("dy", num_prop("", false)),
            opt_token(),
            ("mode", str_prop(MODE, false)),
            ("button", str_prop("left | right | middle.", false)),
            ("count", num_prop("2 or 3: multi-click.", false)),
            ("modifiers", str_prop("shift,ctrl,alt,meta.", false)),
            ("files", json!({ "type": "array", "items": { "type": "string" } })),
            ("data", json!({ "type": "object", "description": "MIME type to string." })),
        ])),
        tool("vs_type", "Trusted keystrokes into the focused element.", obj(&[
            page(),
            ("text", str_prop("", true)),
            ("secret", bool_prop("Redact in the audit log.", false)),
            ("mode", str_prop(MODE, false)),
        ])),
        tool("vs_wait", "Wait for stable | text | ref-appears | ref-gone | net-idle | token-change.", obj(&[
            page(),
            ("cond", str_prop("", true)),
            ("value", str_prop("Text or ref.", false)),
            ("timeout", uint_prop("ms, default 5000.", false)),
        ])),
        tool("vs_find", "Search text across the session's pages.", obj(&[
            ("query", str_prop("", true)),
        ])),
        tool("vs_capture", "Screenshot: viewport, a ref, or full_page. Reports scale=S: image px / S = CSS px.", obj(&[
            page(),
            ("ref", uint_prop("Element to capture.", false)),
            ("full_page", bool_prop("Whole document.", false)),
        ])),
        tool("vs_prompt", "Values from the human, never seen by you. form: relay the url, then op wait with the form id (TIMEOUT means call wait again). input: one field via the terminal. confirm: Enter to proceed. pending_url: one form for every pending entry.", obj(&[
            ("op", str_prop("form | wait | input | confirm | pending_url.", true)),
            ("page", str_prop("", false)),
            ("fields", json!({
                "type": "array",
                "description": "form: fields in fill order.",
                "items": {
                    "type": "object",
                    "properties": {
                        "ref": {"type": "integer"},
                        "label": {"type": "string"},
                        "secret": {"type": "boolean"}
                    },
                    "required": ["ref", "label"]
                }
            })),
            ("form", str_prop("wait: form id.", false)),
            ("ref", uint_prop("input: field.", false)),
            ("message", str_prop("Text shown.", false)),
            ("secret", bool_prop("", false)),
            opt_token(),
            ("timeout_ms", uint_prop("", false)),
            ("group", str_prop("", false)),
        ])),
        tool("vs_watch", "Live-view URL of a page for the human.", obj(&[page()])),
        tool("vs_record", "Record a page to MP4 (start, then stop for the path).", obj(&[
            page(),
            ("op", str_prop("start | stop.", true)),
            ("fps", uint_prop("1-30.", false)),
            ("width", uint_prop("", false)),
            ("retina", bool_prop("", false)),
            ("format", str_prop("mp4 | webm.", false)),
        ])),
        tool("vs_download", "Save a file to disk. With url, fetched inside the page with its cookies; without, the newest download the page started.", obj(&[
            page(),
            ("url", str_prop("", false)),
            ("dest", str_prop("File name.", false)),
            ("list", bool_prop("", false)),
            ("id", uint_prop("Entry from list.", false)),
            ("timeout_ms", uint_prop("", false)),
        ])),
        tool("vs_auth", "Saved logins: save | load | list | clear | import | webauthn, args in rest. cookies: rest [page, list | set | clear, json].", obj(&[
            ("sub", str_prop("", true)),
            ("rest", json!({ "type": "array", "items": { "type": "string" } })),
        ])),
        tool("vs_inspect", "Engine state: console | network | request | eval | storage | scripts | script | dom | performance | response | cookie-events | init-script.", obj(&[
            page(),
            ("kind", str_prop("", true)),
            ("args", json!({ "type": "array", "items": { "type": "string" }, "description": "[expr] for eval, [source] for init-script." })),
            ("frame", str_prop("eval: subframe URL or #N.", false)),
            ("since", str_prop("", false)),
            ("level", str_prop("", false)),
            ("status", str_prop("", false)),
            ("max", str_prop("", false)),
            ("full", bool_prop("", false)),
            ("unsafe_log", bool_prop("", false)),
        ])),
        tool("vs_net", "Intercept sessions: poll (wait_ms) | route (state on/off) | continue | fulfill | abort | fetch | body | dialog (action accept/dismiss, text). Ops but poll and route take id.", obj(&[
            ("op", str_prop("", true)),
            ("id", uint_prop("", false)),
            ("wait_ms", uint_prop("", false)),
            ("state", str_prop("", false)),
            ("action", str_prop("", false)),
            ("text", str_prop("", false)),
            ("url", str_prop("", false)),
            ("method", str_prop("", false)),
            ("headers", json!({ "type": "array", "items": { "type": "string" }, "description": "\"name: value\" lines." })),
            ("body_b64", str_prop("", false)),
            ("status", uint_prop("", false)),
            ("error", str_prop("", false)),
        ])),
        tool("vs_viewport", "Set the viewport (spec: preset or WxH), or with refs get their layout boxes.", obj(&[
            page(),
            ("spec", str_prop("", false)),
            ("dpr", uint_prop("", false)),
            ("zoom", num_prop("", false)),
            ("refs", json!({ "type": "array", "items": { "type": "integer" } })),
        ])),
        tool("vs_mark", "Name a ref (then act on mark:NAME), or annotate a target (ref:N | mark:NAME | page) with key/value.", obj(&[
            ("page", str_prop("", false)),
            ("ref", uint_prop("", false)),
            ("name", str_prop("", false)),
            opt_token(),
            ("target", str_prop("", false)),
            ("key", str_prop("", false)),
            ("value", str_prop("", false)),
        ])),
        tool("vs_status", "Sessions and pages. op log: audit log (page, group, since, limit). op skill: skills (name to show one).", obj(&[
            ("op", str_prop("status | log | skill.", false)),
            ("page", str_prop("", false)),
            ("group", str_prop("", false)),
            ("since", uint_prop("", false)),
            ("limit", uint_prop("", false)),
            ("name", str_prop("", false)),
        ])),
    ]
}

fn tool(name: &str, description: &str, schema: Value) -> Value {
    let mut t = json!({ "name": name, "description": description });
    t["inputSchema"] = schema;
    t
}

fn obj(props: &[(&str, Value)]) -> Value {
    let mut properties = serde_json::Map::new();
    let mut required = Vec::new();
    for (name, schema) in props {
        let mut schema = schema.clone();
        // The `*_prop` helpers tag the property with a sentinel
        // `required: true`. We hoist that into the parent object's
        // `required` array (where JSON Schema 2020-12 expects it)
        // and strip it from the property itself — leaving it inline
        // produces a schema that the Anthropic API rejects as
        // invalid.
        let is_required = schema
            .as_object_mut()
            .and_then(|m| m.remove("required"))
            .and_then(|v| v.as_bool())
            == Some(true);
        properties.insert((*name).into(), schema);
        if is_required {
            required.push(Value::String((*name).into()));
        }
    }
    // No `additionalProperties: false` and no empty `required`: both
    // are bytes on every request, and the builder ignores unknown keys.
    let mut o = json!({ "type": "object", "properties": properties });
    if !required.is_empty() {
        o["required"] = Value::Array(required);
    }
    o
}

/// A property schema with its description, marked for [`obj`] to hoist
/// into the parent's `required` list when `required`. An empty
/// description is left out: the property name says it.
fn prop(mut v: Value, desc: &str, required: bool) -> Value {
    if !desc.is_empty() {
        v["description"] = desc.into();
    }
    if required {
        v["required"] = Value::Bool(true);
    }
    v
}

fn str_prop(desc: &str, required: bool) -> Value {
    prop(json!({ "type": "string" }), desc, required)
}

fn uint_prop(desc: &str, required: bool) -> Value {
    prop(json!({ "type": "integer" }), desc, required)
}

fn num_prop(desc: &str, required: bool) -> Value {
    prop(json!({ "type": "number" }), desc, required)
}

fn bool_prop(desc: &str, required: bool) -> Value {
    prop(json!({ "type": "boolean" }), desc, required)
}
