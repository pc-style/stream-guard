# PII Guard

PII Guard covers the private parts of your screen while you stream or share it. Viewers get a copy that is 2 seconds late, with emails, card numbers, keys, passwords and your own phrases covered. It runs on your computer and sends nothing anywhere.

Use the app on its own, or add PII Guard as a source in OBS.

**[Try the demo](https://stream-guard.pcstyle.dev)** · **[OBS guide](docs/obs.md)** · **[Downloads](https://github.com/pc-style/stream-guard/releases/latest)**

> [!IMPORTANT]
> PII Guard is a beta. It lowers the risk of showing something private, but it can't promise to catch everything. Read [what it can miss](#what-it-can-miss), and check the apps you use before you go live.

## Install

macOS 13 or newer, and Linux (x64, X11):

```sh
curl -fsSL https://install.pcstyle.dev/stream-guard.sh | bash
```

Windows (x64), in PowerShell:

```powershell
irm https://raw.githubusercontent.com/pc-style/stream-guard/main/install.ps1 | iex
```

The installer checks the download, keeps your old version until the new one is in place, and adds the OBS plugin if you have OBS. PII Guard isn't signed by Apple or Microsoft. If you download the files with a browser instead, the [release notes](https://github.com/pc-style/stream-guard/releases/latest) explain the warnings you will see.

On a Mac, PII Guard needs two permissions: Accessibility, to find private text, and Screen Recording, to make the covered picture.

To see how well it works with the apps you have open, run `pii-guard doctor`.

## How it works

Apps describe the text in their windows to screen readers. PII Guard reads the same description, looks for private text in it, and asks the app where that text is on screen. The delay gives it time to do this for each picture before anyone sees that picture.

When it can't check something, it covers it. A window whose text can't be read is covered, and so is the whole picture when a check takes too long. What viewers saw in that window before can stay visible where it still looks the same. While you scroll fast, they may see its last picture for up to three seconds. [How PII Guard works](docs/architecture.md) has the details.

## What it can miss

These can still show in the picture that viewers get:

- Text inside photos and videos, and inside small drawings that a web page makes itself.
- Names, street addresses, and passwords or codes with nothing next to them that says what they are. Add the ones that matter as phrases.
- The beginning of something you type slowly, until there is enough of it to recognise. In a test with 0.2 seconds per key, four letters of an email address showed for 0.7 seconds.
- A secret that a code editor colours in several pieces, until you have typed all of it.
- Some digits of a number while a long list of similar numbers scrolls, because places that can't be checked are filled in with text that looks like them.
- Text that flashes up for less than about a tenth of a second. While an app is slow to answer, that can be up to a second.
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

It doesn't change what you say or what your camera sees.

The Windows version has only been through automated tests so far, not through real streams. Check every app you want to show before you rely on it.

## The command line

| Command | What it does |
| --- | --- |
| `pii-guard doctor` | Checks permissions, displays, and whether the text of each open app can be read |
| `pii-guard run --record video.mp4` | Protects a display without a window, and records the result |
| `pii-guard phrases add` | Adds your own word or phrase to hide |
| `pii-guard check --stdin` | Looks for private text in what you pipe in |

The app, the command line and the OBS source share the same settings.

## Build from source

You need [Rust](https://rustup.rs). On x86-64, install [NASM](https://www.nasm.us) too, or recording will be slow.

```sh
cargo test --workspace
cargo run --release -p pii-guard-app
./scripts/package.sh
```

`scripts/package.sh` puts a package for your system in `dist/`. `crates/leaktest` moves secrets around in a real browser and reports every frame that shows one. [How to run it](docs/architecture.md#the-leak-test)

The website is in `site/`. `npm run build` there puts it together, and `npm run deploy` publishes it to Cloudflare.

## License

[MIT](LICENSE). The website and videos also use other people's work, listed in the [credits](https://stream-guard.pcstyle.dev/credits). Versions before 2.0 were a Swift app for macOS only, and are in the Git history.
