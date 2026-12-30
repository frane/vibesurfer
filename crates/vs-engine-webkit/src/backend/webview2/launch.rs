//! Starting a page's browser: the environment (the browser process a
//! page runs in) and the composition controller hosted on the page's
//! window.

use webview2_com::Microsoft::Web::WebView2::Win32::{
    CreateCoreWebView2Environment, CreateCoreWebView2EnvironmentWithOptions,
    ICoreWebView2CompositionController, ICoreWebView2Environment, ICoreWebView2Environment3,
    ICoreWebView2EnvironmentOptions,
};
use webview2_com::{
    CoreWebView2EnvironmentOptions, CreateCoreWebView2CompositionControllerCompletedHandler,
    CreateCoreWebView2EnvironmentCompletedHandler,
};
use windows::core::{Interface, HSTRING, PCWSTR};
use windows::Win32::Foundation::HWND;

use crate::engine::{DataStore, EngineError, EngineResult};

use super::host::{isolated_controller_options, proxied_user_data_dir};
use super::wait::{failed, start_async, Pending, SETUP_BUDGET};
use super::Webview2Backend;

/// A page's browser being started: the environment, if none is kept
/// for its store, then the composition controller. Polled by
/// [`Webview2Backend::launch_poll`] between engine jobs; a cold browser
/// process takes seconds to start, all of it idle on this thread.
pub(super) struct Launching {
    key: Option<String>,
    store: DataStore,
    parent: HWND,
    /// [`Webview2Backend::forgets`] when this launch started.
    forgets: u64,
    stage: Stage,
}

enum Stage {
    Environment(Pending<ICoreWebView2Environment>),
    Controller {
        environment: ICoreWebView2Environment,
        /// False for a kept environment: should its controller fail
        /// (its browser process is gone), it is replaced once.
        fresh: bool,
        pending: Pending<ICoreWebView2CompositionController>,
    },
}

impl Webview2Backend {
    /// Start the environment and a new composition controller on
    /// `parent` for a page of `store`.
    ///
    /// Environments are kept: creating one per page made every `open`
    /// pay for it again, and pages of one user data folder share a
    /// browser process anyway.
    pub(super) fn launch_start(
        &mut self,
        store: &DataStore,
        parent: HWND,
    ) -> EngineResult<Launching> {
        let key = match store {
            DataStore::Proxied { key, .. } | DataStore::Filtered { key, .. } => Some(key.clone()),
            _ => None,
        };
        let stage = match self.environments.get(&key).cloned() {
            Some(environment) => {
                if let Ok(pending) = create_controller(&environment, store, parent) {
                    Stage::Controller {
                        environment,
                        fresh: false,
                        pending,
                    }
                } else {
                    self.environments.remove(&key);
                    Stage::Environment(create_environment(store)?)
                }
            }
            None => Stage::Environment(create_environment(store)?),
        };
        Ok(Launching {
            key,
            store: store.clone(),
            parent,
            forgets: self.forgets,
            stage,
        })
    }

    /// The environment and controller once `l` is done, `None` while it
    /// runs.
    pub(super) fn launch_poll(
        &mut self,
        l: &mut Launching,
    ) -> Option<EngineResult<(ICoreWebView2Environment, ICoreWebView2CompositionController)>> {
        loop {
            match &mut l.stage {
                Stage::Environment(pending) => {
                    let environment = match pending.poll()? {
                        Ok(e) => e,
                        Err(e) => return Some(Err(e)),
                    };
                    // Another open of the same store may have kept one
                    // meanwhile; either serves. A proxied session closed
                    // while this ran must not get one back: its browser
                    // process would outlive it.
                    if l.key.is_none() || self.forgets == l.forgets {
                        self.environments
                            .entry(l.key.clone())
                            .or_insert_with(|| environment.clone());
                    }
                    let pending = match create_controller(&environment, &l.store, l.parent) {
                        Ok(p) => p,
                        Err(e) => return Some(Err(e)),
                    };
                    l.stage = Stage::Controller {
                        environment,
                        fresh: true,
                        pending,
                    };
                }
                Stage::Controller {
                    environment,
                    fresh,
                    pending,
                } => match pending.poll()? {
                    Ok(controller) => return Some(Ok((environment.clone(), controller))),
                    Err(e) if *fresh => return Some(Err(e)),
                    Err(_) => {
                        if self.environments.get(&l.key) == Some(&*environment) {
                            self.environments.remove(&l.key);
                        }
                        l.stage = match create_environment(&l.store) {
                            Ok(p) => Stage::Environment(p),
                            Err(e) => return Some(Err(e)),
                        };
                    }
                },
            }
        }
    }

