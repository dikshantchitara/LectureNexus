# LectureNexus

A Windows app that records lectures, meetings and videos. It writes them down with Whisper on your own PC, on its graphics card if
it can, turns them into notes, and keeps a video of the screen if you want one. It understands English, Hinglish, and speech that switches
between the two. A language model can write the notes, online with your own keys or on this PC. Without
one, the app picks the important lines itself.

Sound and video never leave your PC. The text only does if you add a key for an online service or connect Notion.
[PRIVACY.md](PRIVACY.md) lists every connection the app can make.

## Download

Get `LectureNexus-Setup.exe` from the [releases](https://github.com/dikshantchitara/LectureNexus/releases). It is
free and needs Windows 10 or 11. The file is not signed yet, so Windows may warn about an unknown publisher:
choose **More info**, then **Run anyway**. [CHANGELOG.md](CHANGELOG.md) says what is new.

## Use

1. Open `LectureNexus.exe`.
2. Say what it is: a lecture, a meeting, or a talk or video.
3. Say what to keep: notes, notes and video, or only video.
4. Play it, or join the call, and press **Start recording**. Press **Finish** at the end.

**Make notes from a file** does the same for recordings you already have: MP3, M4A, WAV, MP4 and
whatever else Windows can play. It also reads PDF, Word, PowerPoint and text files.

Closing the window keeps the app in the system tray, recording included. Quit from the tray icon.

| Screen | What it does |
|---|---|
| Record | Live transcript, with important lines underlined, definitions bracketed and complexities circled |
| Library | All notes and videos in a folder tree, with search, a player, a reader and an editor |
| Revise | Cards from your notes and quizzes. What you know comes back after 1, 3, 7 and more days |
| AI keys | Which language model writes the notes, your keys, and how the notes are written |
| Connect | The notes folder, a copy to Obsidian or any other folder, and Notion |
| Settings | Video quality, saving, room noise, processor use, notifications and shortcuts. Speech models and cue phrases are under Advanced |
| Log | What the app is doing |

| Shortcut | Action |
|---|---|
| `Ctrl+Alt+R` | Start or resume |
| `Ctrl+Alt+P` | Pause |
| `Ctrl+Alt+M` | Mark this moment, to find it again in the note |
| `Ctrl+Alt+S` | Save now. While paused, finish the recording |
| `Ctrl+Alt+O` | Open the window |

If another program already uses a shortcut, the app adds Shift to it by itself and shows that under
Settings, where you can also choose your own. These work everywhere in Windows, also when the window is
closed. Inside the window, `Ctrl+K` jumps to anything, `Ctrl+F` finds on the page, `F11` leaves only the
text, and `F1` lists all keys.

The bell keeps what happened: recordings, finished notes and problems, and how far the AI is. Windows shows a
silent notification when the app or a recording starts or stops, and when something is ready while you
are not looking at the window. It can be turned off under Settings.

Once a day the app reminds you of cards that you learned and that are due again. This can be turned off too.

## Installing, updating, removing

`LectureNexus-Setup.exe` installs to `%LOCALAPPDATA%\Programs\LectureNexus` for this Windows user, without
administrator rights, and adds the app to the start menu, the desktop and the installed apps of Windows. An older
copy is updated, and running the same setup again offers to repair or uninstall the app. Remove it under **Settings > Apps > Installed apps**: your notes stay, and settings and keys only
go if you tick them.

`LectureNexus.exe` is the app without the setup and runs from any folder. **Settings > This app > Install** in it
does the same as the setup.

**Look for a new version** asks the address in `update_address`, by default the releases of this repository.
It works once a release is public. A release needs a tag such as `v0.6.1` and the bundled exe under the name
`LectureNexus.exe`. The app uses a download only if its size and SHA-256 are those that GitHub lists.

## Reading

- **Marks.** Select words to colour them, write a note beside them, have them explained or read aloud. **My
  marks** lists them all. They are kept beside the transcript as `.ai.json` and move along with the note.
- **Reading aloud** uses the voices that are installed in Windows. Nothing goes online.
- **The page** can be green, black or white, with a choice of size, width, spacing and letters.
- **Going on.** A note opens where you left off, and the Library lists what you have not finished.

## PDF, Word and PowerPoint

A document becomes a note with key terms and important lines, and everything that works for recordings: AI
notes, quizzes, cards, marks and questions. Each line names its page, and a click opens that page. A PDF is
shown as it looks, beside its text. Scanned pages are read with the text recognition of Windows, in the
languages that are installed there. The original is copied next to the note.

Files with a password and the old `.doc` and `.ppt` cannot be read. Formulas, tables and Hindi in a PDF often
come out damaged in the text, so compare them with the page.

## How notes are filed

Windows tells the app which video is playing, so each video gets its own file:

```
Documents\CrashNotes\
  Channel name\
    Video title.md
    Video title.mp4          the recorded video, if you keep one
  Meetings\
  Imported files\            made from a recording
  Documents\                 made from a PDF, Word or PowerPoint file
  Other lectures\            no video title was available
  transcripts\               raw text, written live, for recovery after a crash
```

- With **Start and finish by itself when a video plays** ticked, recording needs no clicks. It finishes
  45 seconds after playback stops.
- A new video starts a new note by itself. Watching the rest of a video later continues its note.
- Times are positions in the video where the player reports them, and recording time otherwise.

## Meetings

Choosing **Meeting** adds your microphone to the sound of the PC, because a call does not play your own
voice back to you. Your own lines are marked **Me**, by which of the two is louder. Headphones make that more
reliable. The others are told apart by their voices, on this PC, as **Speaker 1**, **Speaker 2** and so on.
**Name the speakers** in the note gives them their names everywhere in it. The voices themselves are not kept.
A second of speech is often too short to tell who it was, similar voices or a bad line can be mixed up, and
people who talk at the same time share a line. The whole call is one note, filed under Meetings, with decisions, action items to
tick off, the discussion, and open questions.

Tell everyone that you record. In many places the law asks for their consent.

## Video

**Choose** picks the whole screen, a window or a tab of Chrome, Edge or Brave. A minimised window opens
when it is chosen, and a tab comes to the front of its window. The video shows that whole window, with
whichever tab is in front.
The video has the sound of the PC, and your microphone if **Listen to** includes it. The microphone can
be turned off and on during the recording. When the window is closed, the recording ends by itself.

The Library has a shelf for documents and one for videos, and its first page lists the newest and answers
questions. An open recording has its notes, video, transcript, AI documents and questions on pages of
their own, and the video has its times beside it. Click a time to play from there, and turn on subtitles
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

**By itself.** Every recording gets AI notes in the background, once, and from them a cheat sheet, a simple
explanation and a quiz, or a follow-up email for a meeting. Older recordings are caught up on when the app
starts. The work waits while something is recorded, and skips notes you edited and recordings with fewer
than 40 words. **Write again** makes any of them anew. If a service is chosen, the text of these recordings
goes there. A box on the AI keys page turns all of this off.

Notes can be exam notes with likely questions, meeting minutes, or a summary, in English, Hinglish, Hindi
or the language of the recording. **Write again in another way**, under **More**, turns one kind into another. **Ask** answers from
the transcript and shows where it was said, and the first page of the Library answers from all notes.
During a recording, **What did I miss?** sums up the last ten minutes. **AI documents** also writes an
article, a translation, or anything you describe. A language model can make mistakes, so check anything that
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
lecturenexus file lecture.mp4         Turn a recording, PDF, Word or PowerPoint file into notes
lecturenexus exam <note.md>           Have a language model write a note again
lecturenexus notes <transcript.txt>   Rebuild notes, e.g. after a crash or a settings change
lecturenexus record --seconds 60      Record without the window. Add --window <part of its title>
                                      to choose what the video shows
lecturenexus install                  Install for this Windows user
lecturenexus uninstall                Remove it again
lecturenexus --tray                   Start near the clock, without the window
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
| `campplus.onnx` | `3dspeaker_speech_campplus_sv_zh_en_16k-common_advanced.onnx` from the [speaker models of sherpa-onnx](https://github.com/k2-fsa/sherpa-onnx/releases/tag/speaker-recongition-models) (Apache-2.0) |

This setup is for the `x86_64-pc-windows-gnu` Rust toolchain, with MinGW-w64 (GCC) and CMake on
PATH. `.cargo/config.toml` holds the build settings and explains each one.

whisper-rs also needs `libclang.dll` in `.tools/libclang`. Run `pip download libclang --no-deps`,
unzip the wheel, and copy the DLL there. Next to it goes `include/stdbool.h`, which defines `bool`
as `_Bool`, `true` as `1` and `false` as `0`.

```
cargo test                                 # add -- --include-ignored to check this PC's audio devices
cargo build --release                      # needs the models folder next to the exe
cargo build --release --features bundled   # one exe with all models inside
```

The exe needs Windows 10 or 11, a CPU with AVX2 (2013 or later) and the Edge WebView2 Runtime, which
Windows 11 includes.

The released exe also has `--features vulkan`, for speech recognition on a graphics card. It still
starts on PCs without Vulkan (`src/graphics.rs`), and goes on with the processor when a driver fails
(`src/guard.cpp`). Building it needs `VULKAN_SDK` to name a folder with `Include/vulkan`,
`Lib/libvulkan-1.dll.a` and `Bin/glslc.exe`, and that `Bin` on PATH. The MSYS2 packages
`vulkan-headers`, `vulkan-loader` and `shaderc` have them. Use shaderc 2025.4: from 2026 on it rejects
some shaders of whisper.cpp, and the exe does not link. `--features cuda` needs the CUDA SDK.

The setup is built by GitHub: after a change in `installer`, or when **Join release files** has published an exe,
`.github/workflows/installer.yml` wraps the exe of the release, installs, updates and removes it on a clean
Windows, and adds `LectureNexus-Setup.exe` to the release.

## Code map

| Path | Role |
|---|---|
| `src/app.rs` | Main thread: tray, shortcuts, window messages |
| `src/window.rs`, `src/ui/` | The window and its page |
| `src/audio/` | Producer thread: PC sound and microphone, mixing, silence gate, chunking. Also reads files |
| `src/audio/voices.rs` | Who is speaking |
| `src/documents.rs` | The text and page pictures of PDF, Word and PowerPoint files |
| `installer/` | The setup and the uninstaller (NSIS), and their test |
| `src/install.rs`, `src/update.rs` | Installing without the setup, removing, and new versions |
| `src/film/` | Videos: the picture of a screen or window, the encoder, one clock for picture and sound, cutting |
| `src/media.rs` | Which video is playing, and where in it |
| `src/engine.rs` | Consumer thread: Whisper, language switching, autosave |
| `src/graphics.rs`, `src/guard.cpp` | Speech recognition on a graphics card, without needing one |
| `src/session.rs` | One document per video, its live backup, overlap removal |
| `src/nlp/` | Cleaning, cue detection, topics, TextRank, key terms, Markdown |
| `src/notices.rs` | The list behind the bell, and the notifications of Windows |
| `src/library.rs` | The notes folder: listing, editing, moving, and protecting edits |
| `src/import.rs` | Notes from files, beside a running recording |
| `src/study.rs` | What language models are asked, and the notes made from their answers |
| `src/connect/writer.rs` | The order in which language models are asked |
| `src/connect/service.rs`, `keys.rs` | Online services, their models and keys |
| `src/connect/ollama.rs` | The model on this PC |
| `src/connect/` | Also folder copy, Notion, Credential Manager |

Made by Dikshant Chitara (DC27). Copyright © 2026.

LectureNexus is free and open source under the [MIT licence](LICENSE). [TERMS.md](TERMS.md) has notes for users. [THIRD-PARTY.md](THIRD-PARTY.md) lists the parts made by others.

The Anek Latin font in `src/ui` is under the SIL Open Font License (`src/ui/OFL.txt`).
`src/ui/WebView2Loader.dll` is Microsoft's, from the WebView2 SDK.
