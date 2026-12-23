//! Reads the windows of one app through AT-SPI.

use std::{
    collections::{HashMap, HashSet},
    fs,
    ops::Range,
    path::{Path, PathBuf},
};

use futures_util::future::{join, join_all, join3, join5, try_join_all, try_join3};
use pii_guard_core::Rect;
use x11rb::protocol::xproto::Window as WindowId;
use zbus::zvariant::OwnedObjectPath;

use super::{
    bus::{ACCESSIBLE, Bus, COLLECTION, COMPONENT, Element, Failure, Reference, TEXT},
    page::Document,
    role,
    windows::Window,
};

/// AT-SPI's number for "on screen and not scrolled away".
const SHOWING: u32 = 25;

/// Texts longer than this are read around the part that shows.
const LONG_TEXT: i32 = 16 * 1024;

/// How much hidden text to read on both sides of the visible part, so a secret that is cut off
/// by the edge is still recognised.
const MARGIN: i32 = 1024;

/// Longer than any secret. Finding the lines of a longer text would stall the app.
const MOST_CHARACTERS: usize = 4096;

/// A canvas can show text that nobody describes. Together they make the window unreadable from
/// this share of the page on, or from this many pixels. That is a drawn document or a table, while
/// a chart in a page is usually smaller.
const LARGE_CANVAS: (f64, f64) = (0.25, 800.0 * 600.0);

/// Pages hide things in boxes of this many pixels or less.
const SPECK: f64 = 4.0;

/// Rows of text can't be closer together than this share of their height.
const CLOSEST_ROWS: f64 = 0.6;

/// More elements than any window shows. Reading them one by one would stall the app.
const MOST_ELEMENTS: usize = 20_000;

/// An app on the accessibility bus.
pub(super) struct App {
    pub root: Element,
    pub process: u32,
    toolkit: Option<Toolkit>,
    is_vs_code: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Toolkit {
    Chromium,
    /// Its positions leave out the borders and padding of everything around an element, so they
    /// drift further off the deeper the element sits.
    Gtk4,
    /// Its text editors are often wrong about where their text is. Some leave out how far they are
    /// scrolled, others put every paragraph on the first line.
    Qt,
    /// GTK 3, Firefox and GNOME Shell.
    Known,
    /// Nobody compared its positions with the screen.
    Unknown,
}

/// What one window shows.
#[derive(Clone, Default)]
pub(super) struct Contents {
    pub pieces: Vec<Piece>,
    pub page: Page,
    /// The web pages in the window, when they come from Chromium.
    pub documents: Vec<Document>,
    /// The window's top left corner in the units of those pages.
    pub origin: (f64, f64),
    /// The window with those pages, and where its app said it was when this reading began.
    pub window: Option<(Element, Rect)>,
    /// Whether the window shows text that its app doesn't describe, or describes wrongly.
    pub hides_text: bool,
}

/// Whether the window shows a web page, whose text comes later than that of the window around it.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) enum Page {
    #[default]
    None,
    /// A browser window without a page.
    Missing,
    Shown {
        document: OwnedObjectPath,
        has_text: bool,
    },
}

/// The text of one element.
#[derive(Clone)]
pub(super) struct Piece {
    pub element: Element,
    pub role: u32,
    pub text: String,
    /// On screen. Never larger than the window.
    pub frame: Rect,
    pub label: Option<String>,
    pub placement: Placement,
    /// Whether it comes from Chromium, whose pages can be wrong about where they show things.
    pub is_chromium: bool,
    /// How to find parts of the text on screen. `None` when the app can't say.
    pub locator: Option<Locator>,
}

impl Piece {
    /// Whether the text can be inside of the frame. Several lines behind an element as high as one
    /// are drawn elsewhere, as in VS Code. A higher one can be scrolled.
    pub fn fits_its_frame(&self) -> bool {
        const TWO_ROWS: f64 = 30.0;
        self.frame.h >= TWO_ROWS || self.text.lines().count() <= 2
    }
}

#[derive(Clone)]
pub(super) struct Locator {
    /// Where `text` starts in the element's whole text.
    start: i32,
    toolkit: Toolkit,
    placement: Placement,
    /// Text outside this doesn't show.
    pub clip: Rect,
}

impl Locator {
    /// Where the first letter at or after `from` in the text of a piece is, in the app's units.
    pub async fn first_letter(&self, bus: &Bus, piece: &Piece, from: usize) -> Option<Rect> {
        let rest = piece.text.get(from..)?;
        let before = &piece.text[..piece.text.len() - rest.trim_start().len()];
        let at = self.start.checked_add(self.toolkit.units().count(before))?;
        let place = character(bus, &piece.element, at).await.ok()?;
        place.is_usable().then_some(place)
    }

    /// Where the last letter in the text of a piece is, in the app's units.
    pub async fn last_letter(&self, bus: &Bus, piece: &Piece) -> Option<Rect> {
        let letters = self.toolkit.units().count(piece.text.trim_end());
        let at = self.start.checked_add(letters)?.checked_sub(1)?;
        let place = character(bus, &piece.element, at).await.ok()?;
        place.is_usable().then_some(place)
    }
}

/// What an app counts text positions in.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Units {
    Characters,
    Utf16,
}

impl Units {
    fn count(self, text: &str) -> i32 {
        let count = match self {
            Self::Characters => text.chars().count(),
            Self::Utf16 => text.encode_utf16().count(),
        };
        i32::try_from(count).unwrap_or(i32::MAX)
    }
}

/// Turns the positions an app reports into positions on the desktop.
///
/// It starts from where the X server has the window, because apps can be behind on that, and
/// some report everything in their own scaled units.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Placement {
    from: (f64, f64),
    to: (f64, f64),
    scale: f64,
}