    /// Release a proxied session's environment, so its browser process
    /// ends with its last page.
    pub(super) fn forget_environment(&mut self, key: &str) {
        self.forgets += 1;
        self.environments.remove(&Some(key.to_string()));
    }
}

/// Start the environment for a page of `store`.
///
/// A proxied session needs its own browser process: proxy flags are
/// browser arguments, and every environment on one user data folder
/// must pass the same ones. So it gets a per-session folder under the
/// temp dir. `<-loopback>` stops Chromium's implicit loopback bypass, so
/// local test servers are proxied too.
fn create_environment(store: &DataStore) -> EngineResult<Pending<ICoreWebView2Environment>> {
    let proxied = match store {
        DataStore::Proxied {
            key,
            port,
            spki_pins,
            ..
        } => Some((proxied_user_data_dir(key), *port, Some(spki_pins.clone()))),
        DataStore::Filtered { key, port } => Some((proxied_user_data_dir(key), *port, None)),
        _ => None,
    };
    start_async(
        "CreateCoreWebView2Environment",
        SETUP_BUDGET,
        |tx| {
            CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(move |error, env| {
                let _ = tx.send(created("CreateCoreWebView2Environment", error, env));
                Ok(())
            }))
        },
        |h| unsafe {
            match proxied {
                None => CreateCoreWebView2Environment(h),
                Some((dir, port, pins)) => {
                    // The proxy answers TLS with leaves from the daemon's
                    // CA. Chromium accepts a chain with any of these
                    // public keys despite the unknown root; the flag
                    // applies to this session's browser process only.
                    // Edge's own background traffic (component updates,
                    // telemetry) would otherwise reach the proxy and the
                    // session's event stream as if the page had made it.
                    //
                    // A filtering proxy (remote sessions) tunnels TLS
                    // untouched: no pins, certificates checked as usual.
                    let trust = pins
                        .map(|p| format!(" --ignore-certificate-errors-spki-list={p}"))
                        .unwrap_or_default();
                    let options = CoreWebView2EnvironmentOptions::default();
                    options.set_additional_browser_arguments(format!(
                        "--proxy-server=http://127.0.0.1:{port} --proxy-bypass-list=<-loopback>{trust} --disable-background-networking --disable-component-update --disable-domain-reliability"
                    ));
                    let options: ICoreWebView2EnvironmentOptions = options.into();
                    CreateCoreWebView2EnvironmentWithOptions(
                        PCWSTR::null(),
                        &HSTRING::from(dir.as_os_str()),
                        &options,
                        h,
                    )
                }
            }
        },
    )
}

/// Start a composition controller on `parent`.
///
/// The regular `CreateCoreWebView2Controller` has no input-injection
/// API; `CompositionController` is the variant Microsoft documents for
/// hosted rendering where the embedder drives `SendMouseInput`. An
/// isolated session's pages open in an InPrivate profile named after
/// the session: pages of the session share it, nothing else does, and
/// WebView2 deletes its data once the last page using it closes.
fn create_controller(
    environment: &ICoreWebView2Environment,
    store: &DataStore,
    parent: HWND,
) -> EngineResult<Pending<ICoreWebView2CompositionController>> {
    let env3: ICoreWebView2Environment3 = environment
        .cast()
        .map_err(|e| EngineError::Other(format!("cast Environment3: {e}")))?;
    let isolated = store
        .key()
        .map(|key| isolated_controller_options(environment, key))
        .transpose()?;
    start_async(
        "CreateCoreWebView2CompositionController",
        SETUP_BUDGET,
        |tx| {
            CreateCoreWebView2CompositionControllerCompletedHandler::create(Box::new(
                move |error, controller| {
                    let _ = tx.send(created(
                        "CreateCoreWebView2CompositionController",
                        error,
                        controller,
                    ));
                    Ok(())
                },
            ))
        },
        |h| unsafe {
            match &isolated {
                None => env3.CreateCoreWebView2CompositionController(parent, h),
                Some((env10, options)) => {
                    env10.CreateCoreWebView2CompositionControllerWithOptions(parent, options, h)
                }
            }
        },
    )
}

/// A creation call's result: its error, or the object it made.
fn created<T>(
    primitive: &'static str,
    error: windows::core::Result<()>,
    made: Option<T>,
) -> EngineResult<T> {
    error.map_err(|e| failed(primitive, &e))?;
    made.ok_or_else(|| EngineError::Other(format!("{primitive}: completed without a result")))
}
