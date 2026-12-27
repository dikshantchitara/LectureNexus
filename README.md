# LectureNexus

A Windows app that listens to whatever your PC is playing, writes it down with Whisper on your own
processor, and turns it into Markdown crash notes. It understands English, Hinglish, and lectures
that switch between the two. The plain notes use no LLM, exam notes do and are optional.

Nothing leaves your PC unless you connect Notion or NVIDIA yourself.

## Use

1. Open `LectureNexus.exe`.
2. Play your lecture in any browser or player.
3. Press **Start recording**. Press **Finish** at the end.

Closing the window keeps the app in the system tray, recording included. Quit from the tray icon.

| Screen | What it does |
|---|---|
| Record | Live transcript, with important lines underlined, definitions bracketed and complexities circled |
| Notes | All notes in a folder tree, with search, a reader and an editor |
| Connect | The notes folder, a copy to Obsidian or any other folder, and Notion |
| Settings | Everything else: summary length, autosave, shortcuts, languages, cue phrases |
| Log | What the app is doing |

| Shortcut | Action |
|---|---|
| `Ctrl+Alt+R` | Start or resume |
| `Ctrl+Alt+P` | Pause |
| `Ctrl+Alt+S` | Save now. While paused, finish the lecture |

If another program already uses a shortcut, Settings says so and lets you choose another.

## How notes are filed

Windows tells the app which video is playing, so each video gets its own file:

```
Documents\CrashNotes\
  Channel name\
    Video title.md
  Other lectures\            no video title was available
  transcripts\               raw text, written live, for recovery after a crash
```

- With **Start and finish by itself when a video plays** ticked, recording needs no clicks. It finishes
  45 seconds after playback stops.
- A new video starts a new note by itself. Watching the rest of a video later continues its note.
- Times are positions in the video where the player reports them, and recording time otherwise.

## Exam notes

**Write exam notes** turns a note into a short revision sheet: the facts to remember, topics in short
points, definitions, and likely questions whose answers open when you select them. **Exam notes for
all** does it for every note that does not have them yet, and **Print or save as PDF** makes a copy
for paper. The full transcript stays at the end of the note.

This needs a language model, set up under **Connect**. They are tried in this order:

1. **NVIDIA**, with your own free keys from build.nvidia.com. The transcript is sent to NVIDIA. Several
   keys share the load, and several models stand in for each other.
2. **This PC**, through [Ollama](https://ollama.com). Nothing leaves the PC. The app offers to download
   a model of 3.3 GB, and runs it only while it writes.

Without either, or if both fail, you keep the notes that the app picks from the transcript itself.
New lectures get exam notes by themselves when they finish, unless you quit the app right away.
A language model can make mistakes, so check anything that looks odd against the transcript.

## Editing

Point at any line of a note to edit it, mark it as important or remove it. **Edit** opens the whole
Markdown file, and unsaved text is kept if you leave. **Rewrite** makes the notes again from the
transcript, shorter or longer. **Rename or move** sorts notes into your own folders. **Delete** uses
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
lecturenexus wav lecture.wav          Turn a WAV file into notes
lecturenexus notes <transcript.txt>   Rebuild notes, e.g. after a crash or a settings change
lecturenexus record --seconds 60      Record without the window
```

Settings are in `%APPDATA%\LectureNexus\config\config.toml`, which holds only what you changed. The
log is `%LOCALAPPDATA%\LectureNexus\data\lecturenexus.log`.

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
cargo test --release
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
| `src/audio/` | Producer thread: WASAPI loopback, resampling, silence gate, chunking |
| `src/media.rs` | Which video is playing, and where in it |
| `src/engine.rs` | Consumer thread: Whisper, language switching, autosave |
| `src/session.rs` | One document per video, its live backup, overlap removal |
| `src/nlp/` | Cleaning, cue detection, topics, TextRank, key terms, Markdown |
| `src/library.rs` | The notes folder: listing, editing, moving, and protecting edits |
| `src/connect/` | Folder copy, Notion, Credential Manager |

The Anek Latin font in `src/ui` is under the SIL Open Font License (`src/ui/OFL.txt`).
`src/ui/WebView2Loader.dll` is Microsoft's, from the WebView2 SDK.
