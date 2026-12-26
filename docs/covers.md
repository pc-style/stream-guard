---
title: What it covers
description: The private text PII Guard finds, and what can still show.
---

**PII Guard is a beta.** It lowers the risk of showing something private, but it can't promise to catch everything. Check the apps you use before you go live.

| Kind | Examples |
| --- | --- |
| Email addresses | `ola@example.com` |
| Phone numbers | `+48 601 234 567` |
| Payment cards | `4242 4242 4242 4242` |
| Bank accounts (IBAN) | `DE89 3704 0044 0532 0130 00` |
| PESEL numbers | The Polish national ID |
| IP addresses | `203.0.113.42` |
| API keys, access tokens and private keys | From GitHub, AWS, Stripe, OpenAI and others |
| Passwords | Text next to a word such as "password" |
| [Your own phrases](app.md#choose-what-to-hide) | Your name, street, a client |

When PII Guard can't check something, it covers it. A window whose text can't be read is covered, and so is the whole picture when a check takes too long. Parts of that window can stay visible where they look the same as in a picture that was checked shortly before or after.

## What it can miss

These can still show in the picture that viewers get:

- Text inside photos and videos, and inside small drawings that a web page makes itself.
- Names, street addresses, and passwords or codes with nothing next to them that says what they are. Add the ones that matter as phrases.
- The beginning of something you type slowly, until there is enough of it to recognise. In a test with 0.2 seconds per key, four letters of an email address showed for 0.7 seconds.
- A secret that a code editor colours in several pieces, until you have typed all of it.
- Some digits of a number while a long list of similar numbers scrolls, because places that can't be checked are filled in with text that looks like them. On a busy Mac, the first eight digits of a card number that was pasted below similar ones also showed for less than a tenth of a second, in 2 of 8 tests.
- Text that flashes up for less than about a fifth of a second. In a test on Linux with 355 flashes of a tenth of a second, two secrets showed. While an app is slow to answer, that can be up to a second.
- Text in an app that takes more than half a second to report that it moved.
- With the shortest delay of one second, parts of a secret while a page scrolls fast. In a test, two letters showed for one frame in 180 scrolls. With two seconds, none did.
- Text that a web page in Chrome, Edge or a similar browser swaps in without an animation, such as the next slide of a simple carousel.
- On Linux, text that such a page moves and then removes again before its place was checked.
- On a Mac, text that such a page slides out from behind another window, until it is checked again. That takes a few seconds, or longer when many secrets are behind that window or the page answers slowly. In 216 tries, with 42 addresses there, it was always covered.
- On a Mac, text that ignores the mouse and that such a page slides out from behind another window of the same browser.
- A single text behind a bar at the top of such a page, when it starts to ignore the mouse there and then slides out, or when it slides under something else that you can look through, higher or lower than that bar. Also when it already ignores the mouse, and the page moves it and jumps before PII Guard reads it again. That is usually within a quarter of a second, and can be over half a second while the page is slow to read.
- On Windows, any text that such a page slides to another place. The cover can stay behind.
- On Windows, previews of files in File Explorer, and what an overlay shows that lies over most of the screen and lets clicks through.
- In Firefox on Linux, text in a code editor or terminal that is part of a web page.

## When only the text is covered

[Cover only the text](app.md#choose-what-to-hide) tries to keep nearby content visible. Leave it off if hiding private text matters more. When PII Guard loses track of a line, the window can stand still for up to three seconds.

We tested scrolling, typing and dragging at one- and two-second delays. A flag means the test found a possible match for at least one character, even for one frame. These are separate runs during development, not estimates of the odds on your stream.

| | Cover the text | Cover only the text |
| --- | --- | --- |
| Mac: runs flagged | 3 of 204 | 5 of 204 |
| Linux: runs flagged | 1 of 170 | 1 of 68 |
| Mac: part of the screen covered in a smooth scroll | 10% | 4% |
| Linux: part of the screen covered in a smooth scroll | 9% | 9% |

An earlier Linux build flagged 17 of 204 runs with the option on. It exposed parts of a card number during a window drag. Linux now keeps wider covers when window bounds or visible lines change between readings. The one flag in the retest was an ordinary line of text during a fast scroll. We saw no readable private text in that frame. That doesn’t rule out other leaks.

This choice hasn't been tested on Windows. Text that a web page draws as a small picture isn't in these numbers. On a Mac, it showed every time with either choice.

It doesn't change what you say or what your camera sees.

The Windows version has only been through automated tests so far, not through real streams. Check every app you want to show before you rely on it.
