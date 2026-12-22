//! Walks through the elements of a window and collects the text it shows.

use std::{collections::HashSet, sync::LazyLock};

use pii_guard_core::Rect;

use super::{
    ax::{self, Element, Limits, Names, Stop, Values},
    page,
    piece::Piece,
    screen::Window,
    text::{Origin, contains, hides, repeats, utf16_part},
};

/// Asked of every element, in one call. The names of the constants below are the places in here.
const ATTRIBUTES: [&str; 16] = [
    "AXRole",
    "AXSubrole",
    "AXPosition",
    "AXSize",
    "AXTitle",
    "AXDescription",
    "AXPlaceholderValue",
    "AXTitleUIElement",
    "AXDOMClassList",
    "AXVisibleCharacterRange",
    "AXVisibleRows",
    "AXVisibleChildren",
    "AXHeader",
    "AXURL",
    // Only the ones above are asked of elements that hold a lot.
    "AXValue",
    "AXChildren",
];
const ROLE: usize = 0;
const SUBROLE: usize = 1;
const POSITION: usize = 2;
const SIZE: usize = 3;
const TITLE: usize = 4;
const DESCRIPTION: usize = 5;
const PLACEHOLDER: usize = 6;
const LABELLED_BY: usize = 7;
const CLASSES: usize = 8;
const VISIBLE_TEXT: usize = 9;
const VISIBLE_ROWS: usize = 10;
const VISIBLE_CHILDREN: usize = 11;
const HEADER: usize = 12;
const ADDRESS: usize = 13;
const VALUE: usize = 14;
const CHILDREN: usize = 15;

static ALL: LazyLock<Names> = LazyLock::new(|| Names::new(&ATTRIBUTES));
static WITHOUT_CONTENTS: LazyLock<Names> = LazyLock::new(|| Names::new(&ATTRIBUTES[..VALUE]));

/// Deeper than any real window. An app that says its elements hold each other ends here.
const DEEPEST: usize = 400;

/// How often parts of a window are read again because they changed in the meantime.
const RETRIES: usize = 8;

/// A list or table with more elements is only asked for the ones that are scrolled into view.
const MANY: usize = 50;

/// Text that takes more bytes is only asked for around the part that is scrolled into view.
const LARGE: usize = 64 * 1024;

/// How much text around the visible part to read as well, in UTF-16 units. A private key that is
/// half scrolled away can only be recognised with its first line.
const CONTEXT: usize = 4000;

/// Smaller parts of a page show no text. Chrome shrinks what is scrolled out of view to a pixel at
/// the edge, and pages hide text for screen readers in such a box.
const SPECK: f64 = 2.0;

/// A canvas can show text that nobody describes. Together they make the window unreadable from this
/// share of the page on, or from this many square points. That is a drawn document or a table, while
/// a chart in a page is usually smaller.
const LARGE_CANVAS: (f64, f64) = (0.25, 800.0 * 600.0);

/// The smallest page that a window can be about. Smaller ones are ads and hidden helpers.
const SMALLEST_PAGE: f64 = 50.0;

/// What a window shows.
#[derive(Default)]
pub(super) struct Found {
    /// In reading order.
    pub(super) pieces: Vec<Piece>,
    /// The web pages in the window, without the ones inside other pages.
    pub(super) pages: Vec<Page>,
    /// Texts in pages that are out of view, and where they would come into it.
    pub(super) hidden: Vec<(Element, (f64, f64))>,
    /// Sheets, menus and popovers that hang below an element of this window, but are windows of
    /// their own to the window server.
    pub(super) others: Vec<(u32, Element)>,
    /// Whether this is a normal window, rather than something like a menu or a tooltip.
    pub(super) is_standard: bool,
}

pub(super) struct Page {
    pub(super) element: Element,
    /// The part of it that shows.
    pub(super) frame: Rect,
    pub(super) area: f64,
    pub(super) has_text: bool,
    pub(super) loaded: bool,
}

