//! Decides which of a window's elements hold text that is on screen, and which only repeat it.

use pii_guard_core::Rect;

/// Text longer than this many bytes is read through the visible ranges of its element.
const LONG_TEXT: usize = 10_000;
/// Pages hide things in boxes of one pixel, which are this large at a scale of 400 %.
const SPECK: f64 = 4.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    /// A web page. Every piece of its text has an element of its own.
    Page,
    /// Any other document.
    Document,
    /// A field, whose name says what goes into it.
    Field,
    /// A piece of plain text.
    Text,
    /// Its value is an address that isn't on screen.
    Link,
    /// A picture that a page draws, which can hold text that no element has.
    Canvas,
    /// Groups and panes.
    Container,
    TitleBar,
    ScrollBar,
    Other,
}

/// What one element says about itself. Elements are listed in reading order, each one right
/// before the elements inside it.
pub(super) struct Element {
    /// One past the last element inside this one.
    pub end: usize,
    pub kind: Kind,
    pub name: String,
    pub value: String,
    /// What it shows according to its text pattern, when that was asked.
    pub shown: Option<String>,
    pub password: bool,
    pub frame: Rect,
    /// In a page, the names that its author gave to elements of this sort.
    pub classes: String,
    /// Whether Chrome, or an app built with its engine, made it.
    pub is_chromium: bool,
}

/// A piece of text to report, and where it came from.
#[derive(Debug, PartialEq)]
pub(super) struct Piece {
    /// `None` for a title that no element stands for.
    pub element: Option<usize>,
    pub text: String,
    /// The text came from the element's text pattern.
    pub shown: bool,
    pub label: Option<String>,
    pub frame: Rect,
    pub password: bool,
    /// Whether it may be somewhere else by now than the app says.
    ///
    /// Chromium answers from a copy that it doesn't update when a page moves something with a CSS
    /// transform. Nothing tells whether that happened: asking what is at a point starts a real
    /// search, but returns an answer from the same copy or from an earlier search.
    pub may_have_moved: bool,
}

/// For each element, the outermost page it is in. A page is in itself.
pub(super) fn pages(elements: &[Element]) -> Vec<Option<usize>> {
    let mut pages = vec![None; elements.len()];
    for (i, element) in elements.iter().enumerate() {
        if element.kind == Kind::Page && pages[i].is_none() {
            pages[i..element.end].fill(Some(i));
        }
    }
    pages
}

/// Whether a page shows Monaco, the editor of VS Code, or the terminal xterm.js. They hide the
/// lines they paint from everyone who asks.
///
/// Their input fields alone don't tell, because those are off screen while the cursor is scrolled
/// out of view. So the elements around the text count as well, unless they are in a tiny box, where
/// pages hide things. Browsers don't say that such a box cuts them off, but do say it about the
/// input field.
///
/// Monaco's newer input field, `native-edit-context`, is left out. It has no width, and Chrome says
/// that such an element is on screen even when it is far below the window.
pub(super) fn has_painted_text(elements: &[Element], pages: &[Option<usize>]) -> bool {
    let mut hidden_until = 0;
    for (i, element) in elements.iter().enumerate() {
        if pages[i].is_none() {
            continue;
        }
        let frame = &element.frame;
        // One without a size may be unknown, or not cut off what is inside.
        if frame.is_usable() && frame.w <= SPECK && frame.h <= SPECK {
            hidden_until = hidden_until.max(element.end);
        }
        let is_painted = |class: &str| match class {
            "monaco-mouse-cursor-text" | "xterm-helper-textarea" => true,
            "monaco-editor" | "xterm" => i >= hidden_until,
            _ => false,
        };
        if element.classes.split_whitespace().any(is_painted) {
            return true;
        }
    }
    false
}

