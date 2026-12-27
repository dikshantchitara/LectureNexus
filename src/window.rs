//! The app window: a web view that shows the pages compiled into the exe.

use crate::app::Signal;
use anyhow::{Context, Result};
use serde_json::Value;
use std::borrow::Cow;
use std::path::Path;
use tao::dpi::LogicalSize;
use tao::event_loop::{EventLoopProxy, EventLoopWindowTarget};
use tao::platform::windows::IconExtWindows;
use tao::window::{Icon, Theme, Window, WindowBuilder};
use wry::http::{Request, Response};
use wry::{NewWindowResponse, WebContext, WebView, WebViewBuilder, WebViewBuilderExtWindows};

const ORIGIN: &str = "http://app.localhost/";
/// Nothing but our own files may load, and the page cannot reach the network.
const POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self'; font-src 'self'; \
                      img-src 'self'; base-uri 'none'; form-action 'none'";
/// The page's own background, so nothing flashes while it loads.
const BOARD: (u8, u8, u8, u8) = (6, 54, 40, 255);

pub struct AppWindow {
    // Dropped in this order: the web view needs its window.
    view: WebView,
    _context: WebContext,
    pub window: Window,
}

impl AppWindow {
    pub fn open(
        target: &EventLoopWindowTarget<Signal>,
        proxy: EventLoopProxy<Signal>,
        data_dir: &Path,
    ) -> Result<Self> {
        let window = WindowBuilder::new()
            .with_title("LectureNexus")
            .with_inner_size(LogicalSize::new(1120.0, 760.0))
            .with_min_inner_size(LogicalSize::new(720.0, 540.0))
            .with_theme(Some(Theme::Dark))
            .with_background_color(BOARD)
            .with_window_icon(Icon::from_resource(1, None).ok())
            .build(target)?;
        let mut context = WebContext::new(Some(data_dir.join("window")));
        let view = WebViewBuilder::new_with_web_context(&mut context)
            .with_background_color(BOARD)
            .with_custom_protocol("app".into(), |_, request| serve(&request))
            .with_ipc_handler(move |request| {
                // Fails only while the app is quitting.
                let _ = proxy.send_event(Signal::Request(request.into_body()));
            })
            .with_navigation_handler(|url| url.starts_with(ORIGIN))
            .with_new_window_req_handler(|_, _| NewWindowResponse::Deny)
            .with_browser_accelerator_keys(false)
            .with_devtools(false)
            .with_url(ORIGIN)
            .build(&window)
            .context("Cannot show the window. Is the Microsoft Edge WebView2 Runtime installed?")?;
        Ok(Self { view, _context: context, window })
    }

    pub fn send(&self, message: &Value) {
        if let Err(e) = self.view.evaluate_script(&format!("receive({message})")) {
            tracing::warn!("Cannot update the window: {e}");
        }
    }

    pub fn show(&self) {
        self.window.set_minimized(false);
        self.window.set_focus();
    }
}

fn serve(request: &Request<Vec<u8>>) -> Response<Cow<'static, [u8]>> {
    let (kind, body): (_, &[u8]) = match request.uri().path() {
        "/" => ("text/html; charset=utf-8", include_bytes!("ui/index.html")),
        "/style.css" => ("text/css; charset=utf-8", include_bytes!("ui/style.css")),
        "/app.js" => ("text/javascript; charset=utf-8", include_bytes!("ui/app.js")),
        "/favicon.ico" => ("image/x-icon", include_bytes!("icons/app.ico")),
        "/anek-latin.woff2" => ("font/woff2", include_bytes!("ui/anek-latin.woff2")),
        _ => {
            let mut missing = Response::new(Cow::default());
            *missing.status_mut() = wry::http::StatusCode::NOT_FOUND;
            return missing;
        }
    };
    Response::builder()
        .header("Content-Type", kind)
        .header("Content-Security-Policy", POLICY)
        .body(Cow::Borrowed(body))
        .expect("all headers are valid")
}

/// Microsoft ships the WebView2 loader as a static library for MSVC only. With MinGW, wry would
/// need WebView2Loader.dll next to the exe. These two functions take the DLL's place at link
/// time, and unpack and call the real one, which keeps the app a single file.
#[cfg(target_env = "gnu")]
mod loader {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::sync::OnceLock;
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

    const DLL: &[u8] = include_bytes!("ui/WebView2Loader.dll");
    const E_FAIL: i32 = 0x8000_4005_u32 as i32;

    fn module() -> Option<*mut c_void> {
        static MODULE: OnceLock<Option<usize>> = OnceLock::new();
        let load = || {
            let dir = crate::config::project_dirs().ok()?.data_local_dir().to_owned();
            let path = dir.join("WebView2Loader.dll");
            if std::fs::read(&path).ok().as_deref() != Some(DLL) {
                std::fs::create_dir_all(&dir).ok()?;
                std::fs::write(&path, DLL).ok()?;
            }
            let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
            // SAFETY: `wide` is NUL-terminated and outlives the call.
            let module = unsafe { LoadLibraryW(wide.as_ptr()) };
            (!module.is_null()).then_some(module as usize)
        };
        MODULE.get_or_init(load).map(|m| m as *mut c_void)
    }

    #[unsafe(no_mangle)]
    unsafe extern "system" fn CreateCoreWebView2EnvironmentWithOptions(
        browser: *const u16,
        data: *const u16,
        options: *mut c_void,
        handler: *mut c_void,
    ) -> i32 {
        type Create =
            unsafe extern "system" fn(*const u16, *const u16, *mut c_void, *mut c_void) -> i32;
        let Some(module) = module() else { return E_FAIL };
        // SAFETY: the DLL exports this function with exactly this signature (WebView2.h), and
        // the arguments are passed on unchanged.
        unsafe {
            match GetProcAddress(module, c"CreateCoreWebView2EnvironmentWithOptions".as_ptr().cast())
            {
                Some(f) => std::mem::transmute::<unsafe extern "system" fn() -> isize, Create>(f)(browser, data, options, handler),
                None => E_FAIL,
            }
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "system" fn GetAvailableCoreWebView2BrowserVersionString(
        browser: *const u16,
        version: *mut *mut u16,
    ) -> i32 {
        type Version = unsafe extern "system" fn(*const u16, *mut *mut u16) -> i32;
        let Some(module) = module() else { return E_FAIL };
        // SAFETY: as above.
        unsafe {
            match GetProcAddress(
                module,
                c"GetAvailableCoreWebView2BrowserVersionString".as_ptr().cast(),
            ) {
                Some(f) => std::mem::transmute::<unsafe extern "system" fn() -> isize, Version>(f)(browser, version),
                None => E_FAIL,
            }
        }
    }
}
