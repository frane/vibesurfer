//! Accessibility snapshots for test clients (`vs_aria`): render a
//! subtree of the daemon's a11y tree as indented text, and match a
//! hand-written template against it (Playwright's `ariaSnapshot` and
//! `toMatchAriaSnapshot`). Moved from testsurfer's `src/aria.ts`.
//!
//! Template format, one node per line, children indented under a
//! trailing colon:
//!
//! ```text
//! - heading "Todos" [level=1]
//! - list:
//!   - listitem "Buy milk"
//!   - listitem /walk/i
//! - checkbox "Done" [checked]
//! ```
//!
//! A role is an ARIA role name (or a wire role code). The name is a
//! quoted string, matched whole after whitespace is collapsed, or a
//! `/regex/flags`; leaving it out matches any name. `[level=N]` and
//! `[checked]` constrain attributes. Matching is structural but
//! forgiving: siblings in document order, a child at any depth under its
//! parent, unmentioned nodes ignored.

use std::collections::BTreeMap;

use regex::{Regex, RegexBuilder};
use vs_protocol::{Node, Ref};

/// ARIA role names and the wire role codes that carry them.
const ROLE_TO_CODES: &[(&str, &[&str])] = &[
    ("document", &["doc"]),
    ("button", &["btn"]),
    ("link", &["lnk"]),
    ("textbox", &["tf", "ta"]),
    ("combobox", &["sel"]),
    ("checkbox", &["chk"]),
    ("radio", &["rad"]),
    ("img", &["img"]),
    ("image", &["img"]),
    ("heading", &["hd"]),
    ("paragraph", &["p"]),
    ("listitem", &["li"]),
    ("list", &["lst"]),
    ("table", &["tbl"]),
    ("row", &["row"]),
    ("cell", &["cell"]),
    ("columnheader", &["hdr"]),
    ("navigation", &["nav"]),
    ("form", &["frm"]),
    ("dialog", &["dlg"]),
    ("menuitem", &["itm"]),
    ("tab", &["itm"]),
    ("option", &["itm"]),
    ("region", &["sec"]),
    ("article", &["art"]),
    ("main", &["mn"]),
    ("iframe", &["ifr"]),
    ("generic", &["el"]),
];

/// Role name for a wire code (the first role listed for it), or the code.
fn role_name(code: &str) -> &str {
    match code {
        "lbl" => "label",
        "hdr" => "banner",
        _ => ROLE_TO_CODES
            .iter()
            .find(|(_, codes)| codes.contains(&code))
            .map_or(code, |(r, _)| r),
    }
}

fn role_matches(want: &str, code: &str) -> bool {
    want == code
        || ROLE_TO_CODES.iter().any(|(r, codes)| *r == want && codes.contains(&code))
        // `banner` (page header) shares the wire code with columnheader.
        || (want == "banner" && code == "hdr")
}