/// Whether to ask the text pattern of element `i` what it shows. In pages, the names and values
/// that were fetched along with the elements are enough, unless they are long.
pub(super) fn needs_shown_text(elements: &[Element], pages: &[Option<usize>], i: usize) -> bool {
    let element = &elements[i];
    if element.password || matches!(element.kind, Kind::Page | Kind::TitleBar | Kind::ScrollBar) {
        return false;
    }
    pages[i].is_none()
        || (is_leaf(elements, i) && element.name.len().max(element.value.len()) > LONG_TEXT)
}

/// The text on screen, in reading order. The first element is the window. `title` is where the
/// system draws the window's title, for windows that don't list a title bar.
pub(super) fn pieces(
    elements: &[Element],
    pages: &[Option<usize>],
    title: Option<Rect>,
) -> Vec<Piece> {
    let Some(window) = elements.first() else {
        return Vec::new();
    };
    let mut pieces = Vec::new();
    let has_title_bar = elements.iter().any(|e| e.kind == Kind::TitleBar);
    if let Some(frame) = title.filter(|_| !has_title_bar) {
        pieces.push(title_piece(None, &window.name, frame));
    }

    let field_names = field_names(elements);
    let mut i = 0;
    while let Some(element) = elements.get(i) {
        match element.kind {
            // The rest of a title bar is its buttons, and a scroll bar has nothing else.
            Kind::TitleBar => {
                let own = [&element.value, &element.name, &window.name];
                let text = own.into_iter().find(|text| !is_blank(text));
                let text = text.map_or("", String::as_str);
                pieces.push(title_piece(Some(i), text, element.frame));
                i = element.end;
                continue;
            }
            Kind::ScrollBar => {
                i = element.end;
                continue;
            }
            Kind::Page => {}
            _ => push_element(elements, pages[i].is_some(), i, field_names[i], &mut pieces),
        }
        i += 1;
    }
    pieces.retain(|piece| piece.password || !is_blank(&piece.text));
    for piece in &mut pieces {
        let is_movable = |i: usize| pages[i].is_some() && elements[i].is_chromium;
        piece.may_have_moved = piece.element.is_some_and(is_movable);
    }
    pieces
}

/// Rectangles that cover all of `window`, for a text that may have moved since it was at `found`.
///
/// The scanner compares the first and the last rectangle with those of the texts around this one,
/// to tell which belong together. So those two stay where the text was. It also ignores places
/// that are too narrow for a text of `bytes`, however large they are. The strip is flat enough to
/// pass.
pub(super) fn all_over(window: Rect, found: Option<Vec<Rect>>, bytes: usize) -> Vec<Rect> {
    let found = found.unwrap_or_default();
    let strip = Rect {
        h: window.h.min(10.0 * window.w / bytes as f64),
        ..window
    };
    let first = found.first().copied().unwrap_or(window);
    let last = found.last().copied().unwrap_or(window);
    vec![first, window, strip, last]
}

/// How much text the window's pages hold, or `None` when it has no page. Zero when any large page
/// has none, however much there is around it, and when a large part of the window is drawn.
pub(super) fn page_text(
    elements: &[Element],
    pages: &[Option<usize>],
    pieces: &[Piece],
    window: &Rect,
) -> Option<usize> {
    let is_large = |area: f64| 4.0 * area >= window.w * window.h;
    let drawn = elements.iter().enumerate();
    let drawn = drawn
        .filter(|&(i, element)| element.kind == Kind::Canvas && pages[i].is_some())
        .filter_map(|(_, canvas)| canvas.frame.intersection(window));
    // Editors draw a document in several parts.
    if is_large(drawn.map(|part| part.w * part.h).sum()) {
        return Some(0);
    }

    let mut total = None;
    for (i, page) in elements.iter().enumerate() {
        if pages[i] != Some(i) {
            continue;
        }
        let held: usize = pieces
            .iter()
            .filter(|piece| piece.element.is_some_and(|e| (i..page.end).contains(&e)))
            .map(|piece| piece.text.chars().count().max(1))
            .sum();
        // Toolbars and side panels can be pages too, and some hold only pictures.
        if held == 0 && is_large(page.frame.w * page.frame.h) {
            return Some(0);
        }
        total = Some(total.unwrap_or(0) + held);
    }
    total
}

