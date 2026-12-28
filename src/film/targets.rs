//! What can be recorded: the screens and the open windows, each with a small picture to choose by.

use anyhow::{Result, bail, ensure};
use serde::{Serialize, Serializer};
use std::fmt;
use std::str::FromStr;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::BOOL;

/// Draws windows that the graphics card paints, such as browsers. Missing from the bindings.
const PW_RENDERFULLCONTENT: u32 = 2;
/// The largest size of the small pictures.
const SMALL: (i32, i32) = (384, 240);
/// Smaller windows are leftovers that nobody wants to record.
const TOO_SMALL: i32 = 120;
/// How long a minimised window may take to open.
const OPENING: Duration = Duration::from_secs(3);

/// A screen or window by its Windows handle. Screen 0 is the main one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Screen(isize),
    Window(isize),
}

impl Default for Target {
    fn default() -> Self {
        Self::Screen(0)
    }
}

impl fmt::Display for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Screen(id) => write!(f, "screen-{id}"),
            Self::Window(id) => write!(f, "window-{id}"),
        }
    }
}

impl FromStr for Target {
    type Err = anyhow::Error;

    fn from_str(text: &str) -> Result<Self> {
        Ok(match text.split_once('-') {
            Some(("screen", id)) => Self::Screen(id.parse()?),
            Some(("window", id)) => Self::Window(id.parse()?),
            _ => bail!("Unknown screen or window {text}"),
        })
    }
}

impl Serialize for Target {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Choice {
    pub id: Target,
    pub name: String,
    /// There is no picture of it until it is opened.
    pub minimised: bool,
}

impl Target {
    /// The handle of a screen, with the main one looked up.
    pub fn monitor(self) -> isize {
        match self {
            // SAFETY: plain Win32 call.
            Self::Screen(0) => unsafe { MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY).0 as isize },
            Self::Screen(id) | Self::Window(id) => id,
        }
    }

    /// Opens a minimised window behind the one in use, because Windows has no picture of it before.
    pub fn open_up(self) -> Result<()> {
        let Self::Window(id) = self else { return Ok(()) };
        let window = HWND(id as _);
        // SAFETY: plain Win32 calls. Windows checks the handles.
        unsafe {
            if !IsIconic(window).as_bool() {
                return Ok(());
            }
            let front = GetForegroundWindow();
            let _ = ShowWindowAsync(window, SW_SHOWNOACTIVATE);
            let start = Instant::now();
            while IsIconic(window).as_bool() {
                ensure!(start.elapsed() < OPENING, "This window is minimised and does not open, open it yourself first");
                std::thread::sleep(Duration::from_millis(20));
            }
            // Behind a window that is always on top it would stay on top too.
            let style = WINDOW_EX_STYLE(GetWindowLongPtrW(front, GWL_EXSTYLE) as u32);
            if !front.is_invalid() && !style.contains(WS_EX_TOPMOST) {
                let only_order = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS;
                let _ = SetWindowPos(window, Some(front), 0, 0, 0, 0, only_order);
            }
        }
        Ok(())
    }

    /// A small picture of it as a BMP file.
    pub fn picture(self) -> Result<Vec<u8>> {
        // SAFETY: plain GDI calls. Windows checks the handles, and all that is made here is
        // released by the guards.
        unsafe {
            let screen = Dc { dc: GetDC(None), made: false };
            ensure!(!screen.dc.is_invalid(), "No screen");
            match self {
                Self::Screen(_) => {
                    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
                    ensure!(GetMonitorInfoW(HMONITOR(self.monitor() as _), &mut info).as_bool(), "The screen is gone");
                    shrink(screen.dc, screen.dc, info.rcMonitor)
                }
                Self::Window(id) => {
                    let window = HWND(id as _);
                    ensure!(!IsIconic(window).as_bool(), "The window is minimised");
                    let mut place = RECT::default();
                    GetWindowRect(window, &mut place)?;
                    ensure!(!IsHungAppWindow(window).as_bool(), "The window does not answer");
                    let size = RECT { left: 0, top: 0, right: place.right - place.left, bottom: place.bottom - place.top };
                    let full = Dc { dc: CreateCompatibleDC(Some(screen.dc)), made: true };
                    let _bitmap = Bitmap::new(screen.dc, full.dc, size.right, size.bottom)?;
                    ensure!(
                        PrintWindow(window, full.dc, PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT)).as_bool(),
                        "The window cannot be shown"
                    );
                    shrink(screen.dc, full.dc, size)
                }
            }
        }
    }
}

/// The screens, then the windows from front to back.
pub fn list() -> Vec<Choice> {
    let mut found: Vec<Choice> = Vec::new();
    let mut screens: Vec<(isize, bool)> = Vec::new();
    // SAFETY: the callbacks run during these calls, so the vectors they point to are alive.
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(add_screen), LPARAM(&raw mut screens as isize));
        screens.sort_by_key(|s| !s.1);
        for (n, (id, main)) in screens.iter().enumerate() {
            let name = match (screens.len(), main) {
                (1, _) => "Whole screen".to_owned(),
                (_, true) => "Main screen".to_owned(),
                _ => format!("Screen {}", n + 1),
            };
            found.push(Choice { id: Target::Screen(if *main { 0 } else { *id }), name, minimised: false });
        }
        let _ = EnumWindows(Some(add_window), LPARAM(&raw mut found as isize));
    }
    found
}