/// Reads all the text that a window shows. `root` is its element, and `all` holds every window of
/// its app. `chromium` is the app when it was made from Chromium. `large` remembers which elements hold
/// a lot, for the next time.
pub(super) fn walk(
    root: &Element,
    window: &Window,
    all: &[Window],
    display: &Rect,
    chromium: Option<&Element>,
    limits: Limits,
    large: &mut Vec<Element>,
) -> Result<Found, Stop> {
    let clip = window.frame.intersection(display).unwrap_or(window.frame);
    let mut walk = Walk {
        window,
        all,
        display,
        chromium,
        limits,
        large,
        visited: HashSet::new(),
        order: Vec::new(),
        dead: Vec::new(),
        retries: RETRIES,
        drawn: Vec::new(),
        found: Found::default(),
    };
    walk.visit(
        root,
        Place {
            clip,
            around: clip,
            scrolls: false,
            page: None,
            depth: 0,
        },
    )?;
    if walk.hides_text() {
        return Err(Stop::Undescribed);
    }
    let mut found = walk.found;
    let pieces: Vec<_> = found
        .pieces
        .iter()
        .map(|piece| (piece.origin, piece.text.as_str(), piece.frame))
        .collect();
    let mut repeated = repeats(&pieces).into_iter();
    found
        .pieces
        .retain(|piece| !repeated.next().unwrap_or(false) || piece.password);
    Ok(found)
}

/// What is known about the surroundings of an element.
#[derive(Clone, Copy)]
struct Place {
    /// Nothing outside this shows.
    clip: Rect,
    /// The closest element around this one that has a place. Text without one must be in here.
    around: Rect,
    /// Whether an element outside `clip` is scrolled out of view, rather than misplaced.
    scrolls: bool,
    page: Option<InPage>,
    depth: usize,
}

#[derive(Clone, Copy)]
struct InPage {
    /// Whether everything that is in view gets visited anyway. Then a part that is out of view can
    /// be left out with all that is inside it.
    searched: bool,
    /// The part of the outermost page that shows.
    frame: Rect,
}

struct Walk<'a> {
    window: &'a Window,
    all: &'a [Window],
    display: &'a Rect,
    chromium: Option<&'a Element>,
    limits: Limits,
    large: &'a mut Vec<Element>,
    visited: HashSet<Element>,
    /// The visited elements in order, so that a part can be read again.
    order: Vec<Element>,
    /// Elements that their app listed but then didn't know.
    dead: Vec<Element>,
    retries: usize,
    /// Where pages show something they draw themselves.
    drawn: Vec<Rect>,
    found: Found,
}

/// The state of a walk before a part of it.
#[derive(Clone, Copy)]
struct Mark {
    order: usize,
    pieces: usize,
    pages: usize,
    hidden: usize,
    drawn: usize,
}