impl Placement {
    /// `None` when the window the app describes isn't this one.
    fn new(described: &Rect, window: &Window) -> Option<Self> {
        let candidates = [window.inner, window.frame, window.outer];
        let same_size = candidates.iter().filter(|real| {
            (real.w - described.w).abs() <= 2.0 && (real.h - described.h).abs() <= 2.0
        });
        let distance = |real: &&Rect| (real.x - described.x).abs() + (real.y - described.y).abs();
        if let Some(real) = same_size.min_by(|a, b| distance(a).total_cmp(&distance(b))) {
            return Some(Self {
                from: (described.x, described.y),
                to: (real.x, real.y),
                scale: 1.0,
            });
        }
        candidates.iter().find_map(|real| {
            let scale = real.w / described.w;
            let near = |a: f64, b: f64| (a * scale - b).abs() <= scale + 1.0;
            let fits = (1.05..=4.0).contains(&scale)
                && near(described.h, real.h)
                && near(described.x, real.x)
                && near(described.y, real.y);
            fits.then_some(Self {
                from: (described.x, described.y),
                to: (real.x, real.y),
                scale,
            })
        })
    }

    /// The placement of web content inside a window with this one. Chromium reports its own
    /// buttons and fields in scaled units but the pages in screen pixels, starting from the
    /// window's place in scaled units.
    fn of_web_content(self) -> Self {
        Self {
            from: (self.from.0 * self.scale, self.from.1 * self.scale),
            to: self.to,
            scale: 1.0,
        }
    }

    /// Leaves everything where the app says it is.
    const AS_REPORTED: Self = Self {
        from: (0.0, 0.0),
        to: (0.0, 0.0),
        scale: 1.0,
    };

    /// Turns a position on the desktop into the one the app reports.
    pub fn undone(&self, place: &Rect) -> Rect {
        Rect::new(
            self.from.0 + (place.x - self.to.0) / self.scale,
            self.from.1 + (place.y - self.to.1) / self.scale,
            place.w / self.scale,
            place.h / self.scale,
        )
    }

    pub fn place(&self, rect: &Rect) -> Rect {
        let placed = Rect::new(
            self.to.0 + (rect.x - self.from.0) * self.scale,
            self.to.1 + (rect.y - self.from.1) * self.scale,
            rect.w * self.scale,
            rect.h * self.scale,
        );
        // Scaled units are rounded to whole numbers, which can cut off part of a letter.
        if self.scale == 1.0 {
            placed
        } else {
            placed.inflated(self.scale)
        }
    }
}

/// An element that is showing, in reading order.
#[derive(Clone)]
struct Found {
    element: Element,
    role: u32,
    placement: Placement,
}

/// A top-level window as the app describes it.
struct Described {
    element: Element,
    role: u32,
    name: String,
    extents: Rect,
}

impl App {
    pub async fn new(bus: &Bus, root: Element) -> Result<Self, Failure> {
        let process = bus.process(&root.app).await?;
        Ok(Self {
            root,
            process,
            toolkit: None,
            is_vs_code: is_vs_code(process),
        })
    }

    async fn toolkit(&mut self, bus: &Bus) -> Result<Toolkit, Failure> {
        if let Some(toolkit) = self.toolkit {
            return Ok(toolkit);
        }
        let name: String = bus
            .property(&self.root, "org.a11y.atspi.Application", "ToolkitName")
            .await?;
        let toolkit = match name.as_str() {
            "Chromium" => Toolkit::Chromium,
            "GTK" => Toolkit::Gtk4,
            "Qt" => Toolkit::Qt,
            "gtk" | "Gecko" | "clutter" => Toolkit::Known,
            _ => Toolkit::Unknown,
        };
        self.toolkit = Some(toolkit);
        Ok(toolkit)
    }

    /// Reads those of `windows` that belong to this app, given front to back. A window that is
    /// missing from the answer has no counterpart in what the app describes.
    pub async fn read(
        &mut self,
        bus: &Bus,
        windows: &[Window],
    ) -> Result<HashMap<WindowId, Contents>, Failure> {
        if windows.iter().any(|window| window.is_stage) && bus.shows_overview().await {
            return Ok(HashMap::new());
        }
        let mut hidden = HashMap::new();
        if self.is_vs_code {
            // Menus and tooltips are complete.
            let editors = windows.iter().filter(|window| window.is_managed);
            hidden.extend(editors.map(|window| (window.id, Contents::HIDDEN)));
        }
        let windows: Vec<Window> = windows
            .iter()
            .filter(|window| !hidden.contains_key(&window.id))
            .cloned()
            .collect();
        if windows.is_empty() {
            return Ok(hidden);
        }
        let windows = windows.as_slice();
        let toolkit = self.toolkit(bus).await?;
        let described = self.windows(bus, toolkit).await?;

        let mut matched = Vec::new();
        let mut unmatched = Vec::new();
        for window in windows {
            let counterparts = counterparts(&described, window);
            if counterparts.is_empty() {
                unmatched.push(window);
            }
            matched.extend(counterparts.into_iter().map(|(d, p)| (window, d, p)));
        }

        let lists = try_join_all(matched.iter().map(|(_, described, placement)| {
            showing(bus, toolkit, &described.element, *placement)
        }))
        .await?;

        // Some apps list an open menu both as its own window and as part of the window it
        // belongs to. It counts for the frontmost.
        let mut seen = HashSet::new();
        let mut read = HashMap::new();
        let mut parts = Vec::new();
        let mut elements = Vec::new();
        for ((window, described, placement), mut found) in matched.into_iter().zip(lists) {
            elements.push((described.element.clone(), described.extents));
            if found.is_empty() {
                // A tooltip can be a window with nothing inside.
                found.push(Found {
                    element: described.element.clone(),
                    role: described.role,
                    placement,
                });
            }
            found.retain(|found| seen.insert(found.element.clone()));
            parts.push((window, found));
        }
        let contents = parts
            .iter()
            .map(|(window, found)| contents(bus, toolkit, window, found));
        let contents = try_join_all(contents).await?;
        for (((window, _), contents), element) in parts.iter().zip(contents).zip(elements) {
            let entry: &mut Contents = read.entry(window.id).or_default();
            if !contents.documents.is_empty() {
                entry.window = Some(element);
            }
            entry.pieces.extend(contents.pieces);
            entry.documents.extend(contents.documents);
            entry.origin = contents.origin;
            entry.hides_text |= contents.hides_text;
            if entry.page == Page::None {
                entry.page = contents.page;
            }
        }
        self.read_popups(bus, windows, &parts, &mut read).await?;
        read.extend(hidden);
        Ok(read)
    }

