//! Copies a part of a video, or only its sound, into a file of its own. Nothing is encoded again,
//! so it takes seconds and loses nothing.

use anyhow::{Context, Result, ensure};
use std::path::Path;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::core::{GUID, HSTRING};

/// `from` and `to` are in seconds. A picture can only start where the encoder made a whole one, so
/// a clip can begin up to two seconds early.
pub fn cut(video: &Path, out: &Path, from: f64, to: f64, with_picture: bool) -> Result<()> {
    ensure!(to > from, "The end of the clip must be after its start");
    let _ = wasapi::initialize_mta();
    let ticks = |seconds: f64| (seconds.min(1e9) * 1e7) as i64;
    // SAFETY: plain COM calls. All pointers are to locals that outlive them.
    unsafe {
        MFStartup(MF_VERSION, MFSTARTUP_LITE)?;
        let reader = MFCreateSourceReaderFromURL(&HSTRING::from(video.as_os_str()), None)
            .context("Windows cannot read this video")?;
        let mut options = None;
        MFCreateAttributes(&mut options, 1)?;
        let options = options.context("No attributes")?;
        // Both streams come from one thread, which must not wait for itself.
        options.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1)?;
        let writer = MFCreateSinkWriterFromURL(&HSTRING::from(out.as_os_str()), None, &options)?;

        // For each stream of the video, its number in the copy.
        let mut places: Vec<Option<u32>> = Vec::new();
        let mut picture = None;
        while let Ok(kind) = reader.GetNativeMediaType(places.len() as u32, 0) {
            let stream = places.len() as u32;
            let major: GUID = kind.GetGUID(&MF_MT_MAJOR_TYPE)?;
            let is_picture = major == MFMediaType_Video;
            let wanted = major == MFMediaType_Audio || (is_picture && with_picture);
            reader.SetStreamSelection(stream, wanted)?;
            places.push(if wanted {
                let place = writer.AddStream(&kind)?;
                writer.SetInputMediaType(place, &kind, None)?;
                picture = picture.or(is_picture.then_some(stream));
                Some(place)
            } else {
                None
            });
        }
        ensure!(places.iter().any(Option::is_some), "There is nothing to copy in this video");
        writer.BeginWriting()?;
        reader.SetCurrentPosition(&GUID::zeroed(), &PROPVARIANT::from(ticks(from.max(0.0))))?;

        // The first picture decides where the copy really starts.
        let mut start = if picture.is_some() { None } else { Some(ticks(from.max(0.0))) };
        let mut early = Vec::new();
        let mut open: Vec<bool> = places.iter().map(Option::is_some).collect();
        let mut written = 0;
        while open.contains(&true) {
            let (mut stream, mut flags, mut time, mut sample) = (0, 0, 0, None);
            let any = MF_SOURCE_READER_ANY_STREAM.0 as u32;
            reader.ReadSample(any, 0, Some(&mut stream), Some(&mut flags), Some(&mut time), Some(&mut sample))?;
            let ended = flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0;
            if ended || time > ticks(to) {
                open[stream as usize] = false;
                reader.SetStreamSelection(stream, false)?;
                continue;
            }
            let Some(sample) = sample else { continue };
            if Some(stream) == picture && start.is_none() {
                start = Some(time);
            }
            early.push((stream, time, sample));
            let Some(start) = start else { continue };
            for (stream, time, sample) in early.drain(..) {
                if let (Some(place), true) = (places[stream as usize], time >= start) {
                    sample.SetSampleTime(time - start)?;
                    writer.WriteSample(place, &sample)?;
                    written += 1;
                }
            }
        }
        ensure!(written > 0, "There is nothing in this part of the video");
        writer.Finalize().context("The file cannot be completed")
    }
}
