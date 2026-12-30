//! Pictures of a screen or a window, from Windows Graphics Capture. A window is recorded even while
//! others cover it.

use super::targets::Target;
use anyhow::{Context, Result, ensure};
use windows::Graphics::Capture::{
    Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{HMODULE, HWND};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE, IDXGIAdapter1, IDXGIDevice, IDXGIFactory6,
};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, HMONITOR, MONITORINFO};
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::WindowsAndMessaging::IsWindow;
use windows::core::{Interface, factory};

const FORMAT: DirectXPixelFormat = DirectXPixelFormat::B8G8R8A8UIntNormalized;

/// The lowest that Windows knows. What is on the screen always goes first.
const BEHIND_ALL: i32 = -7;

/// The graphics card that makes the video.
pub struct Gpu {
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
}

impl Gpu {
    /// The strongest card of the PC. In a laptop with two, it is not the one that shows the desktop.
    pub fn strongest() -> Result<IDXGIAdapter1> {
        // SAFETY: plain COM calls.
        unsafe {
            let all: IDXGIFactory6 = CreateDXGIFactory1()?;
            Ok(all.EnumAdapterByGpuPreference(0, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE)?)
        }
    }

    /// Without a card, this is the one that shows the desktop.
    pub fn new(card: Option<&IDXGIAdapter1>) -> Result<Self> {
        let (mut device, mut context) = (None, None);
        let kind = if card.is_some() { D3D_DRIVER_TYPE_UNKNOWN } else { D3D_DRIVER_TYPE_HARDWARE };
        // SAFETY: plain D3D calls that fill two locals.
        unsafe {
            D3D11CreateDevice(
                card.map(std::ops::Deref::deref),
                kind,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?;
            let device: ID3D11Device = device.context("No graphics device")?;
            if let Err(e) = device.cast::<IDXGIDevice>()?.SetGPUThreadPriority(BEHIND_ALL) {
                tracing::debug!("The video has the same priority as the screen: {e}");
            }
            // The encoder uses the device from threads of its own.
            let _ = device.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
            Ok(Self { device, context: context.context("No graphics device")? })
        }
    }
}

pub struct Screen {
    context: ID3D11DeviceContext,
    device: ID3D11Device,
    shared: IDirect3DDevice,
    target: Target,
    frames: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    frames_size: SizeInt32,
    /// Width and height at the start.
    pub size: (u32, u32),
    /// The latest picture. It is kept, because Windows only sends one when something changed.
    pub picture: Option<ID3D11Texture2D>,
    /// How much of the picture is in use. A window can change its size.
    pub shown: (u32, u32),
}

impl Screen {
    pub fn open(gpu: &Gpu, target: Target) -> Result<Self> {
        let gone = "This window or screen is not there any more, choose another";
        let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
        // SAFETY: Windows checks the handles and refuses those that are gone.
        let item: GraphicsCaptureItem = unsafe {
            match target {
                Target::Window(id) => interop.CreateForWindow(HWND(id as _)).context(gone)?,
                Target::Screen(_) => interop.CreateForMonitor(HMONITOR(target.monitor() as _)).context(gone)?,
            }
        };
        let size = item.Size()?;
        ensure!(size.Width > 1 && size.Height > 1, "Open the window first, it is minimised");
        // SAFETY: plain COM call.
        let shared: IDirect3DDevice = unsafe {
            CreateDirect3D11DeviceFromDXGIDevice(&gpu.device.cast::<IDXGIDevice>()?)?.cast()?
        };
        let frames = Direct3D11CaptureFramePool::CreateFreeThreaded(&shared, FORMAT, 2, size)?;
        let session = frames.CreateCaptureSession(&item)?;
        session.StartCapture()?;
        let shown = (size.Width as u32, size.Height as u32);
        Ok(Self {
            context: gpu.context.clone(),
            device: gpu.device.clone(),
            shared,
            target,
            frames,
            session,
            frames_size: size,
            size: shown,
            picture: None,
            shown,
        })
    }

    /// Whether the window was closed, or the screen unplugged. The capture has an event for this,
    /// but it does not come without a message loop.
    pub fn is_gone(&self) -> bool {
        // SAFETY: plain Win32 calls. Windows checks the handles.
        unsafe {
            match self.target {
                Target::Window(id) => !IsWindow(Some(HWND(id as _))).as_bool(),
                Target::Screen(id) => {
                    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
                    id != 0 && !GetMonitorInfoW(HMONITOR(id as _), &mut info).as_bool()
                }
            }
        }
    }

    /// Takes the newest picture, if there is a new one.
    pub fn look(&mut self) -> Result<()> {
        // Older ones that were not fetched in time are skipped.
        let newest = std::iter::from_fn(|| self.frames.TryGetNextFrame().ok()).last();
        let Some(frame) = newest else { return Ok(()) };
        let size = frame.ContentSize()?;
        // SAFETY: plain COM and D3D calls. The frame, and so its texture, lives until the end.
        unsafe {
            let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
            let texture: ID3D11Texture2D = access.GetInterface()?;
            let mut have = D3D11_TEXTURE2D_DESC::default();
            texture.GetDesc(&mut have);
            let mut kept = D3D11_TEXTURE2D_DESC::default();
            if let Some(picture) = &self.picture {
                picture.GetDesc(&mut kept);
            }
            if (kept.Width, kept.Height) != (have.Width, have.Height) {
                let like = D3D11_TEXTURE2D_DESC {
                    BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
                    MiscFlags: 0,
                    ..have
                };
                self.picture = None;
                self.device.CreateTexture2D(&like, None, Some(&mut self.picture))?;
            }
            let picture = self.picture.as_ref().context("No memory for the picture")?;
            self.context.CopyResource(picture, &texture);
            self.shown = (
                (size.Width.max(1) as u32).min(have.Width),
                (size.Height.max(1) as u32).min(have.Height),
            );
        }
        frame.Close()?;
        if size != self.frames_size && size.Width > 0 && size.Height > 0 {
            self.frames.Recreate(&self.shared, FORMAT, 2, size)?;
            self.frames_size = size;
        }
        Ok(())
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.frames.Close();
    }
}