unsafe extern "system" fn add_screen(monitor: HMONITOR, _: HDC, _: *mut RECT, list: LPARAM) -> BOOL {
    // SAFETY: `list` passed the vector along, see above.
    unsafe {
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if GetMonitorInfoW(monitor, &mut info).as_bool() {
            let main = info.dwFlags & MONITORINFOF_PRIMARY != 0;
            (*(list.0 as *mut Vec<(isize, bool)>)).push((monitor.0 as isize, main));
        }
    }
    true.into()
}

unsafe extern "system" fn add_window(window: HWND, list: LPARAM) -> BOOL {
    // SAFETY: as above.
    unsafe {
        let mut title = [0u16; 256];
        let length = GetWindowTextW(window, &mut title) as usize;
        let title = String::from_utf16_lossy(&title[..length]);
        // The place it has when it is open, also for minimised ones.
        let mut state = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
        let _ = GetWindowPlacement(window, &mut state);
        let place = state.rcNormalPosition;
        let mut owner = 0;
        GetWindowThreadProcessId(window, Some(&mut owner));
        // Windows keeps closed store apps around, invisible.
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(window, DWMWA_CLOAKED, (&raw mut cloaked).cast(), 4);
        let style = WINDOW_EX_STYLE(GetWindowLongPtrW(window, GWL_EXSTYLE) as u32);
        let is_app = !style.contains(WS_EX_TOOLWINDOW) && GetWindow(window, GW_OWNER).is_err();
        let is_open = IsWindowVisible(window).as_bool() && cloaked == 0;
        let is_large = place.right - place.left > TOO_SMALL && place.bottom - place.top > TOO_SMALL;
        if is_app && is_open && is_large && !title.trim().is_empty() && title != "Program Manager" && owner != GetCurrentProcessId() {
            let minimised = IsIconic(window).as_bool();
            let choice = Choice { id: Target::Window(window.0 as isize), name: title.trim().to_owned(), minimised };
            (*(list.0 as *mut Vec<Choice>)).push(choice);
        }
    }
    true.into()
}

struct Dc {
    dc: HDC,
    /// Made here, not borrowed from the screen.
    made: bool,
}

impl Drop for Dc {
    fn drop(&mut self) {
        // SAFETY: released once, in the way it was obtained.
        unsafe {
            if self.made {
                let _ = DeleteDC(self.dc);
            } else {
                ReleaseDC(None, self.dc);
            }
        }
    }
}

/// A picture that a device context draws on.
struct Bitmap {
    bitmap: HBITMAP,
    dc: HDC,
    before: HGDIOBJ,
}

impl Bitmap {
    unsafe fn new(screen: HDC, dc: HDC, w: i32, h: i32) -> Result<Self> {
        // SAFETY: plain GDI calls.
        unsafe {
            let bitmap = CreateCompatibleBitmap(screen, w.max(1), h.max(1));
            ensure!(!bitmap.is_invalid(), "No memory for the picture");
            Ok(Self { bitmap, dc, before: SelectObject(dc, bitmap.into()) })
        }
    }
}

impl Drop for Bitmap {
    fn drop(&mut self) {
        // SAFETY: a bitmap can only be deleted while no context draws on it.
        unsafe {
            SelectObject(self.dc, self.before);
            let _ = DeleteObject(self.bitmap.into());
        }
    }
}

unsafe fn shrink(screen: HDC, from: HDC, place: RECT) -> Result<Vec<u8>> {
    let (w, h) = (place.right - place.left, place.bottom - place.top);
    ensure!(w > 0 && h > 0, "Nothing to see");
    let scale = (f64::from(SMALL.0) / f64::from(w)).min(f64::from(SMALL.1) / f64::from(h)).min(1.0);
    let small = (((f64::from(w) * scale) as i32).max(1), ((f64::from(h) * scale) as i32).max(1));
    // SAFETY: plain GDI calls. `pixels` has room for all rows, which are padded to four bytes.
    unsafe {
        let dc = Dc { dc: CreateCompatibleDC(Some(screen)), made: true };
        let bitmap = Bitmap::new(screen, dc.dc, small.0, small.1)?;
        SetStretchBltMode(dc.dc, HALFTONE);
        let drawn = StretchBlt(dc.dc, 0, 0, small.0, small.1, Some(from), place.left, place.top, w, h, SRCCOPY);
        ensure!(drawn.as_bool(), "The picture cannot be taken");
        let row = (small.0 as usize * 3).next_multiple_of(4);
        let mut pixels = vec![0u8; row * small.1 as usize];
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: small.0,
                biHeight: small.1,
                biPlanes: 1,
                biBitCount: 24,
                ..Default::default()
            },
            ..Default::default()
        };
        let rows = GetDIBits(dc.dc, bitmap.bitmap, 0, small.1 as u32, Some(pixels.as_mut_ptr().cast()), &mut info, DIB_RGB_COLORS);
        ensure!(rows == small.1, "The picture cannot be read");
        // The header of a BMP file: its size, and where the pixels start.
        let mut file = b"BM".to_vec();
        file.extend((54 + pixels.len() as u32).to_le_bytes());
        file.extend([0; 4]);
        file.extend(54u32.to_le_bytes());
        file.extend(40u32.to_le_bytes());
        file.extend(small.0.to_le_bytes());
        file.extend(small.1.to_le_bytes());
        file.extend([1, 0, 24, 0]);
        file.extend([0; 24]);
        file.extend(pixels);
        Ok(file)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_survive_the_way_to_the_page() {
        for target in [Target::Screen(0), Target::Window(-7)] {
            assert_eq!(target.to_string().parse::<Target>().unwrap(), target);
        }
        assert!("window-x".parse::<Target>().is_err());
        assert!("door-1".parse::<Target>().is_err());
    }
}
