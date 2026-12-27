# LectureNexus

A Windows app that records lectures, meetings and videos. It writes them down with Whisper on your own
processor, turns them into notes, and keeps a video of the screen if you want one. It understands English, Hinglish, and speech that switches
between the two. A language model can write the notes, online with your own keys or on this PC. Without
one, the app picks the important lines itself.

Sound and video never leave your PC. The text only does if you add a key for an online service or connect Notion.

## Use

1. Open `LectureNexus.exe`.
2. Say what it is: a lecture, a meeting, or a talk or video.
3. Say what to keep: notes, notes and video, or only video.
4. Play it, or join the call, and press **Start recording**. Press **Finish** at the end.

**Make notes from a file** does the same for recordings you already have: MP3, M4A, WAV, MP4 and
whatever else Windows can play.

Closing the window keeps the app in the system tray, recording included. Quit from the tray icon.

| Screen | What it does |
|---|---|
| Record | Live transcript, with important lines underlined, definitions bracketed and complexities circled |
| Library | All notes and videos in a folder tree, with search, a player, a reader and an editor |
| AI keys | Which language model writes the notes, your keys, and how the notes are written |
| Connect | The notes folder, a copy to Obsidian or any other folder, and Notion |
| Settings | Video quality, saving, room noise, processor use and shortcuts. Speech models and cue phrases are under Advanced |
| Log | What the app is doing |

| Shortcut | Action |
|---|---|
| `Ctrl+Alt+R` | Start or resume |
| `Ctrl+Alt+P` | Pause |
| `Ctrl+Alt+M` | Mark this moment, to find it again in the note |
| `Ctrl+Alt+S` | Save now. While paused, finish the recording |

If another program already uses a shortcut, the app adds Shift to it by itself and shows that under
Settings, where you can also choose your own.

## How notes are filed

Windows tells the app which video is playing, so each video gets its own file:

```
Documents\CrashNotes\
  Channel name\
    Video title.md
    Video title.mp4          the recorded video, if you keep one
  Meetings\
  Imported files\            made from a file
  Other lectures\            no video title was available
  transcripts\               raw text, written live, for recovery after a crash
```

- With **Start and finish by itself when a video plays** ticked, recording needs no clicks. It finishes
  45 seconds after playback stops.
- A new video starts a new note by itself. Watching the rest of a video later continues its note.
- Times are positions in the video where the player reports them, and recording time otherwise.

## Meetings

Choosing **Meeting** adds your microphone to the sound of the PC, because a call does not play your own
voice back to you. Lines are marked **Me** and **Others**, by which of the two is louder. Headphones make
that more reliable. The whole call is one note, filed under Meetings, with decisions, action items to
tick off, the discussion, and open questions.

Tell everyone that you record. In many places the law asks for their consent.

## Video

**Choose** picks the whole screen or one window. For one browser tab, drag it out of its window first
and choose that window. A window is recorded even while others cover it, but not while it is minimised.
The video has the sound of the PC, and your microphone if **Listen to** includes it. The microphone can
be turned off and on during the recording. When the window is closed, the recording ends by itself.

In the Library the video plays above its notes. Click a time to play from there, and turn on subtitles
in the player. **Save a clip** cuts a part out without loss, **Save only the sound** makes an M4A.
**Make notes from this video** writes notes for a video that has none.

An hour takes 1.8 GB at most in normal quality, and far less when little moves. The recording ends
before the disk is full. If the app or the PC crashes, the video up to that point is in the Library at
the next start. Films and shows with copy protection stay black, which no recorder can change.

## Notes written by AI

The AI keys page takes keys for NVIDIA, Google Gemini, Groq, OpenRouter, OpenAI, Claude, Mistral, DeepSeek,
xAI, and any other service that understands the same requests as OpenAI. Paste one key, several, or a
whole `.env` text.

- **Testing.** Each key is tested. The app picks promising models of the service, gives each a short
  lecture with traps in it, and marks the answers. The best one is chosen and the others are kept as
  backups. You can choose any other model, which is tested first. At paid services this costs a little.
- **Backups.** If a key fails or is used up, the next key takes over, then the next model, then the next
  service, then the model on this PC. If nothing works, the app says why, and you keep the notes that it
  picks from the transcript itself.