    async fn windows(&self, bus: &Bus, toolkit: Toolkit) -> Result<Vec<Described>, Failure> {
        let children: Vec<Reference> = bus.call(&self.root, ACCESSIBLE, "GetChildren", &()).await?;
        let described = join_all(children.into_iter().filter_map(Element::new).map(
            async |element| {
                if toolkit == Toolkit::Chromium {
                    // Chromium builds the text of its pages only after a client asks for
                    // something that only assistive apps use. The answer itself is of no use.
                    let _: Result<HashMap<String, String>, _> =
                        bus.call(&element, ACCESSIBLE, "GetAttributes", &()).await;
                }
                let (extents, role, name) = join3(
                    extents(bus, &element, toolkit == Toolkit::Gtk4),
                    bus.call(&element, ACCESSIBLE, "GetRole", &()),
                    bus.property(&element, ACCESSIBLE, "Name"),
                )
                .await;
                Some(Described {
                    role: role.ok()?,
                    extents: extents.ok()?,
                    name: name.unwrap_or_default(),
                    element,
                })
            },
        ))
        .await;
        Ok(described.into_iter().flatten().collect())
    }

    /// Menus, tooltips and lists often have a window of their own on screen, while the app
    /// describes them as part of the window they belong to.
    async fn read_popups(
        &self,
        bus: &Bus,
        windows: &[Window],
        parts: &[(&Window, Vec<Found>)],
        read: &mut HashMap<WindowId, Contents>,
    ) -> Result<(), Failure> {
        let toolkit = self.toolkit.unwrap_or(Toolkit::Unknown);
        let popups: Vec<&Window> = windows
            .iter()
            .filter(|window| {
                read.get(&window.id)
                    .is_none_or(|contents| contents.pieces.is_empty())
            })
            .collect();
        // Without positions there is no telling which elements are in which window.
        if popups.is_empty() || toolkit == Toolkit::Gtk4 {
            return Ok(());
        }
        let candidates = parts
            .iter()
            .flat_map(|(_, found)| found)
            .filter(|found| role::is_popup(found.role) || role::is_choice(found.role));
        let candidates = join_all(candidates.map(async |found| {
            let extents = extents(bus, &found.element, false).await.ok()?;
            let usable = extents.is_usable().then_some(extents)?;
            Some((found, found.placement.place(&usable)))
        }))
        .await;
        let candidates: Vec<_> = candidates.into_iter().flatten().collect();

        for popup in popups {
            let same = |place: &Rect| {
                (place.x - popup.frame.x).abs() <= 2.0
                    && (place.y - popup.frame.y).abs() <= 2.0
                    && (place.w - popup.frame.w).abs() <= 2.0
                    && (place.h - popup.frame.h).abs() <= 2.0
            };
            let whole = candidates
                .iter()
                .find(|(found, place)| role::is_popup(found.role) && same(place));
            let inside = if let Some((whole, _)) = whole {
                let mut inside = showing(bus, toolkit, &whole.element, whole.placement).await?;
                if inside.is_empty() {
                    inside.push((*whole).clone());
                }
                inside
            } else {
                // The choices of a drop-down list, listed as part of the element that opens it.
                let area = popup.frame.inflated(1.0);
                let inside: Vec<_> = candidates
                    .iter()
                    .filter(|(found, place)| {
                        role::is_choice(found.role) && area.intersection(place) == Some(*place)
                    })
                    .collect();
                let height: f64 = inside.iter().map(|(_, place)| place.h).sum();
                // Most of it is something the app doesn't describe.
                if height < popup.frame.h / 2.0 {
                    continue;
                }
                inside.iter().map(|(found, _)| (*found).clone()).collect()
            };
            let contents = contents(bus, toolkit, popup, &inside).await?;
            let moved: HashSet<&Element> = inside.iter().map(|found| &found.element).collect();
            for contents in read.values_mut() {
                contents
                    .pieces
                    .retain(|piece| !moved.contains(&piece.element));
            }
            read.insert(popup.id, contents);
        }
        Ok(())
    }
}

/// Where a part of a piece sits on screen, one rectangle per line. Empty when that part is
/// scrolled out of view. `None` when the app can't say or the text is no longer the same.
pub(super) async fn locate(bus: &Bus, piece: &Piece, range: Range<usize>) -> Option<Vec<Rect>> {
    let (element, locator) = (&piece.element, piece.locator.as_ref()?);
    let before = piece.text.get(..range.start)?;
    let wanted = piece.text.get(range.clone())?;
    let units = locator.toolkit.units();
    let start = locator.start.checked_add(units.count(before))?;
    let end = start.checked_add(units.count(wanted))?;
    if start == end {
        return None;
    }
    // The app answers in order, so the text is checked after the positions were taken.
    let (whole, first, last, rows, text) = join5(
        extents_of(bus, element, start, end),
        character(bus, element, start),
        character(bus, element, end - 1),
        has_right_rows(bus, piece, range.start),
        bus.call::<String>(element, TEXT, "GetText", &(start, end)),
    )
    .await;
    if text.ok()? != wanted || !rows {
        return None;
    }
    let (whole, first, last) = (whole.ok()?, first.ok()?, last.ok()?);
    if locator.toolkit == Toolkit::Chromium {
        // It puts letters in the wrong places when a paragraph runs from right to left.
        let look: HashMap<String, String> = bus
            .call(element, TEXT, "GetDefaultAttributes", &())
            .await
            .ok()?;
        if look
            .get("direction")
            .is_none_or(|direction| direction != "lr")
        {
            return None;
        }
    }
    if !locator.toolkit.has_right_positions() {
        // Single-line fields are a few pixels off even when they find the same text.
        let is_single_line = locator.clip.h < 2.0 * first.h * locator.placement.scale;
        let proofs = join(
            is_at(bus, element, start, &first),
            is_at(bus, element, end - 1, &last),
        );
        if is_single_line || proofs.await != (true, true) {
            return None;
        }
    }
    // Some apps answer with a sliver for text they draw in a special way.
    let characters = wanted.chars().count() as f64;
    if whole.is_usable() && whole.w < 0.1 * first.h.min(whole.h) * characters {
        return None;
    }
    let one_line = [whole, first, last].iter().all(Rect::is_usable)
        && on_same_line(&first, &last)
        && whole.h <= 1.5 * first.h.max(last.h);
    let lines = if one_line {
        vec![whole.hull(&first).hull(&last)]
    } else {
        lines(bus, element, units, start, wanted).await?
    };
    Some(
        lines
            .iter()
            .filter_map(|line| locator.placement.place(line).intersection(&locator.clip))
            .collect(),
    )
}

