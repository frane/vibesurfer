//! Lean pages on WebView2: images, fonts and media are answered with a
//! 403 before they reach the network, the kinds the WebKit engines'
//! content rules block.

use webview2_com::Microsoft::Web::WebView2::Win32::{
    ICoreWebView2, ICoreWebView2_2, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FONT,
    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_IMAGE, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_MEDIA,
};
use webview2_com::WebResourceRequestedEventHandler;
use windows::core::{w, Interface};
use windows::Win32::System::Com::IStream;

use crate::engine::{EngineError, EngineResult};

pub(super) fn block_resources(web_view: &ICoreWebView2) -> EngineResult<()> {
    let err = |what: &str, e: windows::core::Error| EngineError::Other(format!("{what}: {e}"));
    for kind in [
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_IMAGE,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FONT,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_MEDIA,
    ] {
        unsafe { web_view.AddWebResourceRequestedFilter(w!("*"), kind) }
            .map_err(|e| err("AddWebResourceRequestedFilter", e))?;
    }
    let v2: ICoreWebView2_2 = web_view
        .cast()
        .map_err(|e| err("cast to ICoreWebView2_2", e))?;
    let env = unsafe { v2.Environment() }.map_err(|e| err("Environment", e))?;
    let handler = WebResourceRequestedEventHandler::create(Box::new(move |_sender, args| {
        let Some(args) = args else { return Ok(()) };
        let resp =
            unsafe { env.CreateWebResourceResponse(None::<&IStream>, 403, w!("Blocked"), w!("")) }?;
        unsafe { args.SetResponse(&resp) }?;
        Ok(())
    }));
    let mut token: i64 = 0;
    unsafe { web_view.add_WebResourceRequested(&handler, &raw mut token) }
        .map_err(|e| err("add_WebResourceRequested", e))?;
    Ok(())
}
