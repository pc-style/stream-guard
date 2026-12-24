---
title: Get started
description: Install PII Guard, check it with a made-up address, and show viewers the covered picture.
---

PII Guard makes a second copy of your screen that is 2 seconds late, with private text covered. Viewers get that copy, and not the screen itself. It runs on your computer and sends nothing anywhere.

## Install

macOS 13 or newer, and Linux (x64, with an X11 session):

```sh
curl -fsSL https://install.pcstyle.dev/stream-guard.sh | bash
```

Windows (x64), in PowerShell:

```powershell
irm https://raw.githubusercontent.com/pc-style/stream-guard/main/install.ps1 | iex
```

The same command updates an older version. It adds the OBS plugin when it finds OBS.

If Terminal on a Mac says "Possible malware, Paste blocked", that is its warning about any command copied from a website. Read [the script](https://github.com/pc-style/stream-guard/blob/main/install.sh) first if you want to be sure, then choose **Paste Anyway**.

### If you download it with a browser

PII Guard isn't signed by Apple or Microsoft, so your system warns you about the [downloaded files](https://github.com/pc-style/stream-guard/releases/latest):

- **macOS 15 and newer:** choose **Done**, then go to **System Settings > Privacy & Security**, scroll down and choose **Open Anyway**.
- **macOS 13 and 14:** Control-click the app, choose **Open**, then **Open** again.
- **Windows:** choose **More info**, then **Run anyway**. While Smart App Control is on, Windows blocks PII Guard however you install it.

## Give it two permissions on a Mac

**Accessibility** lets PII Guard find private text, and **Screen Recording** lets it make the covered picture. The app asks for both when you open it.

Is a switch on, but the app still asks? Then it may belong to an older version. Select PII Guard in that list, remove it with the minus button, and allow it again. From macOS 15 on, macOS also asks you to confirm screen recording about once a month.

## Check that it works

1. Open PII Guard and press **Start**.
2. Type `test@example.com` in an app you want to show.
3. Look at that app in PII Guard. A grey block covers the address.

Do this with every app you plan to show. Some don't share their text, and PII Guard covers [their whole window](apps.md).

## Show it to your viewers

- **On a stream:** add the [PII Guard source to OBS](obs.md).
- **In a call:** do the same, press **Start Virtual Camera** in OBS, and choose that camera in the call.
- **In a video:** press **Record** in the app.

**Don't share your real screen as well.** Whatever shows the screen itself goes out uncovered.