/// Whether the rows around a letter are as far apart as rows can be. Some editors put their whole
/// text where only one line of it fits.
async fn has_right_rows(bus: &Bus, piece: &Piece, at: usize) -> bool {
    let Some(locator) = &piece.locator else {
        return true;
    };
    let mut start = 0;
    let rows = piece.text.split_inclusive('\n').map(|row| {
        let letters = start..start + row.len();
        start = letters.end;
        letters
    });
    let rows: Vec<Range<usize>> = rows
        .filter(|row| !piece.text[row.clone()].trim().is_empty())
        .collect();
    let own = rows
        .iter()
        .position(|row| row.end > at)
        .unwrap_or(rows.len());
    let near = &rows[own.saturating_sub(1)..rows.len().min(own + 2)];
    if near.len() < 2 {
        return true;
    }
    let places = join_all(
        near.iter()
            .map(|row| locator.first_letter(bus, piece, row.start)),
    )
    .await;
    let places: Vec<Rect> = places.into_iter().flatten().collect();
    places.windows(2).all(|pair| {
        let (a, b) = (&pair[0], &pair[1]);
        // Rows of vertical text are next to each other.
        (b.y - a.y).abs() >= CLOSEST_ROWS * a.h.min(b.h)
            || (b.x - a.x).abs() >= CLOSEST_ROWS * a.w.max(b.w)
    })
}

/// Whether the app finds this character at the place it gave for it.
async fn is_at(bus: &Bus, element: &Element, character: i32, place: &Rect) -> bool {
    let (x, y) = (place.x + place.w / 2.0, place.y + place.h / 2.0);
    let found: Result<i32, _> = bus
        .call(
            element,
            TEXT,
            "GetOffsetAtPoint",
            &(x as i32, y as i32, 0u32),
        )
        .await;
    place.is_usable() && found == Ok(character)
}

/// The app's own windows that can be this one. More than one when the app has several with the
/// same size and title. Then all of their text counts for this window, since any of them could be
/// the one that shows.
fn counterparts<'a>(
    described: &'a [Described],
    window: &Window,
) -> Vec<(&'a Described, Placement)> {
    if window.is_stage {
        // It reports a wrong size for itself, but not for what is on it.
        let all = described.iter();
        return all.map(|stage| (stage, Placement::AS_REPORTED)).collect();
    }
    let fitting = described
        .iter()
        .filter_map(|described| {
            let placement = Placement::new(&described.extents, window)?;
            let name = described.name.trim();
            let same_title = if name == window.title.trim() {
                2
            } else if !name.is_empty() && window.title.contains(name) {
                1
            } else {
                0
            };
            let same_place = placement.scale != 1.0
                || (placement.from.0 - placement.to.0).abs()
                    + (placement.from.1 - placement.to.1).abs()
                    <= 4.0;
            Some(((same_title, same_place), described, placement))
        })
        .collect::<Vec<_>>();
    let best = fitting.iter().map(|(score, ..)| *score).max();
    fitting
        .into_iter()
        .filter(|(score, ..)| Some(*score) == best)
        .map(|(_, described, placement)| (described, placement))
        .collect()
}

/// Where an element is on the screen, or in its window. GTK 4 only knows the latter.
pub(super) async fn extents(
    bus: &Bus,
    element: &Element,
    in_window: bool,
) -> Result<Rect, Failure> {
    let relative_to = u32::from(in_window);
    let ((x, y, w, h),): ((i32, i32, i32, i32),) = bus
        .call(element, COMPONENT, "GetExtents", &relative_to)
        .await?;
    Ok(rect(x, y, w, h))
}

fn rect(x: i32, y: i32, w: i32, h: i32) -> Rect {
    Rect::new(x.into(), y.into(), w.into(), h.into())
}

/// Every element of a window that is showing, in reading order.
async fn showing(
    bus: &Bus,
    toolkit: Toolkit,
    window: &Element,
    placement: Placement,
) -> Result<Vec<Found>, Failure> {
    // One call has the app search its own tree, which is far faster than visiting it from here.
    // `Cache.GetItems` would also be one call, but it leaves out most of the tree in practice.
    let rule = (
        [1i32 << SHOWING, 0].as_slice(),
        1i32, // all of these states
        HashMap::<&str, &str>::new(),
        1i32,
        [0i32; 5].as_slice(), // any role
        1i32,
        [""; 0].as_slice(), // any interface
        1i32,
        false,
    );
    let reading_order = 1u32;
    let no_limit = 0i32;
    let found: Result<Vec<Reference>, _> = bus
        .call(
            window,
            COLLECTION,
            "GetMatches",
            &(rule, reading_order, no_limit, true),
        )
        .await;
    match found {
        Ok(found) => {
            if found.len() > MOST_ELEMENTS {
                return Err(Failure::Broken);
            }
            let elements = found.into_iter().filter_map(Element::new);
            try_join_all(elements.map(async |element| {
                let role: u32 = bus.call(&element, ACCESSIBLE, "GetRole", &()).await?;
                // The element was removed since it was listed.
                if role == role::INVALID {
                    return Err(Failure::Refused);
                }
                let mut placement = placement;
                if toolkit == Toolkit::Chromium && placement.scale != 1.0 {
                    let attributes: HashMap<String, String> =
                        bus.call(&element, ACCESSIBLE, "GetAttributes", &()).await?;
                    // Its own buttons and fields have a class but no tag.
                    if attributes.contains_key("tag") || !attributes.contains_key("class") {
                        placement = placement.of_web_content();
                    }
                }
                Ok(Found {
                    element,
                    role,
                    placement,
                })
            }))
            .await
        }
        Err(Failure::Refused) => visit(bus, window, placement).await,
        Err(failure) => Err(failure),
    }
}