impl Walk<'_> {
    fn mark(&self) -> Mark {
        Mark {
            order: self.order.len(),
            pieces: self.found.pieces.len(),
            pages: self.found.pages.len(),
            hidden: self.found.hidden.len(),
            drawn: self.drawn.len(),
        }
    }

    fn back_to(&mut self, mark: Mark) {
        for element in self.order.drain(mark.order..) {
            self.visited.remove(&element);
        }
        self.found.pieces.truncate(mark.pieces);
        self.found.pages.truncate(mark.pages);
        self.found.hidden.truncate(mark.hidden);
        self.drawn.truncate(mark.drawn);
    }

    /// Whether so much of the page is drawn that text can be missing.
    fn hides_text(&self) -> bool {
        let area = |rect: &Rect| rect.w * rect.h;
        let drawn: f64 = self.drawn.iter().map(area).sum();
        let page = self.found.pages.iter().map(|page| page.area);
        let page = page.fold(0.0, f64::max);
        drawn > 0.0 && (drawn >= LARGE_CANVAS.0 * page || drawn > LARGE_CANVAS.1)
    }

    /// Reads an element and all that is inside it, again if it changes meanwhile.
    fn visit(&mut self, element: &Element, place: Place) -> Result<(), Stop> {
        let mark = self.mark();
        loop {
            match self.visit_once(element, place) {
                Err(Stop::Changed) if self.retries > 0 => {
                    self.retries -= 1;
                    self.back_to(mark);
                }
                result => return result,
            }
        }
    }

    fn visit_all(&mut self, elements: &[Element], place: Place) -> Result<(), Stop> {
        for element in elements {
            match self.visit(element, place) {
                // Something else may have taken its place, so the element around it is read again.
                // An app that still lists it after that is wrong, and there is nothing to read.
                Err(Stop::Gone) if !self.dead.contains(element) => {
                    self.dead.push(element.clone());
                    return Err(Stop::Changed);
                }
                // The second is an icon or menu of this process in the menu bar.
                Err(Stop::Gone | Stop::Ours) => {}
                result => result?,
            }
        }
        Ok(())
    }

    fn visit_once(&mut self, element: &Element, mut place: Place) -> Result<(), Stop> {
        if place.depth > DEEPEST {
            return Err(Stop::Failed);
        }
        if !self.visited.insert(element.clone()) {
            return Ok(());
        }
        self.order.push(element.clone());

        let is_large = self.large.contains(element);
        let names = if is_large { &WITHOUT_CONTENTS } else { &ALL };
        let values = element.get_all(names, self.limits)?;
        let role = values.text(ROLE)?.unwrap_or_default();
        let role = role.as_str();
        let frame = values.frame(POSITION, SIZE);

        if place.depth == 0 {
            self.found.is_standard = values.text(SUBROLE)?.as_deref() == Some("AXStandardWindow");
            if let Some(frame) = &frame {
                self.follow(frame, &mut place);
            }
        } else if place.page.is_none() && self.is_another_window(element, role, frame)? {
            return Ok(());
        }

        let shown = frame.and_then(|frame| self.shown(&frame, &place));
        // The painted lines of these editors and terminals are hidden from everyone who asks. What
        // they offer instead is a small part of the text, or a note that there is none.
        if place.page.is_some()
            && (shown.is_some() || frame.is_none())
            && paints_unseen_text(&values.strings(CLASSES))
        {
            return Err(Stop::Undescribed);
        }
        if let (Some(frame), None) = (&frame, &shown) {
            let can_skip = match place.page {
                Some(page) => page.searched,
                // An element far outside its window is misplaced, not hidden.
                None => place.scrolls || frame.intersection(&self.window.frame).is_some(),
            };
            if can_skip {
                return Ok(());
            }
        }
        if let Some(shown) = shown {
            place.around = shown;
            if role == "AXScrollArea" {
                place.clip = shown;
            }
        }
        place.scrolls |= role == "AXScrollArea";
        place.depth += 1;

        let children = self.children(element, &values, is_large, place.page.is_some())?;
        // Chrome describes a canvas as a picture that doesn't come from anywhere. Some pages stack
        // several, one for the text and one for the selection.
        if place.page.is_some()
            && role == "AXImage"
            && children.is_empty()
            && !values.has(ADDRESS)
            && let Some(shown) = shown
            && !self.drawn.contains(&shown)
        {
            self.drawn.push(shown);
        }
        // In a page, text without a visible place of its own is out of view.
        let hidden = place.page.and_then(|_| values.nowhere(POSITION, SIZE));
        if let Some(corner) = hidden {
            self.found.hidden.push((element.clone(), corner));
        } else if shown.is_some() || frame.is_none() || place.page.is_none() {
            let piece = Piece {
                element: element.clone(),
                origin: Origin::Own,
                text: String::new(),
                offset: 0,
                visible: None,
                frame: place.around,
                // A misplaced element isn't believed about where its text sits either.
                whole: shown.and(frame),
                password: values.text(SUBROLE)?.as_deref() == Some("AXSecureTextField"),
                label: None,
                is_text: role == "AXStaticText",
                shift: 0.0,
                page: place.page.zip(self.chromium).map(|(page, app)| page::Page {
                    app: app.clone(),
                    frame: page.frame,
                }),
            };
            self.add_text(piece, role, &values, is_large, &place, !children.is_empty())?;
        }
        // Only their closed menus are in here, and apps rebuild those when someone looks inside.
        // An open menu is a window of its own.
        if place.page.is_none() && matches!(role, "AXMenuBarItem" | "AXMenuItem") {
            return Ok(());
        }
        if role == "AXWebArea" {
            return self.visit_page(element, &children, place);
        }

        let inside = self.found.pieces.len();
        self.visit_all(&children, place)?;
        if !is_control(role) && self.found.pieces.len() > inside {
            // Nobody sees the name of a group. When the group holds text, that is what it shows.
            let own = self.found.pieces[..inside].iter().rev();
            let names = own
                .take_while(|piece| piece.origin == Origin::Name && piece.element == *element)
                .count();
            self.found.pieces.drain(inside - names..inside);
        }
        Ok(())
    }

    /// Makes room for a window that moved since the window server listed it.
    fn follow(&self, frame: &Rect, place: &mut Place) {
        if contains(&self.window.frame.inflated(3.0), frame) {
            return;
        }
        let both = self.window.frame.hull(frame).inflated(50.0);
        if let Some(clip) = both.intersection(self.display) {
            place.clip = clip;
            place.around = clip;
        }
    }

    /// The part of an element that shows.
    fn shown(&self, frame: &Rect, place: &Place) -> Option<Rect> {
        let shown = frame.intersection(&place.clip)?;
        let is_speck = place.page.is_some() && (shown.w <= SPECK || shown.h <= SPECK);
        // Chromium can be wrong about where the text in a page is, so that has to be checked. The
        // page can't say when it is behind another window of the same app.
        let front = if place.page.is_some() && self.chromium.is_some() {
            &self.window.behind_own
        } else {
            &self.window.behind
        };
        let is_hidden = front.iter().any(|front| hides(front, &shown));
        (!is_speck && !is_hidden).then_some(shown)
    }

    /// Whether an element that hangs below one of this window is a window of its own.
    fn is_another_window(
        &mut self,
        element: &Element,
        role: &str,
        frame: Option<Rect>,
    ) -> Result<bool, Stop> {
        if !matches!(
            role,
            "AXMenu" | "AXSheet" | "AXPopover" | "AXDrawer" | "AXHelpTag"
        ) {
            return Ok(false);
        }
        let id = element.window_id(self.limits)?;
        if id == Some(self.window.id) && role != "AXMenu" {
            return Ok(false);
        }
        let mut others = self.all.iter().filter(|other| other.id != self.window.id);
        let other = others.find(|other| {
            id == Some(other.id) || frame.is_some_and(|frame| is_same_place(&frame, &other.frame))
        });
        if let Some(other) = other {
            self.found.others.push((other.id, element.clone()));
            return Ok(true);
        }
        // Menus list their items also while they are closed.
        Ok(role == "AXMenu")
    }

    fn visit_page(
        &mut self,
        element: &Element,
        children: &[Element],
        mut place: Place,
    ) -> Result<(), Stop> {
        let is_outermost = place.page.is_none();
        let area = if place.around.w.min(place.around.h) < SMALLEST_PAGE {
            0.0
        } else {
            place.around.w * place.around.h
        };
        let loaded = match element.get("AXLoaded", self.limits)? {
            Some(value) if is_outermost => ax::truth(&value) != Some(false),
            _ => true,
        };
        let in_view = element.in_view(self.limits)?;
        place.scrolls = true;
        let frame = place.page.map_or(place.around, |page| page.frame);
        place.page = Some(InPage {
            searched: in_view.is_some(),
            frame,
        });
        let mark = self.mark();
        self.visit_all(children, place)?;
        if let Some(in_view) = in_view {
            // While a page is busy, WebKit says of everything that it isn't in view.
            if in_view.len() * 2 < self.found.pieces.len() - mark.pieces {
                self.back_to(mark);
                place.page = Some(InPage {
                    searched: false,
                    frame,
                });
                self.visit_all(children, place)?;
            } else {
                // Parts that stay in place while the page scrolls, such as a bar at the top, can
                // be inside something that is scrolled away.
                self.visit_all(&in_view, place)?;
            }
        }
        if is_outermost && area > 0.0 {
            self.found.pages.push(Page {
                element: element.clone(),
                frame,
                area,
                has_text: self.found.pieces.len() > mark.pieces,
                loaded,
            });
        }
        Ok(())
    }

    fn children(
        &mut self,
        element: &Element,
        values: &Values,
        is_large: bool,
        in_page: bool,
    ) -> Result<Vec<Element>, Stop> {
        let all = if is_large {
            None
        } else {
            let all = values.children(CHILDREN)?;
            if in_page || all.len() <= MANY {
                return Ok(all);
            }
            Some(all)
        };
        let in_view = [VISIBLE_ROWS, VISIBLE_CHILDREN]
            .into_iter()
            .filter_map(|index| values.elements(index))
            .find(|elements| !elements.is_empty());
        match (in_view, all) {
            (Some(mut in_view), all) => {
                in_view.extend(values.element(HEADER));
                if all.is_some() {
                    self.large.push(element.clone());
                }
                Ok(in_view)
            }
            (None, Some(all)) => Ok(all),
            (None, None) => element.children(self.limits),
        }
    }

    /// Adds what the element itself says. `piece` holds what all of its pieces share.
    fn add_text(
        &mut self,
        piece: Piece,
        role: &str,
        values: &Values,
        is_large: bool,
        place: &Place,
        has_children: bool,
    ) -> Result<(), Stop> {
        // The title of a window or page. Where it shows, there is an element for it.
        if matches!(role, "AXWindow" | "AXWebArea" | "AXApplication") {
            return Ok(());
        }
        let is_field = piece.password
            || matches!(
                role,
                "AXTextField" | "AXTextArea" | "AXComboBox" | "AXPopUpButton"
            );
        let holds_text = is_field || role == "AXStaticText";
        if holds_text && values.failed(VALUE) {
            return Err(Stop::Failed);
        }
        let mut names: Vec<String> = Vec::new();
        for index in [TITLE, DESCRIPTION] {
            if let Some(name) = values.text(index)?.filter(|name| !is_blank(name))
                && !names.contains(&name)
            {
                names.push(name);
            }
        }
        let value = self.value(&piece.element, values, is_large, place.page.is_some())?;
        let value = value.unwrap_or_default();

        if is_field {
            let placeholder = values.text(PLACEHOLDER)?.filter(|text| !is_blank(text));
            if is_blank(&value.text)
                && !piece.password
                && let Some(text) = placeholder
            {
                self.found.pieces.push(Piece { text, ..piece });
                return Ok(());
            }
            if is_blank(&value.text) && !piece.password {
                return Ok(());
            }
            names.extend(placeholder);
            if let Some(label) = values.element(LABELLED_BY) {
                names.extend(self.label(&label));
            }
            self.found.pieces.push(Piece {
                // In a page, the text of an editor is also there as elements inside it. In other
                // apps, only parts of it are, such as the links.
                origin: if has_children && place.page.is_some() {
                    Origin::Contents
                } else {
                    Origin::Own
                },
                text: value.text,
                offset: value.offset,
                visible: value.visible,
                label: (!names.is_empty()).then(|| names.join(" ")),
                ..piece
            });
            return Ok(());
        }

        names.retain(|name| *name != value.text);
        if !is_blank(&value.text) {
            self.found.pieces.push(Piece {
                text: value.text,
                offset: value.offset,
                visible: value.visible,
                ..piece.clone()
            });
        }
        self.found
            .pieces
            .extend(names.into_iter().map(|text| Piece {
                origin: Origin::Name,
                text,
                ..piece.clone()
            }));
        Ok(())
    }

    /// The text of the element that names a field. Without it, only the name is missing.
    fn label(&self, element: &Element) -> Option<String> {
        static TEXT: LazyLock<Names> = LazyLock::new(|| Names::new(&["AXValue", "AXTitle"]));
        let known = self.found.pieces.iter().find(|p| p.element == *element);
        if let Some(piece) = known {
            return Some(piece.text.clone());
        }
        let values = element.get_all(&TEXT, self.limits).ok()?;
        [0, 1]
            .into_iter()
            .filter_map(|index| values.text(index).ok().flatten())
            .find(|text| !is_blank(text))
    }

    /// The text in the element's value, or the part of it around what is scrolled into view.
    fn value(
        &mut self,
        element: &Element,
        values: &Values,
        is_large: bool,
        in_page: bool,
    ) -> Result<Option<Value>, Stop> {
        // Browsers say that all the text of a field is visible.
        let visible = values
            .range(VISIBLE_TEXT)
            .filter(|(start, end)| !in_page && start < end);
        let all = match values.text(VALUE) {
            Ok(None) if !is_large => return Ok(None),
            Ok(all) => all,
            // Too long to copy.
            Err(stop) if visible.is_none() => return Err(stop),
            Err(_) => None,
        };
        let Some((start, end)) = visible else {
            let all = match (all, is_large) {
                (None, true) => match element.get("AXValue", self.limits)? {
                    Some(value) => ax::text(&value)?,
                    None => None,
                },
                (all, _) => all,
            };
            return Ok(all.map(|text| Value {
                text,
                ..Value::default()
            }));
        };

        let (from, to) = (start.saturating_sub(CONTEXT), end.saturating_add(CONTEXT));
        if let Some(all) = all {
            if all.len() > LARGE {
                self.large.push(element.clone());
            }
            let (offset, part) = utf16_part(&all, from, to);
            // A range past the end of the text means nothing.
            return Ok(Some(if part.is_empty() {
                Value {
                    text: all,
                    ..Value::default()
                }
            } else {
                Value {
                    text: part.to_owned(),
                    offset,
                    visible,
                }
            }));
        }
        if !is_large {
            self.large.push(element.clone());
        }
        let length = element.get("AXNumberOfCharacters", self.limits)?;
        let length = length.and_then(|value| ax::count(&value)).unwrap_or(end);
        let text = element.string(from, to.min(length).max(from), self.limits)?;
        // Its size was the reason not to ask for all of it, so there is no other way.
        text.map_or(Err(Stop::Failed), |text| {
            Ok(Some(Value {
                text,
                offset: from,
                visible,
            }))
        })
    }
}