- **On this PC.** [Ollama](https://ollama.com) runs a model without the internet. The app offers to
  download one of 3.3 GB, and runs it only while it writes. **Only this PC** turns online services off.
- **Checking.** Online models check their notes against the transcript a second time. This can be
  turned off.

Notes can be exam notes with likely questions, meeting minutes, or a summary, in English, Hinglish, Hindi
or the language of the recording. **Rewrite** turns one kind into another. **Ask a question** answers from
the transcript and shows where it was said, and **Ask all notes** answers from everything in the Library.
During a recording, **What did I miss?** sums up the last ten minutes. **AI tools** makes a quiz, a simple
explanation, a cheat sheet, a follow-up email, an article, a translation, or anything you describe. A language model can make mistakes, so check anything that
looks odd against the transcript, which stays at the end of the note.

## Export

**Export** prints a note or saves it as PDF, copies it for Word or email, and makes flashcards (CSV, for
Anki or Excel), subtitles (SRT) or a Markdown copy.

## Editing

Point at any line of a note to edit it, mark it as important or remove it. **Edit** opens the whole
Markdown file, and unsaved text is kept if you leave. **Rename or move** sorts notes into your own folders. **Delete** uses
the Recycle Bin.

A recording never overwrites a note you edited, here or in another program. Its new version is saved
next to yours as `Title (updated).md`.

## Languages

**Auto** runs each stretch of speech through the Hinglish model. If hardly any Hindi words come out,
it uses the English model instead, which makes fewer mistakes in English. Choosing English or
Hinglish by hand takes less processing. When the PC is too busy to keep up, Auto skips the second
look until it has caught up. Other languages need a GGML Whisper model, which you can add
in Settings.

## Notion

Create an integration at <https://www.notion.so/my-integrations>, add it to the page that should
hold your lectures, and paste its secret and the page link under Connect. The secret is kept in
Windows Credential Manager. Each channel becomes a page, with a page per lecture inside.

## Command line

```
lecturenexus file lecture.mp4         Turn an audio or video file into notes
lecturenexus exam <note.md>           Have a language model write a note again
lecturenexus notes <transcript.txt>   Rebuild notes, e.g. after a crash or a settings change
lecturenexus record --seconds 60      Record without the window. Add --window <part of its title>
                                      to choose what the video shows
```

Settings are in `%APPDATA%\LectureNexus\config\config.toml`, which holds only what you changed. Keys
are never in it. A file that cannot be read is kept as `config.damaged.toml`, and the app starts with
its defaults. The log is `%LOCALAPPDATA%\LectureNexus\data\lecturenexus.log`.

## Building

The models are not in this repository. Put them in `models`:

| File | Source |
|---|---|
| `ggml-base.en-q5_1.bin` | <https://huggingface.co/ggerganov/whisper.cpp> |
| `ggml-hinglish-swift-q8_0.bin` | A GGML q8_0 conversion of [Oriserve/Whisper-Hindi2Hinglish-Swift](https://huggingface.co/Oriserve/Whisper-Hindi2Hinglish-Swift) (Apache-2.0), SHA-256 `8550803dc10fa9f0b3db5cb884f8580c61067b062a67ee169d5789bcd0faec90` |

This setup is for the `x86_64-pc-windows-gnu` Rust toolchain, with MinGW-w64 (GCC) and CMake on
PATH. `.cargo/config.toml` holds the build settings and explains each one.

whisper-rs also needs `libclang.dll` in `.tools/libclang`. Run `pip download libclang --no-deps`,
unzip the wheel, and copy the DLL there. Next to it goes `include/stdbool.h`, which defines `bool`
as `_Bool`, `true` as `1` and `false` as `0`.

```
cargo test                                 # add -- --include-ignored to check this PC's audio devices
cargo build --release                      # needs the models folder next to the exe
cargo build --release --features bundled   # one exe with both models inside
```

The exe needs Windows 10 or 11, a CPU with AVX2 (2013 or later) and the Edge WebView2 Runtime, which
Windows 11 includes. For GPU builds, install the Vulkan or CUDA SDK and add `--features vulkan` or
`--features cuda`.

## Code map

| Path | Role |
|---|---|
| `src/app.rs` | Main thread: tray, shortcuts, window messages |
| `src/window.rs`, `src/ui/` | The window and its page |
| `src/audio/` | Producer thread: PC sound and microphone, mixing, silence gate, chunking. Also reads files |
| `src/film/` | Videos: the picture of a screen or window, the encoder, one clock for picture and sound, cutting |
| `src/media.rs` | Which video is playing, and where in it |
| `src/engine.rs` | Consumer thread: Whisper, language switching, autosave |
| `src/session.rs` | One document per video, its live backup, overlap removal |
| `src/nlp/` | Cleaning, cue detection, topics, TextRank, key terms, Markdown |
| `src/library.rs` | The notes folder: listing, editing, moving, and protecting edits |
| `src/import.rs` | Notes from files, beside a running recording |
| `src/study.rs` | What language models are asked, and the notes made from their answers |
| `src/connect/writer.rs` | The order in which language models are asked |
| `src/connect/service.rs`, `keys.rs` | Online services, their models and keys |
| `src/connect/ollama.rs` | The model on this PC |
| `src/connect/` | Also folder copy, Notion, Credential Manager |

The Anek Latin font in `src/ui` is under the SIL Open Font License (`src/ui/OFL.txt`).
`src/ui/WebView2Loader.dll` is Microsoft's, from the WebView2 SDK.