/// Visits a window's elements level by level, for toolkits that can't search their own tree.
async fn visit(bus: &Bus, window: &Element, placement: Placement) -> Result<Vec<Found>, Failure> {
    let mut elements = vec![window.clone()];
    // The number of each element's parent, and its role.
    let mut roles = Vec::new();
    let mut children_of: Vec<Vec<usize>> = Vec::new();
    while roles.len() < elements.len() {
        let level = roles.len()..elements.len();
        let answers = try_join_all(elements[level].iter().map(|element| {
            try_join3(
                bus.call::<u32>(element, ACCESSIBLE, "GetRole", &()),
                bus.call::<Vec<u32>>(element, ACCESSIBLE, "GetState", &()),
                bus.call::<Vec<Reference>>(element, ACCESSIBLE, "GetChildren", &()),
            )
        }))
        .await?;
        for (role, state, children) in answers {
            let is_showing = state.first().is_some_and(|bits| bits & (1 << SHOWING) != 0);
            let mut numbers = Vec::new();
            // Nothing inside a hidden element shows in these toolkits.
            if is_showing || roles.is_empty() {
                for child in children.into_iter().filter_map(Element::new) {
                    numbers.push(elements.len());
                    elements.push(child);
                }
            }
            if elements.len() > MOST_ELEMENTS {
                return Err(Failure::Broken);
            }
            roles.push((role, is_showing));
            children_of.push(numbers);
        }
    }

    let mut found = Vec::new();
    let mut next = vec![0];
    while let Some(number) = next.pop() {
        next.extend(children_of[number].iter().rev());
        let (role, is_showing) = roles[number];
        if is_showing && number != 0 {
            found.push(Found {
                element: elements[number].clone(),
                role,
                placement,
            });
        }
    }
    Ok(found)
}

/// What an element adds to the window's text.
enum Part {
    /// Text the app can place piece by piece. `start` is where it begins in the element.
    Text { start: i32, text: String },
    /// Only a name, such as that of a button.
    Name,
    /// Only other elements, in a box that can belong to an editor. It can have a name as well.
    Elements,
}

async fn contents(
    bus: &Bus,
    toolkit: Toolkit,
    window: &Window,
    found: &[Found],
) -> Result<Contents, Failure> {
    // Konsole, and every app with its terminal inside, describes the beginning of the history
    // whatever part of it shows.
    if toolkit == Toolkit::Qt && found.iter().any(|found| found.role == role::TERMINAL) {
        return Ok(Contents::HIDDEN);
    }
    let parts = found.iter().map(|found| part(bus, toolkit, window, found));
    let parts = try_join_all(parts).await?;
    let maybe_editors: Vec<&Found> = found
        .iter()
        .zip(&parts)
        .filter(|(found, part)| role::is_input(found.role) || matches!(part, Some(Part::Elements)))
        .map(|(found, _)| found)
        .collect();
    let read = found
        .iter()
        .zip(parts)
        .filter_map(|(found, part)| match part? {
            Part::Elements if !role::draws_its_name(found.role) => None,
            part => Some((found, part)),
        });
    let mut pieces = try_join_all(read.map(async |(found, part)| {
        let name = async {
            bus.property::<String>(&found.element, ACCESSIBLE, "Name")
                .await
                .unwrap_or_default()
        };
        let (frame, name) = join(placed(bus, toolkit, window, found), name).await;
        let Some(frame) = frame? else {
            return Ok::<_, Failure>(None);
        };
        let (start, text, is_name) = match part {
            Part::Text { start, text } => (start, text, false),
            Part::Name | Part::Elements if name.trim().is_empty() => return Ok(None),
            Part::Name | Part::Elements => (0, name.clone(), true),
        };
        let label = if role::is_input(found.role) {
            label(bus, &found.element, name).await
        } else {
            None
        };
        let clip = if role::scrolls_its_text(found.role) {
            frame
        } else {
            window.frame
        };
        Ok(Some((
            is_name,
            Piece {
                element: found.element.clone(),
                role: found.role,
                text,
                frame,
                label,
                placement: found.placement,
                is_chromium: toolkit == Toolkit::Chromium,
                locator: (!is_name && toolkit != Toolkit::Gtk4).then_some(Locator {
                    start,
                    toolkit,
                    placement: found.placement,
                    clip,
                }),
            },
        )))
    }))
    .await?
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();

    if toolkit == Toolkit::Chromium {
        // The chosen entry of a closed drop-down list claims a flatter place than it is drawn in.
        let lists = found.iter().filter(|found| found.role == role::COMBO_BOX);
        let lists = lists.map(async |list| {
            let frame = placed(bus, toolkit, window, list).await?;
            Ok::<_, Failure>(frame.map(|frame| (list, frame)))
        });
        let lists = try_join_all(lists).await?;
        for (_, piece) in &mut pieces {
            let list = lists.iter().flatten().find(|(_, frame)| {
                role::is_choice(piece.role) && contains_center(frame, &piece.frame)
            });
            if let Some((list, frame)) = list {
                piece.element = list.element.clone();
                piece.frame = piece.frame.hull(frame);
                piece.locator = None;
            }
        }
    }

    // Many names only repeat the text inside the element.
    let repeats = |outer: &Piece, word: &str| {
        pieces.iter().any(|(is_name, inner)| {
            let smaller = inner.frame.w * inner.frame.h < outer.frame.w * outer.frame.h;
            (!is_name || smaller)
                && contains_center(&outer.frame, &inner.frame)
                && inner.text.contains(word)
        })
    };
    let pieces: Vec<Piece> = pieces
        .iter()
        .filter(|(is_name, piece)| {
            !is_name
                || !piece
                    .text
                    .split_whitespace()
                    .all(|word| repeats(piece, word))
        })
        .map(|(_, piece)| piece.clone())
        .collect();
    let documents = documents(bus, toolkit, window, found).await?;
    let page = page(toolkit, window, &documents, &pieces);
    let hides_text = draws_on_canvas(bus, toolkit, window, found, &documents).await?
        || toolkit == Toolkit::Chromium && shows_editor(bus, &maybe_editors, &documents).await;
    if let Some(text) = pieces.iter().find(|piece| piece.role == role::STATIC) {
        // Chromium works out where the letters of its pages are only after a client asks for
        // one, and gives wrong places until then. Asking here gets that done while the page is
        // still warming up.
        let _ = character(bus, &text.element, 0).await;
    }
    let web = found.iter().find(|found| found.role == role::DOCUMENT_WEB);
    let origin = web.map(|web| web.placement.undone(&window.inner));
    let is_checked = toolkit == Toolkit::Chromium;
    let documents = documents.into_iter().filter(|_| is_checked);
    let documents = documents.map(|(found, frame)| Document {
        element: found.element.clone(),
        frame: found.placement.undone(&frame),
    });
    Ok(Contents {
        pieces,
        page,
        documents: documents.collect(),
        origin: origin.map_or((0.0, 0.0), |origin| (origin.x, origin.y)),
        window: None,
        hides_text,
    })
}

