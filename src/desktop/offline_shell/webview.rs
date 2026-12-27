use super::{PAGE, Saved, Session, Shell, config, mime};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_WEB_RESOURCE_CONTEXT, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT,
};
use webview2_com::{WebResourceRequestedEventHandler, take_pwstr};
use windows::Win32::UI::Shell::SHCreateMemStream;
use windows::core::{HSTRING, PWSTR};

#[derive(Default)]
enum State {
    #[default]
    Other,
    Online,
    Armed(Arc<Shell>),
    Loading(Arc<Shell>),
    Active(Arc<Shell>),
}

#[derive(Clone, Default)]
pub(in crate::desktop) struct Page {
    origin: String,
    state: Rc<RefCell<State>>,
}

impl Page {
    pub(in crate::desktop) fn new(url: &str) -> Self {
        let origin = config::url_origin(url)
            .filter(|o| o.starts_with("https://"))
            .unwrap_or_default();
        Self {
            origin,
            ..Self::default()
        }
    }

    pub(in crate::desktop) fn navigation(&self, url: &str) {
        let mut state = self.state.borrow_mut();
        *state = if self.origin.is_empty() || url.strip_prefix(&self.origin) != Some(PAGE) {
            State::Other
        } else if let State::Armed(shell) = &*state {
            State::Loading(shell.clone())
        } else {
            // Every ordinary navigation, including Reload after reconnect,
            // tries the network first and releases the previous build.
            State::Online
        };
    }

    pub(in crate::desktop) fn eligible(&self) -> bool {
        matches!(*self.state.borrow(), State::Online)
    }

    pub(in crate::desktop) fn arm(&self, saved: Saved) -> bool {
        let current = Session::load(&self.origin);
        self.arm_checked(saved, current.as_ref().map(|s| s.pin.as_str()))
    }

    pub(super) fn arm_checked(&self, saved: Saved, current: Option<&str>) -> bool {
        if self.eligible() && current == Some(saved.pin.as_str()) {
            *self.state.borrow_mut() = State::Armed(saved.shell);
            return true;
        }
        false
    }

    pub(in crate::desktop) fn cancel(&self) {
        *self.state.borrow_mut() = State::Other;
    }

    pub(super) fn response(
        &self,
        method: &str,
        uri: &str,
        document: bool,
    ) -> Option<(String, Vec<u8>)> {
        if method != "GET" {
            return None;
        }
        let route = uri.strip_prefix(&self.origin)?;
        let mut state = self.state.borrow_mut();
        let (shell, path) = match &*state {
            State::Loading(shell) if document && route == PAGE => (shell.clone(), PAGE),
            State::Active(shell) if !document => {
                let path = route
                    .strip_prefix("/client/v/")?
                    .strip_prefix(&shell.header.manifest.version)?;
                if path == PAGE {
                    return None;
                }
                (shell.clone(), path)
            }
            _ => return None,
        };
        let body = shell.files.get(path)?.clone();
        let mut headers = format!(
            "Content-Type: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\nCross-Origin-Resource-Policy: same-origin\r\n",
            mime(path)?
        );
        if document {
            headers.push_str(&format!(
                "Content-Security-Policy: {}\r\n",
                shell.header.csp
            ));
            *state = State::Active(shell);
        }
        Some((headers, body))
    }

    pub(in crate::desktop) fn install(&self, webview: &wry::WebView) -> bool {
        use wry::WebViewExtWindows;
        if self.origin.is_empty() {
            return false;
        }
        let core = webview.webview();
        let env = webview.environment();
        let filter = HSTRING::from(format!("{}{PAGE}*", self.origin));
        let page = self.clone();
        let resources = WebResourceRequestedEventHandler::create(Box::new(move |_, args| {
            let Some(args) = args else { return Ok(()) };
            if !matches!(*page.state.borrow(), State::Loading(_) | State::Active(_)) {
                return Ok(());
            }
            // SAFETY: COM queries on this resource event's own arguments,
            // on the UI thread. SHCreateMemStream copies the supplied bytes.
            unsafe {
                let mut context = COREWEBVIEW2_WEB_RESOURCE_CONTEXT::default();
                args.ResourceContext(&mut context)?;
                let request = args.Request()?;
                let (mut uri, mut method) = (PWSTR::null(), PWSTR::null());
                request.Uri(&mut uri)?;
                let uri = take_pwstr(uri);
                request.Method(&mut method)?;
                let method = take_pwstr(method);
                let Some((headers, body)) = page.response(
                    &method,
                    &uri,
                    context == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT,
                ) else {
                    return Ok(());
                };
                let Some(stream) = SHCreateMemStream(Some(&body)) else {
                    return Ok(());
                };
                let response = env.CreateWebResourceResponse(
                    &stream,
                    200,
                    &HSTRING::from("OK"),
                    &HSTRING::from(headers),
                )?;
                args.SetResponse(&response)?;
            }
            Ok(())
        }));
        let mut token = 0i64;
        // SAFETY: register on this view's own UI thread, for its lifetime.
        unsafe {
            core.AddWebResourceRequestedFilter(&filter, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL)
                .is_ok()
                && core
                    .add_WebResourceRequested(&resources, &mut token)
                    .is_ok()
        }
    }
}
