//! Writes pictures and sound into an MP4 file (H.264 and AAC) with Media Foundation. The file is
//! written in fragments, so that a crash or a power cut only costs the last seconds.

use super::SOUND_RATE;
use super::screen::{Gpu, Screen};
use crate::config::Quality;
use anyhow::{Context, Result};
use std::mem::ManuallyDrop;
use std::path::Path;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::IDXGIAdapter1;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::core::{GUID, HSTRING, Interface};

/// Pictures that may wait for the encoder. If it is slower than that, the others come later.
const WAITING: u32 = 12;
/// Seconds between pictures that a player can jump to.
const JUMP: u32 = 2;

pub struct Encoder {
    writer: IMFSinkWriter,
    pictures: u32,
    sounds: u32,
    pool: IMFVideoSampleAllocatorEx,
    scaler: Scaler,
    /// Pictures per second, and how many there are so far.
    rate: i64,
    shown: i64,
    heard: usize,
}

impl Encoder {
    pub fn create(gpu: &Gpu, file: &Path, from: (u32, u32), quality: Quality, hardware: bool) -> Result<Self> {
        let size = fit(from, quality.largest());
        let rate = quality.pictures();
        // SAFETY: plain COM calls. All pointers are to locals that outlive them. Every start of
        // Media Foundation may stay open until the app ends.
        unsafe {
            MFStartup(MF_VERSION, MFSTARTUP_LITE)?;
            let (mut token, mut manager) = (0, None);
            MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
            let manager: IMFDXGIDeviceManager = manager.context("No device manager")?;
            manager.ResetDevice(&gpu.device, token)?;

            let options = attributes()?;
            options.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, hardware.into())?;
            // Pictures and sound come from one thread, which must not wait for itself.
            options.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1)?;
            options.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_FMPEG4)?;
            options.SetUnknown(&MF_SINK_WRITER_D3D_MANAGER, &manager)?;
            let writer = MFCreateSinkWriterFromURL(&HSTRING::from(file.as_os_str()), None, &options)?;

            let video = |subtype: &GUID| -> Result<IMFMediaType> {
                let kind = MFCreateMediaType()?;
                kind.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
                kind.SetGUID(&MF_MT_SUBTYPE, subtype)?;
                kind.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
                kind.SetUINT64(&MF_MT_FRAME_SIZE, pair(size.0, size.1))?;
                kind.SetUINT64(&MF_MT_FRAME_RATE, pair(rate, 1))?;
                kind.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pair(1, 1))?;
                // Without these, players guess and colours look washed out.
                kind.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
                kind.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
                kind.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
                kind.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
                Ok(kind)
            };
            let coded = video(&MFVideoFormat_H264)?;
            coded.SetUINT32(&MF_MT_AVG_BITRATE, quality.bits(size))?;
            coded.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)?;
            let pictures = writer.AddStream(&coded)?;
            let plain = video(&MFVideoFormat_NV12)?;
            let coding = attributes()?;
            coding.SetUINT32(&CODECAPI_AVEncMPVGOPSize, rate * JUMP)?;
            coding.SetUINT32(
                &CODECAPI_AVEncCommonRateControlMode,
                eAVEncCommonRateControlMode_UnconstrainedVBR.0 as u32,
            )?;
            writer.SetInputMediaType(pictures, &plain, &coding).context("The encoder refuses this picture size")?;

            let sound = |subtype: &GUID, bytes: u32| -> Result<IMFMediaType> {
                let kind = MFCreateMediaType()?;
                kind.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
                kind.SetGUID(&MF_MT_SUBTYPE, subtype)?;
                kind.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
                kind.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, SOUND_RATE as u32)?;
                kind.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
                kind.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, bytes)?;
                Ok(kind)
            };
            // 192 kbit per second, the most that this encoder offers.
            let sounds = writer.AddStream(&sound(&MFAudioFormat_AAC, 24_000)?)?;
            let pcm = sound(&MFAudioFormat_PCM, SOUND_RATE as u32 * 4)?;
            pcm.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 4)?;
            writer.SetInputMediaType(sounds, &pcm, None)?;
            writer.BeginWriting()?;

            let mut pool = std::ptr::null_mut();
            MFCreateVideoSampleAllocatorEx(&IMFVideoSampleAllocatorEx::IID, &mut pool)?;
            let pool = IMFVideoSampleAllocatorEx::from_raw(pool);
            pool.SetDirectXManager(&manager)?;
            let kind = attributes()?;
            kind.SetUINT32(&MF_SA_D3D11_BINDFLAGS, (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_VIDEO_ENCODER.0) as u32)?;
            pool.InitializeSampleAllocatorEx(2, WAITING, &kind, &plain)?;

            let mut encoder = Self {
                writer,
                pictures,
                sounds,
                pool,
                scaler: Scaler::new(gpu, size)?,
                rate: rate.into(),
                shown: 0,
                heard: 0,
            };
            // The encoder only starts with its first picture, so its trouble shows now.
            encoder.first()?;
            tracing::info!(
                "Video of {}x{}, {rate} pictures per second, encoded by {}",
                size.0,
                size.1,
                if hardware { "the graphics card if it can" } else { "the processor" }
            );
            Ok(encoder)
        }
    }

    /// Brings the pictures up to a time in seconds with what the screen shows now, and returns how
    /// many are still missing, because the encoder has no room for them yet. Every place gets a
    /// picture: a file in fragments loses the time of those that are left out.
    pub fn show(&mut self, screen: &Screen, time: f64) -> Result<i64> {
        let due = (time * self.rate as f64) as i64 + 1;
        while self.shown < due {
            // SAFETY: plain COM call.
            let sample = match unsafe { self.pool.AllocateSample() } {
                Ok(sample) => sample,
                Err(e) if e.code() == MF_E_SAMPLEALLOCATOR_EMPTY => break,
                Err(e) => return Err(e.into()),
            };
            match &screen.picture {
                Some(picture) => self.scaler.draw(picture, screen.shown, &sample)?,
                None => self.scaler.clear(&sample)?,
            }
            self.write(&sample)?;
        }
        Ok((due - self.shown).max(0))
    }

    /// An empty board, until there is something to see.
    fn first(&mut self) -> Result<()> {
        // SAFETY: plain COM call.
        let sample = unsafe { self.pool.AllocateSample()? };
        self.scaler.clear(&sample)?;
        self.write(&sample)
    }

    fn write(&mut self, sample: &IMFSample) -> Result<()> {
        let time = |picture: i64| picture * 10_000_000 / self.rate;
        let (from, to) = (time(self.shown), time(self.shown + 1));
        self.shown += 1;
        // SAFETY: plain COM calls.
        unsafe {
            // A picture from the pool counts as empty until it is told its length.
            let buffer = sample.GetBufferByIndex(0)?;
            buffer.SetCurrentLength(buffer.GetMaxLength()?)?;
            sample.SetSampleTime(from)?;
            sample.SetSampleDuration(to - from)?;
            self.writer.WriteSample(self.pictures, sample).context("The encoder does not take pictures")
        }
    }

    pub fn sound(&mut self, samples: &[f32]) -> Result<()> {
        let frames = samples.len() / 2;
        if frames == 0 {
            return Ok(());
        }
        let time = |frames: usize| (frames as i64) * 10_000_000 / SOUND_RATE as i64;
        // SAFETY: plain COM calls. The buffer has room for two bytes per sample and stays locked
        // while it is filled.
        unsafe {
            let bytes = (frames * 4) as u32;
            let buffer = MFCreateMemoryBuffer(bytes)?;
            let mut data = std::ptr::null_mut();
            buffer.Lock(&mut data, None, None)?;
            let place = std::slice::from_raw_parts_mut(data, bytes as usize);
            for (two, sample) in place.as_chunks_mut::<2>().0.iter_mut().zip(samples) {
                *two = ((sample.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes();
            }
            buffer.Unlock()?;
            buffer.SetCurrentLength(bytes)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(time(self.heard))?;
            self.heard += frames;
            sample.SetSampleDuration(time(frames))?;
            self.writer.WriteSample(self.sounds, &sample).context("The sound cannot be written")
        }
    }

    pub fn finish(self) -> Result<()> {
        // SAFETY: plain COM call.
        unsafe { self.writer.Finalize() }.context("The video cannot be completed")
    }
}

/// Whether a graphics card can encode by itself. Some that are made for laptops cannot.
pub fn can_encode(card: &IDXGIAdapter1) -> Result<bool> {
    // SAFETY: plain COM calls that fill locals. The list and what is in it are given back.
    unsafe {
        MFStartup(MF_VERSION, MFSTARTUP_LITE)?;
        let id = card.GetDesc1()?.AdapterLuid;
        let of = attributes()?;
        of.SetBlob(&MFT_ENUM_ADAPTER_LUID, std::slice::from_raw_parts((&raw const id).cast(), size_of_val(&id)))?;
        let wanted = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_H264 };
        let (mut list, mut count) = (std::ptr::null_mut(), 0);
        MFTEnum2(MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG_HARDWARE, None, Some(&wanted), &of, &mut list, &mut count)?;
        for n in 0..count as usize {
            drop(list.add(n).read());
        }
        CoTaskMemFree(Some(list.cast()));
        Ok(count > 0)
    }
}