impl Contents {
    const HIDDEN: Self = Self {
        pieces: Vec::new(),
        page: Page::None,
        documents: Vec::new(),
        origin: (0.0, 0.0),
        window: None,
        hides_text: true,
    };
}

/// Whether the process is VS Code or one of the editors made from it, going by the files it comes
/// with. They hide the lines of the open file from everyone who asks.
fn is_vs_code(process: u32) -> bool {
    let process = PathBuf::from(format!("/proc/{process}"));
    let Ok(program) = fs::read_link(process.join("exe")) else {
        return false;
    };
    // Some distributions run it with a shared Electron. Then the first argument is its start file.
    let arguments = fs::read(process.join("cmdline")).unwrap_or_default();
    let script = arguments
        .split(|&byte| byte == 0)
        .skip(1)
        .find(|a| !a.starts_with(b"-"));
    let script = script.map(|script| PathBuf::from(String::from_utf8_lossy(script).into_owned()));
    let folders = [
        program.parent().map(|folder| folder.join("resources/app")),
        script.as_deref().and_then(Path::parent).map(Path::to_owned),
        script,
    ];
    // A sandboxed app has files of its own.
    let root = process.join("root");
    folders
        .into_iter()
        .flatten()
        .filter(|folder| folder.is_absolute())
        .any(|folder| {
            let editor = folder.join("out/vs");
            let inside = editor.strip_prefix("/").map(|editor| root.join(editor));
            editor.is_dir() || inside.is_ok_and(|editor| editor.is_dir())
        })
}

/// Whether so much of the window is drawn on canvases that text can be missing.
async fn draws_on_canvas(
    bus: &Bus,
    toolkit: Toolkit,
    window: &Window,
    found: &[Found],
    documents: &[(&Found, Rect)],
) -> Result<bool, Failure> {
    let canvases = found.iter().filter(|found| found.role == role::CANVAS);
    let canvases = canvases.map(|canvas| placed(bus, toolkit, window, canvas));
    let mut canvases: Vec<Rect> = try_join_all(canvases)
        .await?
        .into_iter()
        .flatten()
        .collect();
    // Some pages stack several, one for the text and one for the selection.
    let mut seen = Vec::new();
    canvases.retain(|canvas| {
        let is_new = !seen.contains(canvas);
        seen.push(*canvas);
        is_new
    });
    let area = |rect: &Rect| rect.w * rect.h;
    let drawn: f64 = canvases.iter().map(area).sum();
    let page = documents
        .iter()
        .map(|(_, frame)| area(frame))
        .fold(0.0, f64::max);
    let page = if page > 0.0 {
        page
    } else {
        area(&window.frame)
    };
    Ok(drawn >= LARGE_CANVAS.0 * page || drawn > LARGE_CANVAS.1)
}

/// Whether Monaco, the editor of VS Code, or the terminal xterm.js shows. They are part of many web
/// pages and apps, and hide the lines they paint from everyone who asks.
///
/// Their input fields alone don't tell, because those are out of view while the cursor is. So the
/// elements around the text count as well. Chromium says whether those show, except in a tiny box,
/// which it doesn't say cuts off what is inside. It does say that about the input field.
///
/// Monaco's newer input field, `native-edit-context`, is left out. It has no width, and Chromium
/// says that such an element shows even when it is far below the window.
async fn shows_editor(bus: &Bus, candidates: &[&Found], documents: &[(&Found, Rect)]) -> bool {
    let classes = join_all(candidates.iter().map(async |found| {
        let attributes: HashMap<String, String> = bus
            .call(&found.element, ACCESSIBLE, "GetAttributes", &())
            .await
            .unwrap_or_default();
        attributes.get("class").cloned().unwrap_or_default()
    }))
    .await;
    let has = |classes: &str, names: [&str; 2]| {
        let mut classes = classes.split_whitespace();
        classes.any(|class| names.contains(&class))
    };
    let mut fields = classes.iter();
    if fields.any(|own| has(own, ["monaco-mouse-cursor-text", "xterm-helper-textarea"])) {
        return true;
    }
    let editors = candidates.iter().zip(&classes);
    let editors = editors.filter(|(_, own)| has(own, ["monaco-editor", "xterm"]));
    let hidden = join_all(editors.map(|(found, _)| is_in_speck(bus, &found.element, documents)));
    hidden.await.contains(&false)
}

