//! The tabs of open browsers. Windows cannot record a tab by itself, so choosing one brings it to
//! the front of its window, and the window is recorded.

use super::targets::{Choice, Target, list};
use anyhow::{Context, Result};
use serde::Serialize;
use std::path::Path;
use windows::Win32::Foundation::{CloseHandle, HWND};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::WindowsAndMessaging::{GetWindowThreadProcessId, IsHungAppWindow};
use windows::core::{BSTR, PWSTR};

/// Only these are asked. Asking other programs, such as editors, can switch on their screen reader mode.
const BROWSERS: [&str; 3] = ["chrome", "msedge", "brave"];
/// What browsers call their tabs. Pages can have tabs of their own, with other names.
const KINDS: [&str; 3] = ["Tab", "EdgeTab", "BraveTab"];
/// Milliseconds to wait for a busy browser.
const PATIENCE: u32 = 2000;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Tab {
    /// The window it is in.
    pub id: Target,
    /// Its place in the window. Two tabs can have the same name.
    pub place: usize,
    pub name: String,
}

/// The tabs that are not in front. Those in front are what their windows show.
pub fn hidden() -> Vec<Tab> {
    let ask = |choice: &Choice| match choice.id {
        Target::Window(id) if is_browser(HWND(id as _)) => tabs_of(id).unwrap_or_else(|e| {
            tracing::warn!("The tabs of a browser are not listed: {e:#}");
            Vec::new()
        }),
        _ => Vec::new(),
    };
    list().iter().flat_map(ask).filter(|(tab, _)| !is_in_front(tab)).map(|(_, tab)| tab).collect()
}

/// Brings a tab to the front of its window.
pub fn show(window: Target, place: usize, name: &str) -> Result<()> {
    let Target::Window(id) = window else { return Ok(()) };
    let all = tabs_of(id)?;
    let same = |(_, tab): &&(IUIAutomationElement, Tab)| tab.name == name;
    let found = all.get(place).filter(same).or_else(|| all.iter().find(same));
    let (tab, _) = found.context("This tab has changed or was closed, choose it again")?;
    // SAFETY: plain COM calls.
    unsafe { tab.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId)?.Select()? };
    Ok(())
}

fn is_in_front(tab: &IUIAutomationElement) -> bool {
    // SAFETY: plain COM calls.
    unsafe {
        tab.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId)
            .and_then(|p| p.CurrentIsSelected())
            .is_ok_and(|yes| yes.as_bool())
    }
}

fn tabs_of(id: isize) -> Result<Vec<(IUIAutomationElement, Tab)>> {
    wasapi::initialize_mta().ok()?;
    // SAFETY: plain COM calls. Windows checks the handle.
    unsafe {
        let window = HWND(id as _);
        anyhow::ensure!(!IsHungAppWindow(window).as_bool(), "The browser does not answer");
        let windows: IUIAutomation2 = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
        windows.SetConnectionTimeout(PATIENCE)?;
        windows.SetTransactionTimeout(PATIENCE)?;
        let is_tab = windows.CreatePropertyCondition(UIA_ControlTypePropertyId, &UIA_TabItemControlTypeId.0.into())?;
        let wanted = windows.CreateCacheRequest()?;
        wanted.AddProperty(UIA_NamePropertyId)?;
        wanted.AddProperty(UIA_ClassNamePropertyId)?;
        let found = windows.ElementFromHandle(window)?.FindAllBuildCache(TreeScope_Descendants, &is_tab, &wanted)?;
        let mut tabs = Vec::new();
        for n in 0..found.Length()? {
            let tab = found.GetElement(n)?;
            if KINDS.contains(&tab.CachedClassName()?.to_string().as_str()) {
                let name = title(&tab.CachedName()?);
                let place = tabs.len();
                tabs.push((tab, Tab { id: Target::Window(id), place, name }));
            }
        }
        Ok(tabs)
    }
}

/// Browsers add how much memory a tab uses, which changes all the time.
fn title(name: &BSTR) -> String {
    let name = name.to_string();
    name.split(" - Memory usage - ").next().unwrap_or_default().trim().to_owned()
}

fn is_browser(window: HWND) -> bool {
    let mut path = [0u16; 1024];
    let mut length = path.len() as u32;
    // SAFETY: plain Win32 calls that fill a local. The handle is closed again.
    let got = unsafe {
        let mut owner = 0;
        GetWindowThreadProcessId(window, Some(&mut owner));
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, owner) else { return false };
        let got = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(path.as_mut_ptr()), &mut length);
        let _ = CloseHandle(process);
        got
    };
    let path = String::from_utf16_lossy(&path[..length as usize]);
    let name = Path::new(&path).file_stem().unwrap_or_default().to_string_lossy().to_lowercase();
    got.is_ok() && BROWSERS.contains(&name.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_leave_out_what_changes() {
        assert_eq!(title(&"Maths - Lecture 2 - Memory usage - 19.9 MB".into()), "Maths - Lecture 2");
        assert_eq!(title(&"Maths - Lecture 2".into()), "Maths - Lecture 2");
    }
}