fn normalize(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A name in a template: exact (after collapsing whitespace) or a pattern.
#[derive(Debug, Clone)]
pub enum NameMatch {
    Exact(String),
    Pattern(Regex),
}

#[derive(Debug, Clone)]
pub struct TemplateNode {
    role: String,
    name: Option<NameMatch>,
    attrs: BTreeMap<String, String>,
    children: Vec<TemplateNode>,
}

/// `"..."` with `\` escapes at the start of `s`: the unescaped text and the rest.
fn quoted(s: &str) -> Option<(String, &str)> {
    let mut out = String::new();
    let mut chars = s.strip_prefix('"')?.char_indices();
    while let Some((i, c)) = chars.next() {
        match c {
            '\\' => out.push(chars.next()?.1),
            '"' => return Some((out, &s[i + 2..])),
            c => out.push(c),
        }
    }
    None
}

/// `/source/flags` at the start of `s`.
fn pattern(s: &str) -> Option<(Regex, &str)> {
    let body = s.strip_prefix('/')?;
    let mut escaped = false;
    let end = body
        .char_indices()
        .find(|(_, c)| {
            let stop = *c == '/' && !escaped;
            escaped = *c == '\\' && !escaped;
            stop
        })?
        .0;
    let source = &body[..end];
    let rest = &body[end + 1..];
    let flags_end = rest
        .find(|c: char| !c.is_ascii_lowercase())
        .unwrap_or(rest.len());
    let flags = &rest[..flags_end];
    let re = RegexBuilder::new(source)
        .case_insensitive(flags.contains('i'))
        .multi_line(flags.contains('m'))
        .dot_matches_new_line(flags.contains('s'))
        .build()
        .ok()?;
    Some((re, &rest[flags_end..]))
}

/// Parse a template. Errors with the line number on malformed input.
pub fn parse_template(text: &str) -> Result<Vec<TemplateNode>, String> {
    let mut roots: Vec<TemplateNode> = Vec::new();
    // The open ancestors, by indent: (indent, path of child indexes from the roots).
    let mut stack: Vec<(usize, Vec<usize>)> = Vec::new();
    for (i, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        let indent = raw.len() - raw.trim_start().len();
        let bad = || {
            format!(
                "aria template line {}: expected \"- role ...\", got {line:?}",
                i + 1
            )
        };
        let body = line
            .strip_prefix('-')
            .filter(|b| b.starts_with(char::is_whitespace))
            .ok_or_else(bad)?
            .trim_start();
        let role_end = body
            .find(|c: char| !c.is_ascii_alphabetic())
            .unwrap_or(body.len());
        if role_end == 0 {
            return Err(bad());
        }
        let role = body[..role_end].to_string();
        let mut rest = body[role_end..].trim();
        if let Some(r) = rest.strip_suffix(':') {
            rest = r.trim();
        }
        let mut name = None;
        if let Some((s, r)) = quoted(rest) {
            name = Some(NameMatch::Exact(s));
            rest = r.trim();
        } else if let Some((re, r)) = pattern(rest) {
            name = Some(NameMatch::Pattern(re));
            rest = r.trim();
        }
        let mut attrs = BTreeMap::new();
        let mut scan = rest;
        while let Some(open) = scan.find('[') {
            let Some(close) = scan[open..].find(']') else {
                break;
            };
            let inner = &scan[open + 1..open + close];
            let (k, v) = inner.split_once('=').unwrap_or((inner, ""));
            if !k.is_empty() && k.chars().all(|c| c.is_ascii_lowercase()) {
                attrs.insert(k.to_string(), v.to_string());
            }
            scan = &scan[open + close + 1..];
        }
        let node = TemplateNode {
            role,
            name,
            attrs,
            children: Vec::new(),
        };
        while stack.last().is_some_and(|(ind, _)| *ind >= indent) {
            stack.pop();
        }
        // The node goes under its parent (found by its index path), or at the top.
        let mut path = stack.last().map(|(_, p)| p.clone()).unwrap_or_default();
        let mut list = &mut roots;
        for &ix in &path {
            list = &mut list[ix].children;
        }
        list.push(node);
        path.push(list.len() - 1);
        stack.push((indent, path));
    }
    Ok(roots)
}

/// The texts a node is known by: its label, and a form field's `<label>` text.
fn names(n: &Node) -> Vec<String> {
    let mut out = vec![normalize(&n.label)];
    if let Some(l) = n.attrs.get("lbl") {
        out.push(normalize(l));
    }
    out
}

fn node_matches(t: &TemplateNode, n: &Node) -> bool {
    if !role_matches(&t.role, n.role.as_str()) {
        return false;
    }
    if let Some(want) = &t.name {
        let ok = names(n).iter().any(|s| match want {
            NameMatch::Exact(w) => *s == normalize(w),
            NameMatch::Pattern(re) => re.is_match(s),
        });
        if !ok {
            return false;
        }
    }
    t.attrs.iter().all(|(k, v)| {
        if k == "checked" {
            (n.attrs.get("checked").map(String::as_str) == Some("1"))
                == (v.is_empty() || v == "true")
        } else {
            n.attrs.get(k) == Some(v)
        }
    })
}

/// Descendants of the scope in document order, each with the index just past its subtree.
fn flatten<'a>(scope: &[&'a Node]) -> Vec<(&'a Node, usize)> {
    fn visit<'a>(n: &'a Node, out: &mut Vec<(&'a Node, usize)>) {
        let at = out.len();
        out.push((n, 0));
        for c in &n.children {
            visit(c, out);
        }
        out[at].1 = out.len();
    }
    let mut out = Vec::new();
    for n in scope {
        visit(n, &mut out);
    }
    out
}