/// Whether an element of a page is inside a tiny box.
async fn is_in_speck(bus: &Bus, element: &Element, documents: &[(&Found, Rect)]) -> bool {
    const DEEPEST: usize = 256;
    let mut at = element.clone();
    for _ in 0..DEEPEST {
        let parent = bus.property::<Reference>(&at, ACCESSIBLE, "Parent");
        let (frame, parent) = join(extents(bus, &at, false), parent).await;
        // One without a size may not cut off what is inside.
        if frame.is_ok_and(|frame| frame.is_usable() && frame.w <= SPECK && frame.h <= SPECK) {
            return true;
        }
        let is_page = documents.iter().any(|(page, _)| page.element == at);
        match parent.ok().and_then(Element::new) {
            Some(parent) if !is_page => at = parent,
            _ => break,
        }
    }
    false
}

impl Toolkit {
    fn units(self) -> Units {
        if self == Self::Qt {
            Units::Utf16
        } else {
            Units::Characters
        }
    }

    /// Whether the places it reports for its text matched the screen when compared.
    fn has_right_positions(self) -> bool {
        matches!(self, Self::Chromium | Self::Known)
    }
}

/// `None` when the element has nothing to read that its children don't have as well.
async fn part(
    bus: &Bus,
    toolkit: Toolkit,
    window: &Window,
    found: &Found,
) -> Result<Option<Part>, Failure> {
    if found.role == role::PASSWORD_TEXT {
        // All of it gets covered. Some apps say how long it is but refuse to tell the text.
        return Ok(Some(Part::Text {
            start: 0,
            text: String::new(),
        }));
    }
    let element = &found.element;
    let units = toolkit.units();
    let named = role::draws_its_name(found.role);
    // Asking every element is slow in these toolkits, and their groups have no text.
    let grouping = matches!(toolkit, Toolkit::Gtk4 | Toolkit::Qt)
        && !named
        && !role::is_input(found.role)
        && found.role != role::TERMINAL;
    let length = if grouping {
        Err(Failure::Refused)
    } else {
        bus.property::<i32>(element, TEXT, "CharacterCount").await
    };
    let text = match length {
        Ok(length) if length > 0 => {
            // Gecko refuses an end that lies after the last character.
            let end = length.min(LONG_TEXT);
            let text: String = bus.call(element, TEXT, "GetText", &(0i32, end)).await?;
            if units.count(&text) != end {
                // It changed between the two answers.
                return Err(Failure::Refused);
            }
            Some((text, length))
        }
        Ok(_) | Err(Failure::Refused) => None,
        Err(failure) => return Err(failure),
    };
    let holds_elements = text.is_some() && role::is_plain(found.role);
    let Some((text, length)) = text.filter(|(text, length)| has_words(text) || *length > LONG_TEXT)
    else {
        let part = if holds_elements {
            Part::Elements
        } else {
            Part::Name
        };
        return Ok((holds_elements || named).then_some(part));
    };
    if toolkit == Toolkit::Chromium && found.role != role::STATIC && !role::is_input(found.role) {
        // Chromium joins the text of an element's children into the text of the element, even
        // of those that don't show. The children are listed on their own.
        let children: i32 = bus.property(element, ACCESSIBLE, "ChildCount").await?;
        if children > 0 {
            return Ok(None);
        }
    }
    if length <= LONG_TEXT {
        return Ok(Some(Part::Text { start: 0, text }));
    }
    let (start, end) = if toolkit.has_right_positions() {
        visible_part(bus, window, found, length).await
    } else {
        (0, length)
    };
    let text: String = bus.call(element, TEXT, "GetText", &(start, end)).await?;
    if units.count(&text) != end - start {
        // It changed while being read.
        return Err(Failure::Refused);
    }
    Ok(has_words(&text).then_some(Part::Text { start, text }))
}

/// The part of a long text that shows, with some more on both sides. All of it when the app
/// can't say where its characters are.
async fn visible_part(bus: &Bus, window: &Window, found: &Found, total: i32) -> (i32, i32) {
    let everything = (0, total);
    let Ok(frame) = extents(bus, &found.element, false).await else {
        return everything;
    };
    let Some(view) = found.placement.place(&frame).intersection(&window.frame) else {
        return everything;
    };
    let above = first_character(bus, found, total, |place| place.bottom() > view.y);
    let below = first_character(bus, found, total, |place| place.y >= view.bottom());
    match join(above, below).await {
        (Some(first), Some(last)) if first <= last => (
            first.saturating_sub(MARGIN).max(0),
            last.saturating_add(MARGIN).min(total),
        ),
        _ => everything,
    }
}

/// The first character for which `is_past` holds, given that it holds for all that follow. Asks
/// for several characters at a time, since each answer takes as long as many together.
async fn first_character(
    bus: &Bus,
    found: &Found,
    total: i32,
    is_past: impl Fn(&Rect) -> bool,
) -> Option<i32> {
    const AT_ONCE: i32 = 32;
    let (mut low, mut high) = (0, total);
    while low < high {
        let step = ((high - low) / AT_ONCE).max(1);
        let asked: Vec<i32> = (low..high).step_by(step.unsigned_abs() as usize).collect();
        let places = asked.iter().map(|&at| character(bus, &found.element, at));
        let places = join_all(places).await;
        let mut past = None;
        for (&at, place) in asked.iter().zip(&places) {
            // The end of a line can have no width, but every character has a height.
            let place = place.as_ref().ok().filter(|place| place.h > 0.0)?;
            if is_past(&found.placement.place(place)) {
                past = Some(at);
                break;
            }
            low = at + 1;
        }
        match past {
            Some(at) => high = at,
            None if step == 1 => break,
            None => {}
        }
    }
    Some(low)
}

