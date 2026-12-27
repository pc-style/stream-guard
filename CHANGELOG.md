# Changelog

Notable changes are documented here.

## 2.0.8

- In **What to hide**, turn on **Match background** to fill private text with the surrounding color. This experimental option is off by default. It rounds cover widths up in 64-pixel steps and uses the usual pattern on busy backgrounds. Nearby text may disappear, and spacing can still hint at the length of a secret.

## 2.0.7

- Under **What to hide**, **Cover only the text** now tries to keep nearby content visible during motion. It can expose private text, so it’s off by default. The previous setting is now called **Cover the text**. Existing settings keep their behaviour.
- On Linux, the new mode falls back to normal protection when a window moves or the list of visible secrets changes between readings.
- While you drag a window, covers stay closer to the private text in it.

## 2.0.6

- On a Mac, a row with a secret that you held under your mouse while the page scrolled could be taken for one behind a bar at the top. Then the secret showed. This was rare, and more likely on a busy computer.
- On Linux, a row that a page had scrolled behind a bar at the top could show its secret for up to about three seconds when it came out again. This was rare too.
- While a page scrolls, covers are smaller and go along with it. A window that is too fast for that shows its last clear picture, not a grey one.
- What you type into a field such as "Copy to", "Send to" or "Cc" is covered from the second letter on. Before, the first letters of an address could show there on a busy computer.
- Covers no longer appear on a field, a notification or a new tab before a secret shows up there.
- On a Mac, covers move along with a window that you drag, instead of staying where it was.
- On a Mac, a panel that slides away from a secret in Chrome no longer turns most of the window grey. Only the area around the secret stays covered.

## 2.0.5

- When you drag a row or a card with a secret, one cover can now move along with the secret. Before, blocks of the page around it were covered too.
- Covers have fewer corners and jump less while a page scrolls.

## 2.0.4

- While you scroll fast, viewers see the page scroll instead of a grey window. When it goes by too fast for that, the window keeps its last picture for up to three seconds.
- A secret behind a bar that stays at the top of a page now covers only that bar, not the whole window.
- When you dragged a window and it turned round along one axis only, part of a secret could show for a moment. Now it stays covered.

## 2.0.3

- On a Mac, much less is covered while you scroll at a normal speed. Before, the whole window often turned grey. A fast scroll, or one that quickly changes direction, still covers most of it.
- On a Mac, the first letters of a secret that you type no longer cover a full row and column of the window.
- On a Mac, a secret behind a small window of your browser no longer covers all of the larger window.

## 2.0.2

- The app's icon matches the website and is easier to see at small sizes.

## 2.0.1

- On macOS versions before 27, the app and `pii-guard doctor` crashed until they had the Accessibility permission.

## 2.0.0

- PII Guard is now written in Rust and runs on Windows and Linux (X11) as well as macOS.
- It covers each secret where it is. Before, the whole picture turned black.
- Added a source for OBS.
- Added detection of bank accounts, API keys, tokens, private keys and passwords.
- Windows whose text can't be read are covered whole.
- Added `pii-guard doctor`, which checks every open app, and `pii-guard run`.
- Installing no longer needs Xcode tools, because there are ready-made packages.
- Settings from version 1 are not carried over. Add your phrases again.

## 1.0.0 (never released)

- Mark the project beta and document Accessibility-only detection, trust boundaries, compatibility, and failure modes.
- Add immutable, checksummed source-install guidance.
- Make the installer default to a verified commit instead of mutable `main`.
- Add an MIT license and security policy.