fn attributes() -> Result<IMFAttributes> {
    let mut made = None;
    // SAFETY: fills a local.
    unsafe { MFCreateAttributes(&mut made, 4)? };
    made.context("No attributes")
}

fn pair(high: u32, low: u32) -> u64 {
    u64::from(high) << 32 | u64::from(low)
}

/// The size of the video: as large as the picture, within limits, in the same shape. H.264 needs
/// even numbers.
fn fit((w, h): (u32, u32), (most_w, most_h): (u32, u32)) -> (u32, u32) {
    let scale = (f64::from(most_w) / f64::from(w)).min(f64::from(most_h) / f64::from(h)).min(1.0);
    let even = |n: u32| (((f64::from(n) * scale) / 2.0).round() as u32 * 2).max(128);
    (even(w), even(h))
}

/// Scales pictures and turns their colours into what the encoder wants, on the graphics card.
struct Scaler {
    device: ID3D11VideoDevice,
    context: ID3D11VideoContext1,
    size: (u32, u32),
    /// For pictures of one size.
    ready: Option<(u32, u32, ID3D11VideoProcessorEnumerator, ID3D11VideoProcessor)>,
    black: ID3D11Texture2D,
}

impl Scaler {
    fn new(gpu: &Gpu, size: (u32, u32)) -> Result<Self> {
        let mut black = None;
        let small = D3D11_TEXTURE2D_DESC {
            Width: 16,
            Height: 16,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
            ..Default::default()
        };
        let zeros = [0u8; 16 * 16 * 4];
        let data = D3D11_SUBRESOURCE_DATA { pSysMem: zeros.as_ptr().cast(), SysMemPitch: 64, SysMemSlicePitch: 0 };
        // SAFETY: `zeros` holds the 16 by 16 pixels that the description asks for.
        unsafe { gpu.device.CreateTexture2D(&small, Some(&data), Some(&mut black))? };
        Ok(Self {
            device: gpu.device.cast()?,
            context: gpu.context.cast()?,
            size,
            ready: None,
            black: black.context("No memory for a picture")?,
        })
    }

