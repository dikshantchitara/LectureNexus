//! Reads the text of documents: PDF with the reader that is part of Windows, and files of Word and
//! PowerPoint, which are packed XML. Pages that are only pictures go through Windows' text recognition.

use crate::session::Segment;
use anyhow::{Context, Result, bail, ensure};
use std::path::Path;
use unicode_segmentation::UnicodeSegmentation;
use windows::Data::Pdf::{PdfDocument, PdfPageRenderOptions};
use windows::Graphics::Imaging::BitmapDecoder;
use windows::Media::Ocr::OcrEngine;
use windows::Storage::StorageFile;
use windows::Storage::Streams::{DataReader, InMemoryRandomAccessStream};
use windows::Win32::Storage::IndexServer::*;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, STGM_READ, STGM_SHARE_DENY_NONE};
use windows::Win32::UI::Shell::PropertiesSystem::IInitializeWithStream;
use windows::Win32::UI::Shell::SHCreateStreamOnFileEx;
use windows::core::{GUID, HSTRING, Interface, PWSTR};

/// What the open dialog offers.
pub const EXTENSIONS: &[&str] = &["pdf", "docx", "pptx", "txt", "md"];
/// Kept beside the note, because their look says more than their text.
pub const KEPT: &[&str] = &["pdf", "docx", "pptx"];
/// Pages stand in for the minutes of a recording, so everything that knows times works with them.
pub const PAGE: f64 = 60.0;

/// The paragraphs of a page.
pub type Page = Vec<String>;

/// The file's ending in small letters.
pub fn kind(path: &Path) -> String {
    path.extension().unwrap_or_default().to_string_lossy().to_lowercase()
}

pub fn is_document(path: &Path) -> bool {
    EXTENSIONS.contains(&kind(path).as_str())
}

/// The text, page by page. `progress` gets percent.
pub fn read(path: &Path, progress: &dyn Fn(u64)) -> Result<Vec<Page>> {
    let pages = match kind(path).as_str() {
        "pdf" => read_pdf(path, progress)?,
        "docx" => word(&Archive::open(path)?)?,
        "pptx" => slides(&Archive::open(path)?)?,
        _ => plain(&decode(&std::fs::read(path).with_context(|| format!("Cannot open {}", path.display()))?)),
    };
    ensure!(pages.iter().any(|p| !p.is_empty()), "There is no text in this document");
    Ok(pages)
}

/// Lines with a place: page 3 is minute 3.
pub fn segments(pages: &[Page]) -> Vec<Segment> {
    let mut all = Vec::new();
    for (n, page) in pages.iter().enumerate() {
        // The rest is a pause, so that no sentence runs from one page into the next.
        let share = (PAGE - 5.0) / page.len().max(1) as f64;
        for (i, text) in page.iter().enumerate() {
            let start = (n + 1) as f64 * PAGE + i as f64 * share;
            all.push(Segment { start, end: start + share, text: text.clone() });
        }
    }
    all
}

// ---------- PDF ----------

fn open_pdf(path: &Path) -> Result<PdfDocument> {
    let full = std::path::absolute(path)?;
    let file = StorageFile::GetFileFromPathAsync(&HSTRING::from(full.as_os_str()))?.join();
    let file = file.with_context(|| format!("Cannot open {}", path.display()))?;
    PdfDocument::LoadFromFileAsync(&file)?.join().context("Windows cannot read this PDF. Does it need a password?")
}

fn read_pdf(path: &Path, progress: &dyn Fn(u64)) -> Result<Vec<Page>> {
    let document = open_pdf(path)?;
    let count = document.PageCount()?;
    // Without it, or for a scan, the pages are read as pictures.
    let mut texts = pdf_text(path).unwrap_or_else(|e| {
        tracing::warn!("Windows found no text in the PDF: {e:#}");
        Vec::new()
    });
    texts.resize(count as usize, String::new());
    // Windows may have none for the languages of this PC. The pages with text are still worth it.
    let mut eyes: Option<Option<OcrEngine>> = None;
    let mut pages = Vec::new();
    for (n, text) in texts.into_iter().enumerate() {
        progress(n as u64 * 100 / u64::from(count.max(1)));
        // A few letters can be a page number on a scanned page.
        let page = match text.trim().chars().count() < 20 {
            true => {
                let eyes = eyes.get_or_insert_with(|| open_eyes().inspect_err(|e| tracing::warn!("{e:#}")).ok());
                let seen = eyes.as_ref().map(|eyes| look_at(&document, n as u32, eyes));
                match seen {
                    Some(Ok(page)) => page,
                    Some(Err(e)) => {
                        tracing::warn!("Cannot recognise the text of page {}: {e:#}", n + 1);
                        pieces(&text)
                    }
                    None => pieces(&text),
                }
            }
            false => pieces(&text),
        };
        pages.push(page);
    }
    Ok(pages)
}