pub(super) async fn character(bus: &Bus, element: &Element, at: i32) -> Result<Rect, Failure> {
    let (x, y, w, h) = bus
        .call(element, TEXT, "GetCharacterExtents", &(at, 0u32))
        .await?;
    Ok(rect(x, y, w, h))
}

/// Whether there is anything to read. U+FFFC stands for a child element inside a text.
fn has_words(text: &str) -> bool {
    text.chars().any(|c| !c.is_whitespace() && c != '\u{fffc}')
}

fn contains_center(outside: &Rect, inside: &Rect) -> bool {
    let (x, y) = (inside.x + inside.w / 2.0, inside.y + inside.h / 2.0);
    (outside.x..=outside.right()).contains(&x) && (outside.y..=outside.bottom()).contains(&y)
}

/// Where an element shows on screen, or `None` when it is outside the window. An element that
/// doesn't know its place gets that of the closest element around it that does.
async fn placed(
    bus: &Bus,
    toolkit: Toolkit,
    window: &Window,
    found: &Found,
) -> Result<Option<Rect>, Failure> {
    if toolkit == Toolkit::Gtk4 {
        return Ok(Some(window.frame));
    }
    let mut at = found.element.clone();
    for _ in 0..4 {
        match extents(bus, &at, false).await {
            Ok(rect) if rect.is_usable() => {
                return Ok(found.placement.place(&rect).intersection(&window.frame));
            }
            Ok(_) | Err(Failure::Refused) => {}
            Err(failure) => return Err(failure),
        }
        let parent: Reference = bus.property(&at, ACCESSIBLE, "Parent").await?;
        match Element::new(parent) {
            Some(parent) => at = parent,
            None => break,
        }
    }
    Ok(Some(window.frame))
}

/// What the app calls an input: its own name, or the text of the label that belongs to it.
async fn label(bus: &Bus, element: &Element, name: String) -> Option<String> {
    const LABELLED_BY: u32 = 2;
    if has_words(&name) {
        return Some(name);
    }
    let relations: Vec<(u32, Vec<Reference>)> = bus
        .call(element, ACCESSIBLE, "GetRelationSet", &())
        .await
        .ok()?;
    let label = relations
        .into_iter()
        .find(|(kind, _)| *kind == LABELLED_BY)
        .and_then(|(_, labels)| Element::new(labels.into_iter().next()?))?;
    let name: String = bus.property(&label, ACCESSIBLE, "Name").await.ok()?;
    has_words(&name).then_some(name)
}

/// The web pages in the window and where they show, outer ones first.
async fn documents<'a>(
    bus: &Bus,
    toolkit: Toolkit,
    window: &Window,
    found: &'a [Found],
) -> Result<Vec<(&'a Found, Rect)>, Failure> {
    let documents = found
        .iter()
        .filter(|found| found.role == role::DOCUMENT_WEB);
    try_join_all(documents.map(async |found| {
        let frame = placed(bus, toolkit, window, found).await?;
        Ok((found, frame.unwrap_or_default()))
    }))
    .await
}

fn page(toolkit: Toolkit, window: &Window, documents: &[(&Found, Rect)], pieces: &[Piece]) -> Page {
    // Pages inside the page and docked tools are smaller. The first one wins a tie, because an
    // outer page is listed before the ones inside it.
    let area = |frame: &Rect| frame.w * frame.h;
    let largest = documents
        .iter()
        .rev()
        .max_by(|a, b| area(&a.1).total_cmp(&area(&b.1)));
    match largest {
        Some((document, frame)) => Page::Shown {
            document: document.element.path.clone(),
            has_text: pieces
                .iter()
                .any(|piece| contains_center(frame, &piece.frame)),
        },
        None if toolkit == Toolkit::Chromium && window.is_managed => Page::Missing,
        None => Page::None,
    }
}

async fn extents_of(bus: &Bus, element: &Element, start: i32, end: i32) -> Result<Rect, Failure> {
    let (x, y, w, h) = bus
        .call(element, TEXT, "GetRangeExtents", &(start, end, 0u32))
        .await?;
    Ok(rect(x, y, w, h))
}

/// The lines that `wanted` is wrapped over. An app answers a range with one rectangle around all
/// of its lines, so this puts them together from the single characters.
async fn lines(
    bus: &Bus,
    element: &Element,
    units: Units,
    start: i32,
    wanted: &str,
) -> Option<Vec<Rect>> {
    let mut at = start;
    let characters: Vec<_> = wanted
        .char_indices()
        .map(|(index, character)| {
            let from = at;
            at += units.count(&wanted[index..index + character.len_utf8()]);
            (character, from, at)
        })
        .collect();
    if characters.len() > MOST_CHARACTERS {
        return None;
    }
    let (places, text) = join(
        join_all(
            characters
                .iter()
                .map(|&(_, from, to)| extents_of(bus, element, from, to)),
        ),
        bus.call::<String>(element, TEXT, "GetText", &(start, at)),
    )
    .await;
    if text.ok()? != wanted {
        return None;
    }
    let mut lines: Vec<Rect> = Vec::new();
    for ((character, ..), place) in characters.iter().zip(places) {
        let place = place.ok()?;
        if !place.is_usable() {
            // Line breaks and joined characters take no room of their own.
            if character.is_whitespace() || (place.w == 0.0 && place.h > 0.0) {
                continue;
            }
            return None;
        }
        match lines.last_mut() {
            Some(line) if on_same_line(line, &place) => *line = line.hull(&place),
            _ => lines.push(place),
        }
    }
    (!lines.is_empty()).then_some(lines)
}

fn on_same_line(a: &Rect, b: &Rect) -> bool {
    let shared = a.bottom().min(b.bottom()) - a.y.max(b.y);
    shared > 0.5 * a.h.min(b.h)
}
