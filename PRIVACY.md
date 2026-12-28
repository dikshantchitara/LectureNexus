# Privacy

This describes what LectureNexus 0.6 does. There is no account, no advertising and no tracking, and the
makers of the app receive nothing from it.

## What stays on your PC

- Sound, video, transcripts, notes, marks and quiz results are files in your notes folder.
- Speech recognition and telling voices apart run on your processor. Voice patterns are only in memory during
  a recording and are not saved.
- Settings and the log are in `%APPDATA%\LectureNexus` and `%LOCALAPPDATA%\LectureNexus`.
- API keys and the Notion secret are in Windows Credential Manager.

## What the app can send

| When | To whom | What |
|---|---|---|
| You added a key for an online AI service | That service | The text of recordings and documents, and your questions. By default this happens by itself for each new recording. A short made-up lecture is sent to test models |
| You connected Notion | Notion | The notes |
| You look for a new version, or ticked "Look once a day" (off at first) | GitHub, or the address you set | A request without any data about you or your notes. As with any request, the server sees your internet address |
| You let the app download a local model | Ollama | The name of the model |

Sound and video are never sent. What a service does with the text is up to that service, and some free ones may
use it to improve their models, so read its terms first. **Only this PC** on the AI keys page turns
online AI services off. A notes folder inside OneDrive, Google Drive or Dropbox is copied by that program.

## Other people

A recording can contain the voices, words and pictures of others. In many places you need their consent.

## Removing everything

Delete notes in the Library or in Explorer. Uninstalling asks whether settings, keys and the log should go too.
Notes stay until you delete them.
