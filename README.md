# PII Guard

PII Guard covers the private parts of your screen while you stream or share it. Viewers get a copy that is 2 seconds late, with emails, card numbers, keys, passwords and your own phrases covered. It runs on your computer and sends nothing anywhere.

Use the app on its own, or add PII Guard as a source in OBS.

**[Try the demo](https://stream-guard.pcstyle.dev)** · **[Docs](https://stream-guard.pcstyle.dev/docs)** · **[OBS guide](docs/obs.md)** · **[Downloads](https://github.com/pc-style/stream-guard/releases/latest)**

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

When it can't check something, it covers it. A window whose text can't be read is covered, and so is the whole picture when a check takes too long. Parts of that window can stay visible where they look the same as in a picture that was checked shortly before or after. While you scroll fast, viewers may see its last picture for up to three seconds. [How PII Guard works](docs/architecture.md) has the details.

## What it can miss

Text inside photos and videos can still show, and so can names and street addresses that you didn't add as phrases, the first letters of something you type slowly, and some text that a web page moves in unusual ways. [The whole list](docs/covers.md#what-it-can-miss) is in the docs.

It doesn't change what you say or what your camera sees.

The Windows version has only been through automated tests so far, not through real streams. Check every app you want to show before you rely on it.

## The command line

| Command | What it does |
| --- | --- |
| `pii-guard doctor` | Checks permissions, displays, and whether the text of each open app on the main display can be read |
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

The website is in `site/`, and [Blume](https://useblume.dev) makes its docs from `docs/`. `npm run build` in `site/` puts both together, and `npm run deploy` publishes them to Cloudflare.

## License

[MIT](LICENSE). The website and videos also use other people's work, listed in the [credits](https://stream-guard.pcstyle.dev/credits). Versions before 2.0 were a Swift app for macOS only, and are in the Git history.
