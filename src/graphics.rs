//! Speech recognition on a graphics card of its own. The processor and the graphics that show the
//! lecture share their power in a laptop, so the video stutters while the processor writes down what
//! is said. A second card has its own power, and is many times quicker.
//!
//! Vulkan comes with the driver of the card. Linked the usual way, the app would not even start on a
//! PC without it. The functions here take its place at link time, and call it if it is there.

use std::ffi::{CStr, c_char, c_void};
use std::sync::OnceLock;
use whisper_rs::whisper_rs_sys as ggml;
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};

type Function = unsafe extern "system" fn() -> isize;

/// The place of a card in the list that Whisper counts, if there is one beside the processor's own.
pub fn own_card() -> Option<i32> {
    // SAFETY: plain calls into ggml, with an index below the count.
    let kinds = unsafe { (0..ggml::ggml_backend_dev_count()).map(|n| ggml::ggml_backend_dev_type(ggml::ggml_backend_dev_get(n))) };
    kinds
        .filter(|k| [ggml::ggml_backend_dev_type_GGML_BACKEND_DEVICE_TYPE_GPU, ggml::ggml_backend_dev_type_GGML_BACKEND_DEVICE_TYPE_IGPU].contains(k))
        .position(|k| k == ggml::ggml_backend_dev_type_GGML_BACKEND_DEVICE_TYPE_GPU)
        .map(|n| n as i32)
}

fn find(name: &CStr) -> Option<Function> {
    static VULKAN: OnceLock<usize> = OnceLock::new();
    let module = *VULKAN.get_or_init(|| {
        let name: Vec<u16> = "vulkan-1.dll\0".encode_utf16().collect();
        // SAFETY: `name` is NUL-terminated and outlives the call.
        unsafe { LoadLibraryExW(name.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) as usize }
    });
    // SAFETY: the module is never unloaded, and `name` is NUL-terminated.
    if module == 0 { None } else { unsafe { GetProcAddress(module as *mut c_void, name.as_ptr().cast()) } }
}

/// Without Vulkan, ggml asks for the version first, and gives up when it gets an error.
unsafe extern "system" fn no_version(_: *mut u32) -> i32 {
    const INITIALIZATION_FAILED: i32 = -3;
    INITIALIZATION_FAILED
}

#[unsafe(no_mangle)]
unsafe extern "system" fn vkGetInstanceProcAddr(instance: *mut c_void, name: *const c_char) -> *const c_void {
    type Get = unsafe extern "system" fn(*mut c_void, *const c_char) -> *const c_void;
    // SAFETY: vulkan-1.dll exports this function with this signature (vulkan_core.h), and the
    // arguments are passed on unchanged.
    unsafe {
        match find(c"vkGetInstanceProcAddr") {
            Some(f) => std::mem::transmute::<Function, Get>(f)(instance, name),
            None if CStr::from_ptr(name) == c"vkEnumerateInstanceVersion" => no_version as *const c_void,
            None => std::ptr::null(),
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "system" fn vkGetPhysicalDeviceFeatures2(device: *mut c_void, features: *mut c_void) {
    type Get = unsafe extern "system" fn(*mut c_void, *mut c_void);
    if let Some(f) = find(c"vkGetPhysicalDeviceFeatures2") {
        // SAFETY: as above.
        unsafe { std::mem::transmute::<Function, Get>(f)(device, features) }
    }
}

#[unsafe(no_mangle)]
unsafe extern "system" fn vkCmdCopyBuffer(commands: *mut c_void, from: u64, to: u64, count: u32, parts: *const c_void) {
    type Copy = unsafe extern "system" fn(*mut c_void, u64, u64, u32, *const c_void);
    static COPY: OnceLock<Option<Function>> = OnceLock::new();
    if let Some(f) = COPY.get_or_init(|| find(c"vkCmdCopyBuffer")) {
        // SAFETY: as above. Buffers are 64-bit handles.
        unsafe { std::mem::transmute::<Function, Copy>(*f)(commands, from, to, count, parts) }
    }
}
