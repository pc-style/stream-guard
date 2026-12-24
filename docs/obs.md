---
title: PII Guard in OBS
description: Add PII Guard to OBS, check that it covers your private text, and match your sound and camera.
sidebar:
  label: OBS
---

This adds a source called **PII Guard** to OBS. It shows your screen a moment late, with private text covered. The PII Guard app doesn't have to be open.

<video controls preload="none" playsinline poster="https://stream-guard.pcstyle.dev/video/obs.jpg" src="https://stream-guard.pcstyle.dev/video/obs.mp4" aria-label="Setting up PII Guard in OBS" style="width:100%;aspect-ratio:16/9"></video>

You need OBS 30.2 or newer on macOS, Windows (x64), or Linux (x64) with an X11 session.

## 1. Install

The [PII Guard installer](https://stream-guard.pcstyle.dev/#install) adds the plugin when it finds OBS on your computer. Run it, then restart OBS.

To install the plugin by hand, quit OBS and copy one item from the [PII Guard download](https://github.com/pc-style/stream-guard/releases/latest) into OBS's plugin folder. If the `plugins` folder doesn't exist, create it.

| System | Copy | Into |
| --- | --- | --- |
| Windows | `pii_guard_obs` | `C:\ProgramData\obs-studio\plugins` |
| macOS | `pii_guard_obs.plugin` | `~/Library/Application Support/obs-studio/plugins` |
| Linux, OBS 33+ | `pii_guard_obs` | `~/.local/share/obs-studio/plugins` |
| Linux, OBS 30.2–32 | `pii_guard_obs` | `~/.config/obs-studio/plugins` |

These folders are hidden. On Windows, paste the path into the address bar of File Explorer. On a Mac, choose **Go > Go to Folder** in Finder and paste it there.

Did you install OBS with Flatpak? Then read [OBS from Flatpak](#obs-from-flatpak) first.

## 2. Add the source

1. Under **Sources**, choose **+ > PII Guard**, then **OK**.
2. Choose the display you want to show.
3. On a Mac, give OBS two permissions, then restart it:
   - **Screen Recording:** in OBS, choose **OBS Studio > Review App Permissions** and request it.
   - **Accessibility:** open **System Settings > Privacy & Security > Accessibility** and turn on OBS. If it isn't in the list, add it with the plus button.
4. **Remove your normal screen capture from every scene**: Display Capture, Screen Capture and Window Capture. PII Guard does not protect those. Anything they show goes out uncovered.

## 3. Check that it works

1. Type `test@example.com` in the app you want to show.
2. Wait a few seconds, then look at the preview in OBS. A grey block covers the address.
3. Record a few seconds and watch the recording.

Repeat this with every app you plan to show. Some apps don't share their text, and PII Guard covers their whole window.

The picture is also grey for the first few seconds each time the source appears, for example after you switch scenes.

## 4. Match your sound and camera

The picture is late by the **Delay** in the source's properties, normally 2000 ms. Your voice and camera are not, so delay them by the same amount:

- **Sound:** choose **Edit > Advanced Audio Properties** and set **Sync Offset** to 2000 ms for your microphone and desktop audio.
- **Camera:** right-click it, choose **Filters**, and add **Video Delay (Async)** with 2000 ms.

## Choose what to hide

The source uses the same settings as the PII Guard app and the `pii-guard` command. To add your own word or phrase, run this and type it in:

```sh
pii-guard phrases add
```

OBS picks up the change within a few seconds. The source's properties show where the settings file is.

## Keep OBS off the display you share

If you have two displays, put OBS on the one you don't share. Otherwise this happens:

| System | What viewers see where OBS is |
| --- | --- |
| macOS | Whatever is behind OBS. Its windows are left out of the picture. |
| Windows | OBS, with its preview repeated inside the preview. To leave OBS out, turn on **Settings > General > Hide OBS windows from screen capture**. Projector windows still show. |
| Linux | OBS, with its preview repeated inside the preview, or a grey block. Minimize OBS to avoid both. |

The repeated preview is the protected picture, so what PII Guard covered stays covered in it. But the preview also shows your other sources, and in Studio Mode a scene that isn't live yet. PII Guard can't find private text inside those pictures.

## If something is wrong

First, right-click the source and choose **Properties**. The line under **Delay** says what is wrong and what to do.

| Problem | What to do |
| --- | --- |
| PII Guard isn't in the list of sources | Check the folder in step 1 and restart OBS. Don't start OBS in Safe Mode, because that turns plugins off. |
| macOS says the plugin was not opened | Go to **System Settings > Privacy & Security**, scroll down, choose **Open Anyway**, and restart OBS. |
| Everything stays grey on a Mac | OBS needs both permissions from step 2. If they are already on, remove OBS from both lists with the minus button, add it again, and restart OBS. |
| Everything turns grey now and then | Your computer needs more time to check the screen. Set a longer **Delay**, and change your sound and camera to match. |
| One window is always grey | That app doesn't share its text. For Chrome on Linux, close it and start it with `google-chrome --force-renderer-accessibility`. |
| Windows says this app may already be capturing the display | Remove Display Capture from all scenes. If several PII Guard sources show the same display, choose the same display entry and the same delay in all of them. |
| Your settings can't be read | Install the newest version of PII Guard. The app may be newer than the plugin. |
| Linux says it doesn't work on Wayland | Log out, choose an X11 or Xorg session on the login screen, and log in again. |

Still stuck? Choose **Help > Log Files > View Current Log** in OBS and look for lines with `[PII Guard]`. They never contain text from your screen.

## OBS from Flatpak

Flatpak keeps OBS away from the text on your screen. Run this once, then restart OBS:

```sh
flatpak override --user --filesystem=xdg-run/at-spi com.obsproject.Studio
```

To install the plugin by hand, copy `pii_guard_obs` into both of these folders. OBS 33 uses the first one, older versions the second:

- `~/.var/app/com.obsproject.Studio/data/obs-studio/plugins`
- `~/.var/app/com.obsproject.Studio/config/obs-studio/plugins`

## Remove it

Quit OBS and delete `pii_guard_obs` or `pii_guard_obs.plugin` from the plugin folder.
