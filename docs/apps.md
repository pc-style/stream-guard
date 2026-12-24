---
title: Your apps
description: Which apps PII Guard can read, and what to do when a window stays grey.
---

PII Guard asks each app for the text in its windows, the same way screen readers do. When an app doesn't answer, PII Guard covers its window. Only parts that look the same as in a picture that was checked shortly before or after can stay visible.

To check the apps you have open, look at **Open apps** in PII Guard. To check only those on your main display, you can also run:

```sh
pii-guard doctor
```

## What to expect

| Apps | What viewers see |
| --- | --- |
| Chrome, Edge and similar browsers, Firefox, Safari | The page, with private text covered |
| Apps built like a browser, such as Slack, Discord and Notion | Usually the same. On Linux they need [one option](#one-window-is-always-grey). |
| VS Code, Cursor and other editors made from VS Code | A grey window. They hide the lines of your file from other programs. |
| Web pages with the editor or terminal of VS Code in them | A grey window. **In Firefox on Linux, their text can show.** |
| Zed, Sublime Text, Alacritty, WezTerm and most games | A grey window. They don't share any text. |
| Photos, videos and drawings | The picture as it is. **Text inside of it isn't covered.** |

Apps change with every update. So check yours before you go live, also when it worked last time.

## One window is always grey

Open PII Guard, choose the app under **Open apps**, and read what is below its picture.

- **Its text can't be read.** On Linux, close the app and start it with `--force-renderer-accessibility`, for example `google-chrome --force-renderer-accessibility`. On a Mac or Windows, look in its settings for accessibility or screen reader support.
- **It's still preparing its text.** Wait a few seconds after the app or a page opened.
- **It takes too long to answer.** Close tabs and documents you don't need in it.
- **It didn't answer properly.** Restart the app.

## Everything turns grey now and then

Your computer needs more time to check the screen. Set a longer **Delay**, and change your sound and camera to match.