/// Template siblings, in order, against a document-ordered list; backtracks.
fn match_seq(flat: &[(&Node, usize)], from: usize, to: usize, tmpl: &[TemplateNode]) -> bool {
    let Some((head, tail)) = tmpl.split_first() else {
        return true;
    };
    (from..to).any(|i| {
        let (node, end) = flat[i];
        node_matches(head, node)
            && match_seq(flat, i + 1, end, &head.children)
            && match_seq(flat, end, to, tail)
    })
}

/// Whether the template matches somewhere within the scope's subtrees.
#[must_use]
pub fn matches(scope: &[&Node], template: &[TemplateNode]) -> bool {
    let flat = flatten(scope);
    match_seq(&flat, 0, flat.len(), template)
}

/// The scope as template text. Unnamed generic wrappers are dropped and
/// their children lifted, so the output pastes back in as a template.
#[must_use]
pub fn render(scope: &[&Node]) -> String {
    fn visit(n: &Node, depth: usize, lines: &mut Vec<String>) {
        let code = n.role.as_str();
        let label = normalize(&n.label);
        if code == "doc" || (code == "el" && label.is_empty()) {
            for c in &n.children {
                visit(c, depth, lines);
            }
            return;
        }
        let mut line = format!("{}- {}", "  ".repeat(depth), role_name(code));
        // A form field's label is its value; show the <label> text when there is one.
        let shown = n.attrs.get("lbl").map_or(label, |l| normalize(l));
        if !shown.is_empty() {
            line.push(' ');
            line.push_str(&serde_json::Value::String(shown).to_string());
        }
        if let Some(l) = n.attrs.get("level") {
            line.push_str(" [level=");
            line.push_str(l);
            line.push(']');
        }
        if n.attrs.get("checked").map(String::as_str) == Some("1") {
            line.push_str(" [checked]");
        }
        let at = lines.len();
        lines.push(line);
        for c in &n.children {
            visit(c, depth + 1, lines);
        }
        if lines.len() > at + 1 {
            lines[at].push(':');
        }
    }
    let mut lines = Vec::new();
    for n in scope {
        visit(n, 0, &mut lines);
    }
    lines.join("\n")
}

/// The nodes with these refs, in document order.
#[must_use]
pub fn find<'a>(roots: &'a [Node], refs: &[Ref]) -> Vec<&'a Node> {
    fn walk<'a>(n: &'a Node, refs: &[Ref], out: &mut Vec<&'a Node>) {
        if refs.contains(&n.r) {
            out.push(n);
            return;
        }
        for c in &n.children {
            walk(c, refs, out);
        }
    }
    let mut out = Vec::new();
    for n in roots {
        walk(n, refs, &mut out);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use vs_protocol::Role;

    fn node(r: u32, role: Role, label: &str, children: Vec<Node>) -> Node {
        let mut n = Node::leaf(Ref(r), role, label);
        n.children = children;
        n
    }

    #[test]
    fn renders_and_matches_a_tree() {
        let root = node(
            1,
            Role::Doc,
            "",
            vec![
                node(2, Role::Btn, "Pay", vec![]),
                node(
                    3,
                    Role::Nav,
                    "Main",
                    vec![node(
                        4,
                        Role::El,
                        "",
                        vec![node(5, Role::Lnk, "Home", vec![])],
                    )],
                ),
            ],
        );
        let scope: Vec<&Node> = vec![&root];
        assert_eq!(
            render(&scope),
            "- button \"Pay\"\n- navigation \"Main\":\n  - link \"Home\""
        );
        let t =
            parse_template("\n  - button \"Pay\"\n  - navigation \"Main\":\n    - link \"Home\"\n")
                .unwrap();
        assert!(matches(&scope, &t));
        let t = parse_template("- navigation /main/i:\n  - link").unwrap();
        assert!(matches(&scope, &t));
        let wrong = parse_template("- navigation:\n  - button \"Pay\"").unwrap();
        assert!(!matches(&scope, &wrong));
        assert!(parse_template("button").is_err());
    }
}
