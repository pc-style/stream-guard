---
title: The app
description: What each part of the PII Guard window does.
---

![PII Guard with a list of open apps, and one of them with its private text covered](images/app.png)

The small picture at the top left is what **Record** saves. The [PII Guard source in OBS](obs.md) makes its own picture with the same settings, except for the delay. **Open apps** lists the apps on the display you share, with what is covered in each.

## Cover everything

**Cover everything** turns the whole picture in the app and in its recording grey. It stays grey until you choose **Show again**. Use it before you open something you're not sure about.

**It does nothing in OBS.** While you stream, switch to a scene without your screen first. To go back:

1. Close what was private. Then type a harmless word in the same place, and a different one each time you do this.
2. Turn on **Studio Mode** in OBS and choose the scene with your screen.
3. Wait until its preview shows that word, and nothing private anywhere. The preview is late too, so before you see the word, what was private can still be on its way.
4. Go live with that scene.

## Record

**Record** saves the covered picture as an MP4 video, without sound. When you stop, **Open folder** takes you to it.

## Delay

Viewers get your screen this much later. PII Guard needs the time to look for private text before anyone sees the picture.

| Delay | When to use it |
| --- | --- |
| 1 second | Only if you must react fast. More can show while a page scrolls quickly. |
| 2 seconds | Normal |
| 3 to 10 seconds | When the picture turns grey now and then, or you type private text slowly |

## Choose what to hide

![The list of what to hide, and the field for own phrases](images/what-to-hide.png)

**What to hide** lists the kinds of text PII Guard looks for. Switch off what you don't mind showing.

Under **Own phrases**, add anything else that must not show, such as your name, street or a client. Capital letters and accents don't matter, and a phrase is also found inside longer words. The list shows at most the first letter of a phrase, until you click the eye next to it.

**When private text appears** has three choices:

| Choice | What viewers see |
| --- | --- |
| Cover the text | The normal one. While something moves, the area around private text can be covered too, until PII Guard knows where the text is. |
| Cover only the text | Tries to keep nearby text visible. On Linux, covers can widen during window drags and when lines enter or leave the screen. **Private text can show while something moves.** See [how often that happened in tests](covers.md#when-only-the-text-is-covered). |
| Cover the whole picture | Everything is hidden as soon as something private shows, until you show the picture again. |

**Match background** is experimental and off by default. With either text option, it fills private text with the surrounding color on plain backgrounds. If the colors disagree, it uses the usual pattern. Covers round up to 64-pixel steps, so they can hide nearby text too. Spacing and the cursor can still hint at how long a secret is.

The app, the [OBS source](obs.md) and the [command line](command-line.md) share what to hide. The OBS source has a **Delay** of its own in its properties.