/// Whether there is any text besides the window's title.
pub(super) fn has_content(elements: &[Element], pieces: &[Piece]) -> bool {
    pieces
        .iter()
        .filter_map(|piece| piece.element)
        .any(|i| elements[i].kind != Kind::TitleBar)
}

fn title_piece(element: Option<usize>, text: &str, frame: Rect) -> Piece {
    Piece {
        element,
        text: text.to_owned(),
        shown: false,
        label: None,
        frame,
        password: false,
        may_have_moved: false,
    }
}

fn push_element(
    elements: &[Element],
    in_page: bool,
    i: usize,
    field_name: Option<&str>,
    pieces: &mut Vec<Piece>,
) {
    let element = &elements[i];
    let name = element.name.as_str();
    let piece = |text: &str, shown: bool, label: Option<&str>| Piece {
        element: Some(i),
        text: text.to_owned(),
        shown,
        label: label.map(str::to_owned),
        frame: element.frame,
        password: element.password,
        may_have_moved: false,
    };
    if element.password {
        // The field is covered whole, so its text isn't needed.
        pieces.push(piece("", false, field_name));
        return;
    }

    let shown = element.shown.as_deref().filter(|text| !is_blank(text));
    let value = Some(element.value.as_str())
        .filter(|value| shown.is_none() && element.kind != Kind::Link && !is_blank(value))
        // The text elements inside a field can say better where it is.
        .filter(|value| !(in_page && is_repeated_inside(elements, i, value)));
    if let Some(text) = shown {
        pieces.push(piece(text, true, field_name));
    } else if let Some(text) = value {
        // In a list of settings, the name of a row says what its value is.
        let row_name = (element.kind == Kind::Other && name != text).then_some(name);
        pieces.push(piece(text, false, field_name.or(row_name)));
    }

    let has_text = shown.is_some() || value.is_some();
    let is_on_screen = match element.kind {
        Kind::Field => !has_text && !in_page,
        // Only labels for screen readers are left: visible text has an element of its own.
        _ if in_page => is_leaf(elements, i),
        // A window's title is reported with its title bar. The views inside often carry the same
        // title without showing it.
        Kind::Container | Kind::Document if i == 0 || elements[0].name.contains(name) => false,
        _ => shown.is_none() && !is_repeated_inside(elements, i, name),
    };
    if is_on_screen && value != Some(name) {
        pieces.push(piece(name, false, field_name));
    }
}

/// For each element, the name of the innermost field it is in or is.
fn field_names(elements: &[Element]) -> Vec<Option<&str>> {
    let mut names = vec![None; elements.len()];
    for (i, element) in elements.iter().enumerate() {
        if element.kind == Kind::Field && !is_blank(&element.name) {
            names[i..element.end].fill(Some(element.name.as_str()));
        }
    }
    names
}

fn is_leaf(elements: &[Element], i: usize) -> bool {
    elements[i].end == i + 1
}

/// Whether every word of `text` is in the plain text inside element `i`. Apps often name a button
/// or a list row after the text in it. Only plain text counts, because a row inside another row
/// can have the same name while both are on screen.
fn is_repeated_inside(elements: &[Element], i: usize, text: &str) -> bool {
    let inside = &elements[i + 1..elements[i].end];
    let mut words = text
        .split_whitespace()
        .map(|word| word.trim_matches(|c: char| c.is_ascii_punctuation()))
        .filter(|word| !word.is_empty())
        .peekable();
    words.peek().is_some()
        && words.all(|word| {
            inside
                .iter()
                .any(|e| e.kind == Kind::Text && (e.name.contains(word) || e.value.contains(word)))
        })
}