#[derive(Default)]
struct Value {
    text: String,
    offset: usize,
    visible: Option<(usize, usize)>,
}

fn is_blank(text: &str) -> bool {
    text.trim().is_empty()
}

/// Whether two rectangles are the same but for rounding.
pub(super) fn is_same_place(a: &Rect, b: &Rect) -> bool {
    contains(&a.inflated(3.0), b) && contains(&b.inflated(3.0), a)
}

/// Whether the element draws its own name, even when there is text inside it.
fn is_control(role: &str) -> bool {
    matches!(
        role,
        "AXButton"
            | "AXCheckBox"
            | "AXDisclosureTriangle"
            | "AXDockItem"
            | "AXHeading"
            | "AXImage"
            | "AXLink"
            | "AXMenuBarItem"
            | "AXMenuButton"
            | "AXMenuItem"
            | "AXRadioButton"
            | "AXStaticText"
    )
}

/// Whether an element with these classes belongs to Monaco, the editor in VS Code, or to the
/// terminal xterm.js.
fn paints_unseen_text(classes: &[String]) -> bool {
    /// The whole of each, and the field in it that takes the typing.
    const CLASSES: [&str; 4] = [
        "monaco-editor",
        "monaco-mouse-cursor-text",
        "xterm",
        "xterm-helper-textarea",
    ];
    classes
        .iter()
        .any(|class| CLASSES.contains(&class.as_str()))
}