/// The text of each page, from the part of Windows that searches in PDF files.
fn pdf_text(path: &Path) -> Result<Vec<String>> {
    const READER: GUID = GUID::from_u128(0x6C337B26_3E38_4F98_813B_FBA18BAB64F5);
    let flags = IFILTER_INIT_CANON_PARAGRAPHS.0 | IFILTER_INIT_HARD_LINE_BREAKS.0 | IFILTER_INIT_CANON_SPACES.0;
    wasapi::initialize_mta().ok()?;
    let mut pages = Vec::new();
    // SAFETY: plain COM calls. All pointers are to locals that outlive them, and `room` is the size of
    // `buffer` without its last place, which stays zero.
    unsafe {
        let reader: IFilter = CoCreateInstance(&READER, None, CLSCTX_INPROC_SERVER)?;
        let file = HSTRING::from(std::path::absolute(path)?.as_os_str());
        let stream = SHCreateStreamOnFileEx(&file, (STGM_READ | STGM_SHARE_DENY_NONE).0, 0, false, None)?;
        reader.cast::<IInitializeWithStream>()?.Initialize(&stream, 0)?;
        let mut found = 0;
        let code = reader.Init(flags as u32, &[], &mut found);
        ensure!(code >= 0, "Windows error {code:#x}");
        loop {
            let mut chunk = STAT_CHUNK::default();
            if reader.GetChunk(&mut chunk) != 0 {
                return Ok(pages);
            }
            // The others are facts about the file.
            if chunk.flags != CHUNK_TEXT {
                continue;
            }
            let mut text = Vec::new();
            loop {
                let mut buffer = [0u16; 4097];
                let mut room = 4096;
                if reader.GetText(&mut room, PWSTR(buffer.as_mut_ptr())) < 0 {
                    break;
                }
                text.extend_from_slice(&buffer[..room.min(4096) as usize]);
            }
            pages.push(String::from_utf16_lossy(&text));
        }
    }
}

fn open_eyes() -> Result<OcrEngine> {
    let any = || OcrEngine::TryCreateFromLanguage(&OcrEngine::AvailableRecognizerLanguages()?.GetAt(0)?);
    OcrEngine::TryCreateFromUserProfileLanguages().or_else(|_| any()).context("Windows has no text recognition installed")
}

/// The text on the picture of a page.
fn look_at(document: &PdfDocument, page: u32, eyes: &OcrEngine) -> Result<Page> {
    let picture = draw(document, page, 1800)?;
    let picture = BitmapDecoder::CreateAsync(&picture)?.join()?.GetSoftwareBitmapAsync()?.join()?;
    let lines = eyes.RecognizeAsync(&picture)?.join()?.Lines()?;
    let mut text = String::new();
    for line in lines {
        text += &line.Text()?.to_string();
        text.push(' ');
    }
    Ok(pieces(&text))
}

fn draw(document: &PdfDocument, page: u32, width: u32) -> Result<InMemoryRandomAccessStream> {
    let picture = InMemoryRandomAccessStream::new()?;
    let options = PdfPageRenderOptions::new()?;
    options.SetDestinationWidth(width)?;
    document.GetPage(page)?.RenderWithOptionsToStreamAsync(&picture, &options)?.join()?;
    Ok(picture)
}

/// Height by width of every page of a PDF.
pub fn shapes(path: &Path) -> Result<Vec<f32>> {
    let document = open_pdf(path)?;
    let shape = |n| {
        let size = document.GetPage(n)?.Size()?;
        Ok(size.Height / size.Width.max(1.0))
    };
    (0..document.PageCount()?).map(shape).collect()
}

/// A page of a PDF as a PNG picture, counted from 1.
pub fn picture(path: &Path, page: u32) -> Result<Vec<u8>> {
    let document = open_pdf(path)?;
    ensure!((1..=document.PageCount()?).contains(&page), "There is no page {page}");
    let picture = draw(&document, page - 1, 1400)?;
    let size = u32::try_from(picture.Size()?)?;
    let reader = DataReader::CreateDataReader(&picture.GetInputStreamAt(0)?)?;
    reader.LoadAsync(size)?.join()?;
    let mut bytes = vec![0; size as usize];
    reader.ReadBytes(&mut bytes)?;
    Ok(bytes)
}

// ---------- Text ----------

