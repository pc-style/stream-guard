---
title: The command line
description: Check your computer, protect a display without a window, and manage your phrases.
sidebar:
  label: Command line
---

The installer adds the `pii-guard` command. It uses the same settings as the app. Add `--help` to any command for all of its options.

| Command | What it does |
| --- | --- |
| `pii-guard doctor` | Checks permissions, displays, and whether the text of each open app on the main display can be read |
| `pii-guard run --record video.mp4` | Protects a display without a window, and records the result until you press Ctrl+C |
| `pii-guard phrases add` | Adds your own word or phrase to hide |
| `pii-guard phrases list` | Shows your phrases |
| `pii-guard phrases remove` | Stops hiding a phrase |
| `pii-guard check --stdin` | Looks for private text in what you pipe in |

## Report a problem

Run `pii-guard doctor` and paste the whole report into [a new issue](https://github.com/pc-style/stream-guard/issues). It names your apps, but never window titles or text from your screen.

## Check a file

```sh
pii-guard check --stdin < notes.txt
```

The answer says what kind of private text is where, never the text itself. The command ends with 0 when nothing was found, 1 when something was, and 2 when the check failed. Add `--json` to use it in a script.

What you type as part of a command stays in your shell's history, so pipe real secrets in.