fn is_blank(text: &str) -> bool {
    text.trim().is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;
    use pii_guard_core::{
        Content, Cover, Detector, Kind as Secret, Reading, Run, RunId, Scanner, WindowReading,
    };
    use std::time::Instant;

    const WINDOW: Rect = Rect::new(0.0, 0.0, 800.0, 600.0);
    const STRIP: Rect = Rect::new(0.0, 0.0, 800.0, 30.0);

    /// An element and everything inside it.
    fn tree(kind: Kind, name: &str, inside: Vec<Vec<Element>>) -> Vec<Element> {
        let mut elements = vec![Element {
            end: 0,
            kind,
            name: name.into(),
            value: String::new(),
            shown: None,
            password: false,
            frame: WINDOW,
            classes: String::new(),
            is_chromium: false,
        }];
        for mut child in inside {
            let offset = elements.len();
            child.iter_mut().for_each(|e| e.end += offset);
            elements.append(&mut child);
        }
        elements[0].end = elements.len();
        elements
    }

    fn with_value(mut element: Vec<Element>, value: &str) -> Vec<Element> {
        element[0].value = value.into();
        element
    }

    fn texts(elements: &[Element]) -> Vec<(String, Option<String>)> {
        pieces(elements, &pages(elements), None)
            .into_iter()
            .map(|piece| (piece.text, piece.label))
            .collect()
    }

    fn text(text: &str) -> (String, Option<String>) {
        (text.into(), None)
    }

    fn labelled(text: &str, label: &str) -> (String, Option<String>) {
        (text.into(), Some(label.into()))
    }

    #[test]
    fn a_page_reports_its_text_once_and_never_its_address() {
        let link = with_value(
            tree(
                Kind::Link,
                "Mail ana",
                vec![tree(Kind::Text, "Mail ana", vec![])],
            ),
            "mailto:ana@example.com",
        );
        let row = tree(
            Kind::Other,
            "Ana 12:30",
            vec![
                tree(Kind::Text, "Ana", vec![]),
                tree(Kind::Text, "12:30", vec![]),
            ],
        );
        let picture = tree(Kind::Other, "Photo of Ana", vec![]);
        let page = with_value(
            tree(
                Kind::Page,
                "Inbox of ana@example.com",
                vec![link, row, picture],
            ),
            "https://example.com/?token=1",
        );
        let window = tree(Kind::Container, "Inbox - Browser", vec![page]);
        let expected = ["Mail ana", "Ana", "12:30", "Photo of Ana"].map(text);
        assert_eq!(texts(&window), expected);
    }

    #[test]
    fn a_field_gives_its_name_to_the_text_inside() {
        let plain = with_value(tree(Kind::Field, "API key", vec![]), "abc 123");
        let editor = with_value(
            tree(
                Kind::Field,
                "Note",
                vec![tree(Kind::Text, "call Ana", vec![])],
            ),
            "call Ana",
        );
        let empty = tree(Kind::Field, "Search", vec![]);
        let page = tree(Kind::Page, "", vec![plain, editor, empty]);
        let expected = [labelled("abc 123", "API key"), labelled("call Ana", "Note")];
        assert_eq!(texts(&page), expected);
    }

    #[test]
    fn a_password_field_is_reported_without_its_text() {
        let mut field = with_value(tree(Kind::Field, "Password", vec![]), "hunter2");
        field[0].password = true;
        let window = tree(Kind::Container, "Log in", vec![field]);
        let pieces = pieces(&window, &pages(&window), None);
        assert_eq!(pieces.len(), 1);
        assert!(pieces[0].password);
        assert_eq!(pieces[0].text, "");
        assert_eq!(pieces[0].label.as_deref(), Some("Password"));
        assert!(has_content(&window, &pieces));
    }

    #[test]
    fn a_name_goes_away_only_when_plain_text_inside_repeats_it() {
        let button = tree(Kind::Other, "Save", vec![tree(Kind::Text, "Save", vec![])]);
        let row = tree(
            Kind::Other,
            "Ana, ana@example.com",
            vec![
                tree(Kind::Text, "ana@example.com", vec![]),
                tree(Kind::Text, "Ana", vec![]),
            ],
        );
        // Both folders are on screen, and neither has a text element.
        let folder = tree(
            Kind::Other,
            "ana@example.com",
            vec![tree(Kind::Other, "ana@example.com old", vec![])],
        );
        let window = tree(Kind::Container, "Mail", vec![button, row, folder]);
        let expected = [
            "Save",
            "ana@example.com",
            "Ana",
            "ana@example.com",
            "ana@example.com old",
        ];
        assert_eq!(texts(&window), expected.map(text));
    }

    #[test]
    fn a_terminal_reports_what_it_shows_instead_of_its_name() {
        let mut terminal = tree(Kind::Text, "Windows PowerShell", vec![]);
        terminal[0].shown = Some("PS> echo hi".into());
        let window = tree(Kind::Container, "Windows PowerShell", vec![terminal]);
        let pieces = pieces(&window, &pages(&window), None);
        assert_eq!(pieces.len(), 1);
        assert_eq!(
            (pieces[0].text.as_str(), pieces[0].shown),
            ("PS> echo hi", true)
        );
    }

    #[test]
    fn a_title_alone_is_not_content() {
        let view = tree(Kind::Container, "Report - ana@example.com", vec![]);
        let window = tree(Kind::Container, "Report - ana@example.com", vec![view]);
        let none = pages(&window);
        let drawn = pieces(&window, &none, Some(STRIP));
        assert_eq!(drawn.len(), 1);
        assert_eq!(
            (drawn[0].text.as_str(), drawn[0].frame),
            ("Report - ana@example.com", STRIP)
        );
        assert!(!has_content(&window, &drawn));

        // A window that lists its title bar doesn't get a second title, and the buttons in it
        // don't count as text.
        let bar = tree(Kind::TitleBar, "", vec![tree(Kind::Other, "Close", vec![])]);
        let window = tree(Kind::Container, "Report", vec![bar]);
        let listed = pieces(&window, &pages(&window), Some(STRIP));
        assert_eq!(listed.len(), 1);
        assert_eq!(
            (listed[0].text.as_str(), listed[0].frame),
            ("Report", WINDOW)
        );
        assert!(!has_content(&window, &listed));

        // A tooltip is a window whose name is the text it shows.
        let tooltip = tree(Kind::Other, "ana@example.com", vec![]);
        assert_eq!(texts(&tooltip), [text("ana@example.com")]);
    }

    #[test]
    fn an_empty_page_counts_only_when_it_is_large() {
        let measure = |width: f64| {
            let mut empty = tree(Kind::Page, "Canvas", vec![]);
            empty[0].frame.w = width;
            let full = tree(Kind::Page, "", vec![tree(Kind::Text, "hello", vec![])]);
            let toolbar = tree(Kind::Other, "Back", vec![]);
            let window = tree(Kind::Container, "", vec![toolbar, empty, full]);
            let pages = pages(&window);
            page_text(&window, &pages, &pieces(&window, &pages, None), &WINDOW)
        };
        assert_eq!(measure(200.0), Some(0));
        assert_eq!(measure(199.0), Some(5));

        let window = tree(Kind::Container, "", vec![tree(Kind::Other, "Back", vec![])]);
        let pages = pages(&window);
        assert_eq!(
            page_text(&window, &pages, &pieces(&window, &pages, None), &WINDOW),
            None
        );
    }

    #[test]
    fn only_long_text_in_a_page_needs_its_text_pattern() {
        let short = tree(Kind::Text, &"a".repeat(LONG_TEXT), vec![]);
        let long = tree(Kind::Text, &"a".repeat(LONG_TEXT + 1), vec![]);
        let page = tree(Kind::Page, "", vec![short, long]);
        let outside = tree(Kind::Document, "", vec![]);
        let mut secret = tree(Kind::Field, "", vec![]);
        secret[0].password = true;
        let window = tree(Kind::Container, "", vec![page, outside, secret]);
        let pages = pages(&window);
        let asked: Vec<usize> = (1..window.len())
            .filter(|&i| needs_shown_text(&window, &pages, i))
            .collect();
        // 1 is the page, 2 the short text, 3 the long one, 4 the document, 5 the password.
        assert_eq!(asked, [3, 4]);
    }

    #[test]
    fn a_large_canvas_hides_what_a_page_says() {
        let measure = |canvases: &[Rect]| {
            let mut inside = vec![tree(Kind::Text, "hello", vec![])];
            inside.extend(canvases.iter().map(|&frame| {
                let mut canvas = tree(Kind::Canvas, "", vec![]);
                canvas[0].frame = frame;
                canvas
            }));
            let page = tree(Kind::Page, "", inside);
            let pages = pages(&page);
            page_text(&page, &pages, &pieces(&page, &pages, None), &WINDOW)
        };
        let canvas = |x: f64, w: f64| Rect::new(x, 0.0, w, 600.0);
        assert_eq!(measure(&[canvas(0.0, 200.0)]), Some(0));
        assert_eq!(measure(&[canvas(0.0, 199.0)]), Some(5));
        // Parts of one document count together, and only as far as they show.
        assert_eq!(
            measure(&[canvas(0.0, 100.0), canvas(100.0, 100.0)]),
            Some(0)
        );
        assert_eq!(measure(&[canvas(601.0, 400.0)]), Some(5));
    }

    #[test]
    fn an_editor_is_noticed_in_a_page_by_the_whole_name_of_its_class() {
        let is_noticed = |kind: Kind, classes: &str| {
            let mut editor = tree(Kind::Container, "", vec![]);
            editor[0].classes = classes.into();
            let page = tree(kind, "", vec![tree(Kind::Text, "hello", vec![]), editor]);
            let window = tree(Kind::Container, "Browser", vec![page]);
            has_painted_text(&window, &pages(&window))
        };
        for classes in [
            "monaco-editor no-user-select  showUnused showDeprecated vs",
            "inputarea monaco-mouse-cursor-text",
            "terminal xterm xterm-dom-renderer-owner-1",
            "xterm-helper-textarea",
        ] {
            assert!(is_noticed(Kind::Page, classes), "{classes}");
            assert!(!is_noticed(Kind::Container, classes), "{classes}");
        }
        // Chrome lists this one even when its editor is far out of view.
        assert!(!is_noticed(Kind::Page, "native-edit-context"));
        assert!(!is_noticed(Kind::Page, "my-monaco-editor xterm-colors"));
    }

    #[test]
    fn an_editor_in_a_tiny_box_counts_only_when_its_input_field_shows() {
        let is_noticed = |w: f64, h: f64, input_shows: bool| {
            let mut input = tree(Kind::Field, "Terminal input", vec![]);
            input[0].classes = "xterm-helper-textarea".into();
            let inside = if input_shows { vec![input] } else { vec![] };
            let mut terminal = tree(Kind::Container, "", inside);
            terminal[0].classes = "terminal xterm".into();
            let mut around = tree(Kind::Container, "", vec![terminal]);
            (around[0].frame.w, around[0].frame.h) = (w, h);
            let page = tree(Kind::Page, "", vec![around]);
            has_painted_text(&page, &pages(&page))
        };
        assert!(!is_noticed(1.0, 1.0, false));
        assert!(is_noticed(1.0, 1.0, true));
        // Other small boxes needn't cut off what is inside.
        assert!(is_noticed(400.0, 1.0, false));
        assert!(is_noticed(0.0, 0.0, false));
    }

    #[test]
    fn only_text_in_a_chromium_page_may_have_moved() {
        let movable = |is_chromium: bool| {
            // One with a label, whose text is what its text pattern shows.
            let mut key = with_value(tree(Kind::Field, "API key", vec![]), "abc 123 and more");
            key[0].shown = Some("abc 123".into());
            let page = tree(Kind::Page, "", vec![tree(Kind::Text, "hello", vec![]), key]);
            let toolbar = tree(Kind::Other, "Back", vec![]);
            let mut window = tree(Kind::Container, "Browser", vec![toolbar, page]);
            window.iter_mut().for_each(|e| e.is_chromium = is_chromium);
            let pieces = pieces(&window, &pages(&window), Some(STRIP));
            let movable = pieces.into_iter().filter(|piece| piece.may_have_moved);
            movable.map(|piece| piece.text).collect::<Vec<_>>()
        };
        assert_eq!(movable(true), ["hello", "abc 123"]);
        assert!(movable(false).is_empty());
    }

    /// What the scanner covers in `window` when its texts are at these places, but may have moved.
    fn covers(
        window: Rect,
        label: Option<&str>,
        texts: &[(&str, Rect)],
        is_found: bool,
    ) -> Vec<Cover> {
        let run = |(i, &(text, frame)): (usize, &(&str, Rect))| Run {
            id: RunId(i as u32),
            text: text.into(),
            frame,
            password: false,
            label: label.map(str::to_owned),
            element: None,
        };
        let now = Instant::now();
        let reading = Reading {
            started: now,
            finished: now,
            windows: vec![WindowReading {
                id: 1,
                app: "Browser".into(),
                frame: window,
                solid: vec![window],
                is_desktop: false,
                content: Content::Text(texts.iter().enumerate().map(run).collect()),
            }],
        };
        let detector = Detector::new(&Secret::ALL.into_iter().collect(), &[]);
        let mut locate = |RunId(id): RunId, range: std::ops::Range<usize>| {
            let place = is_found.then(|| vec![texts[id as usize].1]);
            Some(all_over(window, place, range.len()))
        };
        let mut scanner = Scanner::new();
        scanner.scan(&reading, &detector, &mut locate).covers
    }

    #[test]
    fn a_secret_that_may_have_moved_covers_its_window() {
        let narrow = Rect::new(50.0, 0.0, 100.0, 1000.0);
        let long = format!("{}@example.com", "a".repeat(50));
        for window in [WINDOW, narrow] {
            // The last one is only a secret because of its label.
            let secrets = [
                (None, "ana@example.com"),
                (None, long.as_str()),
                (Some("API key"), "violet sky"),
            ];
            for (label, text) in secrets {
                for is_found in [true, false] {
                    let place = Rect::new(60.0, 10.0, 80.0, 16.0);
                    let covers = covers(window, label, &[(text, place)], is_found);
                    let is_whole = |cover: &Cover| cover.rect.intersection(&window) == Some(window);
                    assert!(covers.iter().any(is_whole), "{} {is_found}", text.len());
                }
            }
        }
        let harmless = [("Notes", Rect::new(60.0, 10.0, 40.0, 16.0))];
        assert!(covers(WINDOW, None, &harmless, true).is_empty());
    }

    #[test]
    fn texts_that_may_have_moved_are_still_joined_by_where_they_were() {
        // As one line, this is a phone number.
        let row = |gap: f64| {
            let cell = |i: f64, w: f64| Rect::new(i * (24.0 + gap), 0.0, w, 16.0);
            let cells = [cell(0.0, 24.0), cell(1.0, 24.0), cell(2.0, 32.0)];
            covers(
                WINDOW,
                None,
                &[("555", cells[0]), ("123", cells[1]), ("4567", cells[2])],
                true,
            )
        };
        assert!(!row(8.0).is_empty());
        assert!(row(16.0).is_empty());
    }
}