/// Cuts a text without paragraphs into pieces of a few sentences.
fn pieces(text: &str) -> Page {
    const LONG: usize = 260;
    let mut all: Page = Vec::new();
    for sentence in text.split_sentence_bounds() {
        let sentence = sentence.split_whitespace().collect::<Vec<_>>().join(" ");
        match all.last_mut() {
            Some(last) if last.len() + sentence.len() < LONG => {
                last.push(' ');
                last.push_str(&sentence);
            }
            _ if sentence.is_empty() => {}
            _ => all.push(sentence),
        }
    }
    all.iter_mut().for_each(|p| *p = p.trim().to_owned());
    all
}

/// A printed page has about 3000 letters.
fn plain(text: &str) -> Vec<Page> {
    let mut pages = vec![Page::new()];
    let mut letters = 0;
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        if letters > 3000 {
            pages.push(Page::new());
            letters = 0;
        }
        letters += line.len();
        let line = line.trim().trim_start_matches('#');
        pages.last_mut().expect("never empty").extend(pieces(line));
    }
    pages
}

fn decode(bytes: &[u8]) -> String {
    let wide = |read: fn([u8; 2]) -> u16| {
        let units: Vec<u16> = bytes[2..].as_chunks::<2>().0.iter().map(|b| read(*b)).collect();
        String::from_utf16_lossy(&units)
    };
    match bytes {
        [0xFF, 0xFE, ..] => wide(u16::from_le_bytes),
        [0xFE, 0xFF, ..] => wide(u16::from_be_bytes),
        _ => match std::str::from_utf8(bytes) {
            Ok(text) => text.trim_start_matches('\u{feff}').to_owned(),
            Err(_) => from_code_page(bytes),
        },
    }
}

/// Older programs write in the code page of this PC.
fn from_code_page(bytes: &[u8]) -> String {
    use windows_sys::Win32::Globalization::{CP_ACP, MultiByteToWideChar};
    let mut wide = vec![0u16; bytes.len()];
    let size = i32::try_from(bytes.len()).unwrap_or(i32::MAX);
    // SAFETY: both buffers are at least `size` long, and a letter never becomes more units than it has bytes.
    let length = unsafe { MultiByteToWideChar(CP_ACP, 0, bytes.as_ptr(), size, wide.as_mut_ptr(), size) };
    String::from_utf16_lossy(&wide[..length.max(0) as usize])
}

// ---------- Word and PowerPoint ----------

/// What is read from the XML of a document.
enum Piece<'a> {
    Open(&'a str),
    Close(&'a str),
    Text(String),
}

/// Walks through XML. Only what office files use is known: no comments with tags in them, no CDATA.
fn walk(xml: &str) -> impl Iterator<Item = Piece<'_>> {
    let mut rest = xml;
    let mut closing = None;
    std::iter::from_fn(move || {
        if let Some(name) = closing.take() {
            return Some(Piece::Close(name));
        }
        if rest.is_empty() {
            return None;
        }
        if let Some(tag) = rest.strip_prefix('<') {
            let (tag, after) = tag.split_once('>').unwrap_or((tag, ""));
            rest = after;
            if let Some(name) = tag.strip_prefix('/') {
                return Some(Piece::Close(name.trim()));
            }
            let name = tag.split(char::is_whitespace).next().unwrap_or(tag).trim_end_matches('/');
            if tag.ends_with('/') {
                closing = Some(name);
            } else if name == "mc:Fallback" {
                // The same once more, for programs that are older than the first way to say it.
                rest = rest.split_once("</mc:Fallback>").map_or("", |(_, after)| after);
            }
            return Some(Piece::Open(name));
        }
        let end = rest.find('<').unwrap_or(rest.len());
        let (text, after) = rest.split_at(end);
        rest = after;
        Some(Piece::Text(unescape(text)))
    })
}

fn unescape(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some((before, after)) = rest.split_once('&') {
        out += before;
        let Some((name, after)) = after.split_once(';') else {
            out.push('&');
            rest = after;
            continue;
        };
        let number = |digits: &str| match digits.strip_prefix('x') {
            Some(hex) => u32::from_str_radix(hex, 16).ok(),
            None => digits.parse().ok(),
        };
        match name {
            "amp" => out.push('&'),
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "quot" => out.push('"'),
            "apos" => out.push('\''),
            _ => out.extend(name.strip_prefix('#').and_then(number).and_then(char::from_u32)),
        }
        rest = after;
    }
    out + rest
}

