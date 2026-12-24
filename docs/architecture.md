---
title: How PII Guard works
description: For developers. How a frame is delayed, read, covered and tested.
sidebar:
  label: How it works
---

PII Guard shows a delayed copy of the screen with private text covered. The delay gives it time to read the screen after each frame was captured and before anyone sees that frame.

## One frame, start to finish

1. `capture` grabs a frame and stamps it with the time it was captured.
2. The frame waits in the delay buffer.
3. Meanwhile `text` keeps reading the visible windows through the system's accessibility interface. Each reading records when it started and finished.
4. `core` looks for secrets in the reading and asks the reader where each one sits on screen. The result is a set of covers for that reading.
5. When the frame's delay is over, the timeline combines the covers of the readings around the moment it was captured. If a secret moved between two of them, the cover spans both positions and everything in between.
6. Where a secret only may have been, the picture is filled in from one that viewers may see, if possible. [Filling in doubtful places](#filling-in-doubtful-places) says how.
7. The covers are painted into the frame, and the frame goes to the preview, the recording or OBS.

## Which readings count for a frame

An app doesn't change its text and its picture at the same moment, so the readings right before and after a frame are not enough. A frame gets the covers of:

| Reading | Reason |
| --- | --- |
| The last one that finished more than 100 ms before the frame | Text can change before its picture. Chrome was up to 31 ms early, and a compositor adds a refresh or two. |
| Every one after that, up to the first that started at least 160 ms after the frame | Text can also change after its picture. Chromium sends changed text at most every 150 ms. |
| Those up to the first that started at least 520 ms after the frame, for positions | Chromium sends positions at most every 500 ms while a page scrolls. If there is no reading that late when the frame's delay is over, the windows with secrets are covered, also when a secret is scrolled away, because it may be coming into view. |
| Every later one that finds a secret for the first time, for the place where it is | It may have been typed there, and its beginning was visible before it was recognised. |

Without a reading that is certainly older and one that is certainly newer, the whole picture is covered.

A later reading that finds a secret for the first time counts for a frame only if the secret can have been there. Text is never more than 160 ms behind its picture. So when the first reading that started at least 160 ms after a frame doesn't have the secret in its window, it wasn't in that frame. Its place then counts as doubtful there, so viewers only see pixels that they may see anyway. What is typed onto a secret counts in the same way when one of the readings around the frame has the shorter secret in that place, because its end can have been deleted and typed again.

All of this has to fit into the delay, together with a reading that had already begun when the frame needed one. The engine gives each reading as much time as that leaves: 221 ms with a delay of one second, which is the shortest, and 513 ms with two seconds. That counts on 160 ms after the frame, not on the 520 ms for positions. So while an app takes nearly that long, its windows with secrets are often covered whole. Counting on 520 ms would leave 101 ms and 393 ms, and every window that takes longer to read would be covered, also without a secret.

## Following a secret

A cover belongs to a window, and only covers of the same window are compared. What scrolls moves together, so when a secret is on screen several times, the movement that explains most of the covers in the window decides which copy is which. On macOS the reader also says which element shows a text. When an element says exactly the same as before and shows the secret only once, the secret went where the element did, whatever the others did. A list that uses its elements again for other rows can break that rule, but only when both rows say the same.

- **It appeared or vanished, and nothing says how far it moved.** Two covers span the window for the frames between the two readings: one from top to bottom, because pages scroll, and one from side to side, because messages slide in. When something else in the window moved along one of these ways only, the other is left out.
- **It was typed or deleted.** A few letters came or went in one line, everything else in the same element is as before, and both readings located the first letter of the line in the same place. So the secret didn't come from anywhere, and only its place is covered. That needs a secret in the same row as that first letter, and it works only on macOS and for up to four lines that changed last. Any other secret is covered like one that appeared.
- **It moved on right after it appeared.** Nothing says how fast it was, so it is covered in the same two ways.
- **Only its window moved.** On macOS the reader notes the place of every window every 8 ms. While nothing but the window moves, its covers move along, from where the last reading in which it stood still had them. When a reading saw it moving, all of the window counts as doubtful too. When more than 30 ms went by between two of those notes, when the window gets another size, or when the page in it moves too, the covers come from the readings alone, and span the way between the places where those had the window. If two readings had it in the same place, nothing covers where it went in between.
- **It turned round.** A dragged window or a scrolled page can go further than any reading saw and come back. How far follows from its speed before and after, and the cover reaches that far. When a page turns, text can also come into view at its edge and leave again unread, so that edge of the window is covered as well.
- **Everything covered in a window was replaced.** A long, fast scroll can pass secrets that no reading saw. The whole window is covered for the frames between the two readings, and up to 520 ms before the second, because positions can be that late.
- **The window couldn't be read for a while.** Positions from before that were never confirmed, so the whole window is covered from 520 ms earlier until it can be read again. If its secrets are then where they were, only they are covered in the frames before.

The rule about replaced covers needs something to be covered before and after. A secret that is on screen only between two readings of a window without any other secrets is not noticed.

## Filling in doubtful places

Some covers are where a reading around the frame located a secret. The others are for where one may have been: a path, a column, a whole window. While a page scrolls fast, those would hide most of it. So the engine shows something else there, but only what viewers may see anyway:

1. It looks for each secret whose place isn't sure. While the readings before and after a frame have a secret in the same places, the engine remembers what it looks like there. Later it finds those pixels again, also when readings only say that the secret is somewhere in the window. Then the place where it shows gets a cover too. After five seconds without finding a secret, it forgets it.
2. It compares the doubtful places with up to three pictures, in cells of 64 by 16 pixels, to find out how far things have moved. The first is a frame captured up to a second and a half later that is still waiting. It counts once a reading started at least 520 ms after it, another one started later than that, and none after those can find that the page had turned round by then. The second is what viewers saw last, and the third is what they saw before anything moved.
3. Where a cell looks the same as a place in one of them, it copies the pixels from there. What is covered in that picture stays covered. The edges of a dragged row are inside of cells, so what is left is tried again in cells of 16 by 8 and 16 by 2 pixels.
4. What is still left is covered. Where a picture looked the same but had a part covered, or where that part was outside of the picture, only that part is covered. It has the shape of a cover that viewers saw anyway, and goes along with the page. When the smaller cells find only some of such a part, all of it stays covered. Where no picture looked the same, whole cells are covered in a few simple shapes, because many small covers look broken and could show the outline of what is under them. A cell that has to be covered again within 0.3 seconds also stays covered in between, or the covers would flicker while a page scrolls. So does a strip of up to 8 pixels between two covers of a window.
5. When more than 30 percent of a window is left after the first try, or more than 20 percent at the end, all of the window keeps an earlier picture until less than 15 percent is left, for up to three seconds. That is the last one in which doubtful places left at most 15 percent to cover, however much the located secrets took, or what viewers saw last when that one is three seconds older than when the window began to keep a picture. A window that can't be read doesn't.

No pixel in a doubtful place comes from the frame itself. A wrong match can show an old part of the page, or put a cover next to the secret, but nothing shows that is covered in the picture it is from.

Parts of several pictures can still add up to a secret that none of them shows. So every place stays covered where one of the readings from right before the frame up to the first that started at least 520 ms after it located a secret, also when the secret seems to have gone somewhere else. Only a window that keeps an earlier picture has the covers of that picture instead.

One gap is left. Between two readings, a secret can be in a place that neither of them has. If the engine doesn't find it there, each cell is filled with what looks most like it. So where many lines look alike, such as in a list of long numbers, parts of the secret can be put together from other lines, and more of them over several frames. In a test with random numbers in a made-up font, scrolling with no reading in between, up to 5 of 9 digits showed in one frame.

The engine tries all ways up and down. Sideways it only tries the way that a secret went, so other things that move sideways are often covered or kept.

A later frame is used up to a second and a half before it would leave the delay. When the beginning of a secret is typed there while the page scrolls, less time is left to recognise it. Only a cell that looks nearly the same without the new letters can show them.

## Typing

A secret that is being typed is on screen long before it is complete. The delay helps only when it is recognised in time, so the scanner looks for beginnings in what is being typed: an address from its `@` on, a card number from its fifth digit, a phone number or a bank account after a few digits, a key from the first letter after its prefix. What is typed into a field labelled "Your email", "Phone number", "Copy to", "Cc" or similar counts from the second letter. One that only says "To" doesn't, because that can also be where a trip goes.

The same text is often no secret when nobody types it, such as the `deploy@host` of a shell's prompt. So these rules apply only to a line that was in the reading before with a few letters less. The scanner keeps hashes of the lines for that, never the text. Something that was typed counts as finished when other text follows it or typing goes on in another line.

A beginning that says nothing about itself stays visible once the delay is over. With two seconds, that is what was typed more than about 1.8 seconds before the text could be recognised. Measured with made-up secrets in a field that doesn't say what it is for: at 110 ms per key nothing was visible. At 200 ms the first 4 letters of a long address were, for 0.7 seconds. At 300 ms it was 7 letters of the address, 2 of a key and 1 of a card number without spaces or a bank account. A longer delay moves this limit.

## When something can't be checked, it is covered

| What happened | What is covered |
| --- | --- |
| A secret was found and located | The secret |
| A secret was found, but the app can't say where in the text it is | The whole text element |
| A secret was found, but its element may have moved without the app noticing, or finding out where the secrets are took too long | That window |
| A secret was found, but no reading started late enough to know its position in the frame | That window |
| A window has no readable text, is still loading its text, or took too long | That window |
| No complete reading started after the frame was captured | The whole picture |

An empty or non-finite rectangle means the position is unknown. It never means there is nothing to cover. Only no rectangle at all means that, when a reader knows that the text is scrolled away or behind another window.

## Crates

| Crate | Owns |
| --- | --- |
| `core` | Rectangles, detection, covers, timeline, delay buffer, painting, settings. No system calls except reading and writing the settings file. |
| `text` | Reading window text on macOS, Windows and Linux |
| `capture` | Grabbing frames on macOS, Windows and Linux |
| `engine` | Running the steps above and reporting the current state |
| `record` | Writing protected frames to MP4 |
| `app` | The desktop app |
| `obs` | The OBS source, which runs the engine inside OBS |
| `cli` | The `pii-guard` command |
| `leaktest` | Counting the frames in which a secret can be read, on a real desktop |

The OBS plugin is a source rather than a filter. It captures the screen itself, so the unprotected picture never enters the OBS scene, and screen positions need no translation.

## The leak test

`leaktest` runs the engine and Chrome on a desktop of their own and plays scenes with made-up secrets: scrolling, typing, dragging a window, a tooltip, two tabs. The page reports where each letter of each secret is, and draws a marker that names the report. When a window keeps its last picture, the marker is as old as that. So the test knows for every output frame which letters it must not show, and compares it with an unprotected picture of the same moment. It counts:

- frames in which a letter can be read, and for how long
- the share of the picture that is covered

When a page scrolls, another line often has the same letter in the same place. So a letter doesn't count when it and what is next to it look like the ordinary text of another picture. Two letters of ordinary text can still pass for a secret in a single frame, most often in the dim text behind a see-through header.

One scene has no secrets and must stay uncovered. With `--unprotected`, the test checks that it notices every secret itself.

On Linux, `crates/leaktest/linux.sh --chrome <path>` starts a desktop of its own and takes about three minutes. On macOS the test uses your desktop, so close everything else first. The Chrome window has to fit on the display:

```sh
cargo run --release -p pii-guard-leaktest -- \
  --chrome "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome" \
  -- --window-position=20,40 --window-size=1220,680
```

On macOS the "canvas" scene fails. Chrome says what is written on a small canvas on Linux, but not on macOS.

## Text that a web page moves

When a page moves something with a CSS `transform`, Chromium draws it in the new place and goes on reporting the old one. Asking what is at a point makes the page look at its real layout, and report the place of what it finds there again. The macOS and Linux readers use that twice:

- Before a reading, they ask at points in the parts of the window that were painted. On Linux the X server says which those are. On macOS the engine finds them by comparing captured frames. One round of points can miss a line of text, so the next readings ask there again, at other points, for a second.
- When they locate a secret, they ask at the first and the last letter of its text. If the page doesn't show the text there, the whole window is covered until it is found. That also goes for text whose reported place is behind another window, because it may have moved into view. On macOS, texts that are completely behind another app's window only have to be confirmed once. After that they are checked in turns, four in each reading, because there can be hundreds of them. With 40 of them, the next turn comes after ten readings, which is two to three seconds. With 200 it takes 50 readings, which can be more than ten seconds. Until then, only the points asked before each reading find one that slides into view. In a test with 42 addresses behind a window and a moving picture next to them, all 216 notifications that slid out from there were covered, 144 of them with text that ignores the mouse.

Chromium answers from what the page said last, while the page still works out the new answer. So the readers first ask at a point that shows something else, and wait for that. When the page is slow, an old answer can pass for that one, and a late answer for the text. So when the page confirms a place for the first time in a reading, the readers ask twice more. An answer that something else shows there isn't checked again, because the worst it can do is cover too much. On Linux, a text that wasn't where Chrome said only counts as confirmed when the page still confirms it a fifth of a second later. A place that looks the way the text did is enough too, unless the text was seen elsewhere before. Then both its ends have to show for that long.

A page can scroll between reading a text and asking for it. The macOS reader notices that, and asks again where the text is now. It reports the place where the text was read, and how far it went. If the next reading sees the same text at least that far away, the page only went on, and the secrets in it are covered from the one place to the other. If not, the page has turned round, and something else may have come into view meanwhile. Then the whole window is covered. The same goes for when Chrome doesn't say where the text is. The next reading may not find the text at all, because it left the page or a list inside of it. Then the other secrets in the window say how far it went, and that has to be at least as far as it was seen to go. A text that was out of view already was last seen at the edge. A page that goes further than that, turns round, and is still past that place at the next reading looks like one that only went on. So what comes into view and leaves again within that time can be missed, as in any scroll between two readings.

Only the thing at the point is reported again, and not the box around it. So when a page moves a box that is completely filled by what is in it, and nothing else changes, the reader can't tell. Text that lets the mouse through can't be confirmed either, so a secret in it covers the whole window. On macOS Chrome can't say what is behind another of its own windows. A text with both ends behind one covers the whole window, but a text that is completely behind it counts as hidden. Covering the window for that too would hide every Chrome window that has an address behind another one. So a text can be missed when a page slides it out from behind such a window and it lets the mouse through.

Some of those windows don't say that they hide everything behind them, because of round corners for example. A text that is completely behind one is covered where Chrome says it is, although nothing can confirm that. Covering the window instead would hide all of a browser whenever a small window of it is in front. So a text can be missed there in two cases: when a page moves it out from behind such a window and it lets the mouse through, and when a page moves it behind one that viewers can look through.

A bar that stays at the top of a page is in front of text that scrolls under it. The page then shows the bar where Chrome says the text is, which looks as if the text had moved. The readers believe Chrome when all of this is true:

- An earlier reading has the text where the page confirmed it, and the page has scrolled since. More of it moved the same way than fits behind the bar, and something in the bar stayed where it was. While the page moves, a reading has every text where it was at another moment. A text that is confirmed then is looked up again together with the ones closest to it. All of this only counts if no more than half a second went by without a reading that looked for the text, unless it was out of view. On a Mac, looking for it isn't enough: the page has to have confirmed it within that time. Otherwise someone could pick up a row of a list in that time and scroll its old place under the bar. So the readers go on looking for the other secrets in a window while one of them is missing. The Linux reader can also recognise a moved text by its pixels. When a page begins to scroll, the picture can be ahead of the places that Chrome gives, but not once the page has answered a question. So when the text shows somewhere that Chrome hasn't had it by then, the page has moved it, and has to confirm it again first. The right pixels in the right place aren't enough for that, because the page can also scroll to where it holds a row that is being dragged. And a wrong answer can make a bar look like the text behind it. So what shows where a new or a lost text was confirmed only counts as its look when it is the same as before, or once the page has gone on confirming the text for a second.
- The closest texts above and below it that scrolled along, up to three, all show where Chrome says. On macOS, one behind another app's window doesn't count, but at least one has to be left. When Chrome only names the link or button around one of them, the text in it can be elsewhere, so the window stays covered. While a row of a list is dragged, some pages let the mouse through all rows and move them with a `transform`, but not the numbers beside the rows. So what is beside the text doesn't count. When a page scrolls sideways, it is the other way round. A secret at the end of a line can have only shorter lines above and below it. Then no text counts, and the whole window stays covered while the secret is behind the bar.
- The bar is smaller than half of the page.
- The text shows nowhere else. The macOS reader asks at points all over the page, over several readings if that takes long. They are closer together than the text is wide and half of its line is high, but at least 12 points apart across and 4 down. So it can miss a very small part of a text. The Linux reader looks for the text in four readings in a row, at fewer points.

Then the whole bar is covered, because the text may have moved behind it, and viewers may see it through the bar. The cover is as wide as the page, because there can be another bar beside the first. Unless the bar is at least twice as wide as it is high, what is above and below it is covered too. Behind a column that is as high as the page, that is all of the page. When the text shows at one end next to the bar, it can only have moved by less than its size. Then the cover reaches that far from the point where it shows, and not over the whole bar. Until then the whole window counts as doubtful. On macOS that also goes for a text that no reading saw before, when something slides off it and the page shows one of its ends. When the page doesn't show the text although nothing can have scrolled in front of it, what was confirmed before no longer counts. So a row that is dragged along while the page scrolls isn't taken for one behind the bar. When the window is dragged, the cover reaches over everything that the bar went past. When it gets another size, all of it is covered until the next reading.

Nothing tells the reader when the page moves a single text behind a bar with a `transform` to a place where it can't be asked about, while the texts next to it still show where Chrome says. That is so when the text begins to let the mouse through, and when it goes straight under something else that viewers can look through, higher or lower than the bar. Then the text can be missed. The same goes for a text that lets the mouse through before the page scrolls, when the page then moves it and scrolls before the next reading. That is usually within a quarter of a second, but the pause and the reading get longer with slow pages and many windows, and together they can take well over half a second. Covering the window for that would hide every page that has a secret behind its bar, for as long as it is there.

On Linux, a text can be gone before it was located. Then the place where it was read has to do. Covering the window each time would hide it whenever a list of suggestions changes. So a text can be missed when a page moves it and removes it right after.

## See-through windows and the desktop

When a window can't be read, its cover leaves out what lies behind a window with readable text. Readers say in which parts of a window nothing behind it can show, and only those count. On Linux many apps leave out their rounded corners or a strip along the edge, so a cover can show there. Readers also mark parts of the desktop, such as panels and the dock. Those are read and covered like everything else, but left out of the list of windows that comes with each frame. When all of the desktop has to be covered, the cover leaves out what lies behind other windows. The cover of an app's window doesn't. So when a position can be late, the whole frame of a window with secrets is covered, also where another window is in front of it.

## Coordinates and text ranges

Desktop rectangles use the units the system reports window positions in: points on macOS, physical pixels on Windows and X11. The origin is the top left and y grows downwards. Every frame carries the desktop rectangle it shows, which is enough to convert to pixels.

Text ranges are UTF-8 byte ranges on character boundaries. Each platform reader converts them to the units its system expects.

## Secrets stay out of memory and logs

Covers carry a kind, an app name and a keyed hash. They never carry the secret, and neither do logs or error messages.
