//! The script half of a native drop. Every engine delivers the drop as
//! trusted OS input; this keeps the drop's data on its `DataTransfer`
//! the way Playwright's drop does: string items of MIME types the OS
//! pasteboard has no slot for, strings next to files (WebKit shows a
//! file drag only as `Files`), every string after the event ends (a
//! native `DataTransfer` empties then), and the files themselves where
//! the engine delivers none (WebKitGTK from an X11 source).

use base64::Engine as _;

use crate::engine::DropData;

/// Files larger than this are left to the engine alone.
const FALLBACK_FILE_LIMIT: u64 = 64 << 20;

const SHIM: &str = include_str!("drop_shim.js");

/// `"true"` once a trusted drop took the data [`install_js`] left
/// pending (the page got its `drop` event).
#[allow(dead_code)] // used by the WebView2 backend
pub(crate) const CONSUMED_JS: &str =
    "String(!!(window.__vsDrop && window.__vsDrop.pending === null))";

/// Whether a drop holds only string types the OS drag has no slot for
/// (`text/url`, `application/x-...`). WebKitGTK and WebView2 start no
/// drag for data with no type they know, so the native drag then carries
/// an empty `text/plain`, which the script hides from the page.
pub(crate) fn needs_carrier(data: &DropData) -> bool {
    data.files.is_empty()
        && !data.items.is_empty()
        && !data.items.iter().any(|(m, _)| {
            matches!(
                m.to_ascii_lowercase().as_str(),
                "text/plain" | "text/html" | "text/uri-list"
            )
        })
}

/// The script to run before the native drop, or `None` when the drop
/// carries nothing.
pub(crate) fn install_js(data: &DropData) -> Option<String> {
    let extra: serde_json::Map<String, serde_json::Value> = data
        .items
        .iter()
        .map(|(k, v)| (k.to_ascii_lowercase(), serde_json::Value::String(v.clone())))
        .collect();
    let files: Vec<serde_json::Value> = data.files.iter().filter_map(|p| file_spec(p)).collect();
    if extra.is_empty() && files.is_empty() {
        return None;
    }
    Some(
        SHIM.replace("__EXTRA__", &serde_json::Value::Object(extra).to_string())
            .replace("__FILES__", &serde_json::Value::Array(files).to_string())
            .replace(
                "__CARRIER__",
                if needs_carrier(data) { "true" } else { "false" },
            ),
    )
}

/// `{name, type, b64}` for one dropped file, or `None` when it can't be
/// read or is too large to inline.
fn file_spec(path: &std::path::Path) -> Option<serde_json::Value> {
    if std::fs::metadata(path).ok()?.len() > FALLBACK_FILE_LIMIT {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    let name = path.file_name()?.to_string_lossy().into_owned();
    Some(serde_json::json!({
        "name": name,
        "type": mime_for(&name),
        "b64": base64::engine::general_purpose::STANDARD.encode(bytes),
    }))
}

/// The MIME type browsers give a dropped file of this name.
fn mime_for(name: &str) -> &'static str {
    let ext = name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "txt" => "text/plain",
        "html" | "htm" => "text/html",
        "css" => "text/css",
        "csv" => "text/csv",
        "js" | "mjs" => "text/javascript",
        "json" => "application/json",
        "xml" => "application/xml",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        _ => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_drop_needs_no_script() {
        assert!(install_js(&DropData::default()).is_none());
    }

    #[test]
    fn custom_types_and_files_are_inlined() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("a.txt");
        std::fs::write(&f, "x").unwrap();
        let data = DropData {
            files: vec![f],
            items: vec![
                ("text/plain".into(), "hi".into()),
                ("application/x-a".into(), "b".into()),
            ],
        };
        let js = install_js(&data).unwrap();
        assert!(
            js.contains(r#""text/plain":"hi""#),
            "strings ride along with files"
        );
        assert!(js.contains(r#""application/x-a":"b""#));
        assert!(js.contains(r#""name":"a.txt""#) && js.contains(r#""type":"text/plain""#));
        assert!(!js.contains("__EXTRA__") && !js.contains("__FILES__"));
        assert!(js.contains("carrier: false"));
    }

    #[test]
    fn only_custom_types_ride_on_a_hidden_carrier() {
        let custom = DropData {
            files: vec![],
            items: vec![("text/url".into(), "https://a".into())],
        };
        assert!(needs_carrier(&custom));
        assert!(install_js(&custom).unwrap().contains("carrier: true"));
        let plain = DropData {
            files: vec![],
            items: vec![
                ("text/url".into(), "https://a".into()),
                ("Text/Plain".into(), "x".into()),
            ],
        };
        assert!(!needs_carrier(&plain));
        assert!(!needs_carrier(&DropData::default()));
    }
}