/// Adds a finished paragraph to the last page.
fn finish(paragraph: &mut String, pages: &mut [Page]) {
    let text = paragraph.split_whitespace().collect::<Vec<_>>().join(" ");
    paragraph.clear();
    if let Some(page) = pages.last_mut().filter(|_| !text.is_empty()) {
        // Long ones are cut, so that a place in the text can be found again.
        page.extend(pieces(&text));
    }
}

fn word(archive: &Archive) -> Result<Vec<Page>> {
    let xml = archive.text("word/document.xml")?;
    let mut pages = vec![Page::new()];
    let mut paragraph = String::new();
    let (mut is_text, mut in_table) = (false, 0);
    for piece in walk(&xml) {
        match piece {
            Piece::Open("w:t") => is_text = true,
            Piece::Close("w:t") => is_text = false,
            Piece::Text(text) if is_text => paragraph += &text,
            Piece::Open("w:tab") => paragraph.push(' '),
            // Word writes down where its pages ended.
            Piece::Open("w:lastRenderedPageBreak") => {
                finish(&mut paragraph, &mut pages);
                pages.push(Page::new());
            }
            Piece::Open("w:br") => paragraph.push(' '),
            Piece::Open("w:tbl") => in_table += 1,
            Piece::Close("w:tbl") => in_table -= 1,
            Piece::Close("w:tc") => paragraph += " | ",
            Piece::Close("w:tr") => {
                paragraph = paragraph.trim_end_matches([' ', '|']).to_owned();
                finish(&mut paragraph, &mut pages);
            }
            Piece::Close("w:p") if in_table > 0 => paragraph.push(' '),
            Piece::Close("w:p") => finish(&mut paragraph, &mut pages),
            _ => {}
        }
    }
    finish(&mut paragraph, &mut pages);
    if pages.len() == 1 {
        // Written by a program that does not count pages.
        return Ok(plain(&pages[0].join("\n")));
    }
    Ok(pages)
}

fn slides(archive: &Archive) -> Result<Vec<Page>> {
    let mut pages = Vec::new();
    // Some programs leave the numbers of deleted slides out.
    for n in 1..=999 {
        let name = format!("ppt/slides/slide{n}.xml");
        if archive.find(&name).is_none() {
            continue;
        }
        let xml = archive.text(&name)?;
        pages.push(Page::new());
        let mut paragraph = String::new();
        let mut is_text = false;
        for piece in walk(&xml) {
            match piece {
                Piece::Open("a:t") => is_text = true,
                Piece::Close("a:t") => is_text = false,
                Piece::Text(text) if is_text => paragraph += &text,
                Piece::Open("a:br") => paragraph.push(' '),
                Piece::Close("a:p") => finish(&mut paragraph, &mut pages),
                _ => {}
            }
        }
    }
    ensure!(!pages.is_empty(), "There are no slides in this file");
    Ok(pages)
}

/// A ZIP file, of which only the texts are read.
struct Archive {
    bytes: Vec<u8>,
}

impl Archive {
    fn open(path: &Path) -> Result<Self> {
        let bytes = std::fs::read(path).with_context(|| format!("Cannot open {}", path.display()))?;
        // Old and protected files have another form.
        ensure!(bytes.starts_with(b"PK"), "This is no Word or PowerPoint file of today, or it has a password");
        Ok(Self { bytes })
    }

    fn number(&self, at: usize, size: usize) -> Option<usize> {
        let bytes = self.bytes.get(at..at.checked_add(size)?)?;
        Some(bytes.iter().rev().fold(0, |n, b| n << 8 | usize::from(*b)))
    }