    fn clear(&mut self, onto: &IMFSample) -> Result<()> {
        let black = self.black.clone();
        self.draw(&black, (16, 16), onto)
    }

    fn draw(&mut self, picture: &ID3D11Texture2D, shown: (u32, u32), onto: &IMFSample) -> Result<()> {
        // SAFETY: plain D3D calls. The views and textures are owned here until after the last one.
        unsafe {
            let mut from = D3D11_TEXTURE2D_DESC::default();
            picture.GetDesc(&mut from);
            if self.ready.as_ref().is_none_or(|r| (r.0, r.1) != (from.Width, from.Height)) {
                self.ready = Some(self.prepare(from.Width, from.Height)?);
            }
            let Some((_, _, list, processor)) = &self.ready else { unreachable!() };

            let buffer: IMFDXGIBuffer = onto.GetBufferByIndex(0)?.cast()?;
            let mut texture = std::ptr::null_mut();
            buffer.GetResource(&ID3D11Texture2D::IID, &mut texture)?;
            let texture = ID3D11Texture2D::from_raw(texture);
            let to = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2DARRAY,
                Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                    Texture2DArray: D3D11_TEX2D_ARRAY_VPOV {
                        MipSlice: 0,
                        FirstArraySlice: buffer.GetSubresourceIndex()?,
                        ArraySize: 1,
                    },
                },
            };
            let mut target = None;
            self.device.CreateVideoProcessorOutputView(&texture, list, &to, Some(&mut target))?;
            let of = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                FourCC: 0,
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: 0 },
                },
            };
            let mut source = None;
            self.device.CreateVideoProcessorInputView(picture, list, &of, Some(&mut source))?;

            let whole = RECT { left: 0, top: 0, right: shown.0 as i32, bottom: shown.1 as i32 };
            let place = centred(shown, self.size);
            self.context.VideoProcessorSetStreamSourceRect(processor, 0, true, Some(&whole));
            self.context.VideoProcessorSetStreamDestRect(processor, 0, true, Some(&place));
            let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: ManuallyDrop::new(source),
                ..Default::default()
            };
            let target = target.context("No place to draw")?;
            let drawn = self.context.VideoProcessorBlt(processor, &target, 0, std::slice::from_ref(&stream));
            ManuallyDrop::drop(&mut stream.pInputSurface);
            Ok(drawn?)
        }
    }

    unsafe fn prepare(
        &self,
        w: u32,
        h: u32,
    ) -> Result<(u32, u32, ID3D11VideoProcessorEnumerator, ID3D11VideoProcessor)> {
        let rate = DXGI_RATIONAL { Numerator: 30, Denominator: 1 };
        let content = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: rate,
            InputWidth: w,
            InputHeight: h,
            OutputFrameRate: rate,
            OutputWidth: self.size.0,
            OutputHeight: self.size.1,
            Usage: D3D11_VIDEO_USAGE_OPTIMAL_QUALITY,
        };
        // SAFETY: plain D3D calls.
        unsafe {
            let list = self.device.CreateVideoProcessorEnumerator(&content)?;
            let processor = self.device.CreateVideoProcessor(&list, 0)?;
            self.context.VideoProcessorSetStreamColorSpace1(&processor, 0, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709);
            self.context.VideoProcessorSetOutputColorSpace1(&processor, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709);
            // Drivers must not "improve" text and faces.
            self.context.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
            Ok((w, h, list, processor))
        }
    }
}

/// Where a picture goes in the video: as large as fits, in the middle.
fn centred(picture: (u32, u32), video: (u32, u32)) -> RECT {
    let scale = (f64::from(video.0) / f64::from(picture.0)).min(f64::from(video.1) / f64::from(picture.1));
    let (w, h) = ((f64::from(picture.0) * scale).round() as i32, (f64::from(picture.1) * scale).round() as i32);
    let (left, top) = ((video.0 as i32 - w) / 2, (video.1 as i32 - h) / 2);
    RECT { left, top, right: left + w, bottom: top + h }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn videos_keep_the_shape_of_the_picture() {
        assert_eq!(fit((1920, 1200), (1920, 1080)), (1728, 1080));
        assert_eq!(fit((1281, 721), (1920, 1080)), (1282, 722));
        assert_eq!(fit((3840, 2160), (3840, 2160)), (3840, 2160));
        assert_eq!(fit((40, 900), (1920, 1080)), (128, 900));
        // A window that got narrower stands in the middle.
        let place = centred((500, 1000), (1000, 1000));
        assert_eq!((place.left, place.top, place.right, place.bottom), (250, 0, 750, 1000));
    }
}
