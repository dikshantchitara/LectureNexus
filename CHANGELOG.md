# Changes

## New setup for 0.7.0, 2027-01-01

- `LectureNexus-Setup.exe` is a real setup with its own uninstaller. Run it again to repair, update or uninstall. Removing the app can also remove settings and keys, if you tick that. The app itself is the same.

## 0.7.0, 2026-12-30

Lectures play smoothly while they are recorded and written down.

- Speech recognition runs on the graphics card, if the PC has one beside the processor's own. If the card or its driver fails, the processor takes over without losing words.
- With "Auto", most speech is transcribed once instead of twice. The second model only listens when the first is not sure.
- Videos are encoded by the strongest graphics card, not by the one that shows the lecture. On battery they stay with that one.
- What is on the screen goes before the recorder, when both need the same card.
- The voice line and the waiting animations need far less of the graphics, and even less while another window is used.
- The preview of the recorded window is only drawn while somebody looks at LectureNexus. Each one made a video in that window stutter.
- The model on this PC does not write notes while the next lecture is being recorded.
- Less work each second: the size of the video, the loudness and the player are asked for less often.

## 0.6.3, 2026-12-28

- The exe, the list of installed apps and the settings name the author, Dikshant Chitara (DC27), with a copyright notice.
- No empty strip in the settings above "Look once a day".

## 0.6.2, 2026-12-28

- A short recording is no longer called a failure. The app says that it is too short for AI notes.
- Marks and quizzes of a note are never replaced by nothing when their file cannot be read for a moment.
- Word files with text boxes are not read twice, and PowerPoint files with missing slide numbers are read to the end.
- Text files from older programs keep their accents and quotation marks.
- A PDF with a scanned page is read even if Windows has no text recognition for the languages of the PC.
- "Start with Windows" follows the app when it is installed.
- Looking for updates once a day tries again later if there was no internet, and says so in plain words.

## 0.6.1, 2026-12-28

- Looking for a new version works. In 0.6.0 it could not connect to GitHub.

## 0.6.0, 2026-12-28

- Meetings tell speakers apart by their voices, and speakers can be given names.
- PDF, Word, PowerPoint and text files become notes with page numbers. Scanned pages are read too.
- Reminders once a day when flashcards are due.
- Installing and removing for the current Windows user, starting with Windows, and updates from GitHub releases.
- The app is open source under the MIT licence.

## 0.5.0, 2026-12-28

- A notification panel, Windows notifications, and visible progress on the button that was pressed.
- Marks, comments, reading aloud, page looks and more search in the reader.
- Shortcuts work from the tray, and avoid keys that other programs use.

## 0.4.0, 2026-12-28

- AI notes and study documents are written in the background, once for each recording.
- A new library, with documents and videos on separate shelves, and a reader with pages.
- Windows and browser tabs can be chosen for a video, minimised ones included.

## 0.3.0, 2026-12-28

- Video of the screen or a window with its sound, clips and subtitles.
- AI tools: questions, quizzes, translations and other documents.