    /// Unpacks one file.
    fn text(&self, name: &str) -> Result<String> {
        /// Nothing sensible is larger, and a small file can unpack to an endless one.
        const MOST: usize = 200_000_000;
        let (method, start, size) = self.find(name).with_context(|| format!("{name} is missing in this file"))?;
        let packed = self.bytes.get(start..start.saturating_add(size)).context("The file is damaged")?;
        let bytes = match method {
            0 => packed.to_vec(),
            8 => miniz_oxide::inflate::decompress_to_vec_with_limit(packed, MOST)
                .map_err(|e| anyhow::anyhow!("The file is damaged: {e}"))?,
            _ => bail!("This file is packed in an unknown way"),
        };
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    /// How a file is packed, where it starts and its size, from the list at the end.
    fn find(&self, name: &str) -> Option<(usize, usize, usize)> {
        let end = self.bytes.windows(4).rposition(|w| w == b"PK\x05\x06")?;
        let mut at = self.number(end + 16, 4)?;
        for _ in 0..self.number(end + 10, 2)? {
            if self.bytes.get(at..at.checked_add(4)?)? != b"PK\x01\x02" {
                return None;
            }
            let length = self.number(at + 28, 2)?;
            if self.bytes.get(at + 46..at + 46 + length)? == name.as_bytes() {
                let place = self.number(at + 42, 4)?;
                let start = place + 30 + self.number(place + 26, 2)? + self.number(place + 28, 2)?;
                return Some((self.number(at + 10, 2)?, start, self.number(at + 20, 4)?));
            }
            at += 46 + length + self.number(at + 30, 2)? + self.number(at + 32, 2)?;
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A ZIP file with one packed text for each name.
    fn zip(files: &[(&str, &str)]) -> Vec<u8> {
        let (mut out, mut list) = (Vec::new(), Vec::new());
        let two = |n: usize| (n as u16).to_le_bytes();
        let four = |n: usize| (n as u32).to_le_bytes();
        for (name, text) in files {
            let packed = miniz_oxide::deflate::compress_to_vec(text.as_bytes(), 6);
            let place = out.len();
            let facts = [&two(8)[..], &[0; 8], &four(packed.len()), &four(text.len()), &two(name.len()), &two(0)].concat();
            out.extend([b"PK\x03\x04\x14\0\0\0", &facts[..], name.as_bytes(), &packed].concat());
            list.extend([b"PK\x01\x02\x14\0\x14\0\0\0", &facts[..], &[0; 10], &four(place), name.as_bytes()].concat());
        }
        let start = out.len();
        out.extend(&list);
        out.extend([b"PK\x05\x06\0\0\0\0", &two(files.len())[..], &two(files.len()), &four(list.len()), &four(start), &two(0)].concat());
        out
    }

    #[test]
    fn word_files_are_read_page_by_page() {
        let xml = "<w:document><w:body><w:p><w:pPr><w:pStyle w:val=\"Heading1\"/></w:pPr><w:r><w:t>Heaps &amp; trees</w:t></w:r></w:p>\
            <w:p><w:r><w:t xml:space=\"preserve\">A heap </w:t></w:r><w:r><w:t>is a tree.</w:t></w:r></w:p>\
            <w:tbl><w:tr><w:tc><w:p><w:r><w:t>a</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>b</w:t></w:r></w:p></w:tc></w:tr></w:tbl>\
            <w:p><w:r><w:lastRenderedPageBreak/><w:t>&#x939;&#2367;&lt;T></w:t></w:r></w:p></w:body></w:document>";
        let archive = Archive { bytes: zip(&[("a.xml", "other"), ("word/document.xml", xml)]) };
        let pages = word(&archive).unwrap();
        assert_eq!(pages, [vec!["Heaps & trees", "A heap is a tree.", "a | b"], vec!["हि<T>"]]);
        let lines = segments(&pages);
        assert_eq!((lines[0].start, lines[3].start), (60.0, 120.0));
        assert!(lines.windows(2).all(|w| w[0].end <= w[1].start + 0.001));
        assert!(archive.text("missing.xml").is_err());
    }

    #[test]
    fn slides_are_pages_and_damaged_files_are_refused() {
        let slide = |text: &str| format!("<p:sld><a:p><a:r><a:t>{text}</a:t></a:r></a:p><a:p/></p:sld>");
        let (one, two) = (slide("First"), slide("Second"));
        // The third of five slides was deleted, and one says something twice.
        let twice = slide("Third</a:t><mc:Choice/><mc:Fallback><a:t>Third</a:t></mc:Fallback><a:t>");
        let gap = zip(&[("ppt/slides/slide1.xml", &one), ("ppt/slides/slide4.xml", &twice)]);
        assert_eq!(slides(&Archive { bytes: gap }).unwrap(), [["First"], ["Third"]]);
        let bytes = zip(&[("ppt/slides/slide1.xml", &one), ("ppt/slides/slide2.xml", &two)]);
        assert_eq!(slides(&Archive { bytes: bytes.clone() }).unwrap(), [["First"], ["Second"]]);
        // Cut or changed anywhere, it must fail and not crash.
        for n in 0..bytes.len() {
            let mut broken = bytes.clone();
            broken[n] ^= 0xFF;
            let _ = slides(&Archive { bytes: broken });
            let _ = slides(&Archive { bytes: bytes[..n].to_vec() });
        }
        assert_eq!(decode(&[0xFF, 0xFE, 0x41, 0]), "A");
        assert_eq!(decode("\u{feff}हिंदी".as_bytes()), "हिंदी");
        assert_eq!(decode(b"plain \xE9").chars().count(), 7);
        let long = "One sentence that says something. ".repeat(30);
        assert!(pieces(&long).iter().all(|p| p.len() < 300) && pieces(&long).len() > 3);
    }
}
