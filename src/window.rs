//! The app window: a web view that shows the pages compiled into the exe.

use crate::app::Signal;
use crate::film::targets::Target;
use crate::documents;
use crate::library;
use anyhow::{Context, Result};
use serde_json::Value;
use std::borrow::Cow;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tao::dpi::LogicalSize;
use tao::event_loop::{EventLoopProxy, EventLoopWindowTarget};
use tao::platform::windows::IconExtWindows;
use tao::window::{Icon, Theme, Window, WindowBuilder};
use wry::http::{Request, Response};
use wry::{NewWindowResponse, WebContext, WebView, WebViewBuilder, WebViewBuilderExtWindows};

const ORIGIN: &str = "http://app.localhost/";
/// Nothing but our own files may load, and the page cannot reach the network.
const POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self'; font-src 'self'; \
                      img-src 'self'; media-src 'self'; base-uri 'none'; form-action 'none'";
/// The player asks for the next piece when it needs it.
const PIECE: u64 = 2_000_000;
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
        web_data: PathBuf,
        library: Arc<Mutex<PathBuf>>,
    ) -> Result<Self> {
        // Roomy, but never larger than a small screen.
        let screen = target.primary_monitor().map(|m| m.size().to_logical::<f64>(m.scale_factor()));
        let (width, height) = screen.map_or((1280.0, 820.0), |s| (s.width * 0.92, s.height * 0.88));
        let window = WindowBuilder::new()
            .with_title("LectureNexus")
            .with_inner_size(LogicalSize::new(width.min(1360.0), height.min(860.0)))
            .with_min_inner_size(LogicalSize::new(720.0, 540.0))
            .with_theme(Some(Theme::Dark))
            .with_background_color(BOARD)
            .with_window_icon(Icon::from_resource(1, None).ok())
            .build(target)?;
        let mut context = WebContext::new(Some(web_data));
        let view = WebViewBuilder::new_with_web_context(&mut context)
            .with_background_color(BOARD)
            .with_asynchronous_custom_protocol("app".into(), move |_, request, responder| {
                if let Some(own) = serve(request.uri().path()) {
                    return responder.respond(own);
                }
                // Disks and other windows can be slow, and this thread moves the page.
                let library = library.lock().unwrap().clone();
                std::thread::spawn(move || {
                    let answer = media(&library, &request).unwrap_or_else(|e| {
                        tracing::warn!("{}: {e:#}", request.uri().path());
                        Response::builder().status(404).body(Vec::new()).expect("no headers")
                    });
                    responder.respond(answer);
                });
            })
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

/// The page itself.
fn serve(path: &str) -> Option<Response<Cow<'static, [u8]>>> {
    let (kind, body): (_, &[u8]) = match path {
        "/" => ("text/html; charset=utf-8", include_bytes!("ui/index.html")),
        "/style.css" => ("text/css; charset=utf-8", include_bytes!("ui/style.css")),
        "/app.js" => ("text/javascript; charset=utf-8", include_bytes!("ui/app.js")),
        "/tools.js" => ("text/javascript; charset=utf-8", include_bytes!("ui/tools.js")),
        "/favicon.ico" => ("image/x-icon", include_bytes!("icons/app.ico")),
        "/anek-latin.woff2" => ("font/woff2", include_bytes!("ui/anek-latin.woff2")),
        _ => return None,
    };
    let page = Response::builder()
        .header("Content-Type", kind)
        .header("Content-Security-Policy", POLICY)
        .body(Cow::Borrowed(body));
    Some(page.expect("all headers are valid"))
}

/// Videos of the library, their subtitles, and small pictures of what can be recorded.
fn media(root: &Path, request: &Request<Vec<u8>>) -> Result<Response<Vec<u8>>> {
    let path = decode(request.uri().path());
    let whole = |kind: &str, body| Ok(Response::builder().header("Content-Type", kind).body(body)?);
    let (kind, name) = path.trim_start_matches('/').split_once('/').context("Unknown address")?;
    match kind {
        // A page of a document, as in "/page/3/Folder/Book.md".
        "page" => {
            let (page, name) = name.split_once('/').context("Unknown address")?;
            let original = library::original_of(&library::resolve(root, name)?).context("The document is gone")?;
            whole("image/png", documents::picture(&original, page.parse()?)?)
        }
        "picture" => whole("image/bmp", name.parse::<Target>()?.picture()?),
        "subtitles" => {
            let note = library::resolve(root, name)?;
            whole("text/vtt; charset=utf-8", library::export(root, &note, "vtt")?.into_bytes())
        }
        "video" => {
            let mut file = std::fs::File::open(library::resolve(root, name)?)?;
            let size = file.metadata()?.len();
            let range = request.headers().get("Range").and_then(|r| r.to_str().ok()).unwrap_or("bytes=0-");
            let (from, to) = piece(range, size);
            let mut body = vec![0; (to - from) as usize];
            file.seek(SeekFrom::Start(from))?;
            file.read_exact(&mut body)?;
            Ok(Response::builder()
                .status(206)
                .header("Content-Type", "video/mp4")
                .header("Accept-Ranges", "bytes")
                .header("Content-Range", format!("bytes {from}-{}/{size}", to.saturating_sub(1)))
                .body(body)?)
        }
        _ => anyhow::bail!("Unknown address"),
    }
}

/// The part of a file to send for a "bytes=100-" or "bytes=100-199" header: its start and end.
fn piece(range: &str, size: u64) -> (u64, u64) {
    let (from, to) = range.trim_start_matches("bytes=").split_once('-').unwrap_or_default();
    let from = from.parse().unwrap_or(0).min(size);
    let last = to.parse().unwrap_or(u64::MAX - 1);
    (from, (last + 1).min(from + PIECE).clamp(from, size))
}

/// Undoes what `encodeURIComponent` does.
fn decode(text: &str) -> String {
    let mut bytes = Vec::new();
    let mut rest = text.as_bytes();
    while let [first, after @ ..] = rest {
        let code = after.get(..2).filter(|_| *first == b'%');
        let code = code.and_then(|h| u8::from_str_radix(std::str::from_utf8(h).ok()?, 16).ok());
        bytes.push(code.unwrap_or(*first));
        rest = if code.is_some() { &after[2..] } else { after };
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn players_get_the_piece_they_ask_for() {
        assert_eq!(piece("bytes=0-", 100), (0, 100));
        assert_eq!(piece("bytes=10-19", 100), (10, 20));
        assert_eq!(piece("bytes=0-", 9_000_000), (0, PIECE));
        assert_eq!(piece("bytes=500-600", 100), (100, 100));
        assert_eq!(piece("nonsense", 100), (0, 100));
        assert_eq!(decode("/video/A%20b/%E0%A4%95%2B%.mp4"), "/video/A b/क+%.mp4");
    }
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
