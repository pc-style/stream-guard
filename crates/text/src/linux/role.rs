//! AT-SPI's numbers for the kinds of elements that matter here.

pub(super) const INVALID: u32 = 0;
pub(super) const CANVAS: u32 = 6;
pub(super) const COMBO_BOX: u32 = 11;
pub(super) const PASSWORD_TEXT: u32 = 40;
pub(super) const TERMINAL: u32 = 60;
pub(super) const DOCUMENT_WEB: u32 = 95;
/// A stretch of text in a web page.
pub(super) const STATIC: u32 = 116;

const ALERT: u32 = 2;
const CHECK_BOX: u32 = 7;
const CHECK_MENU_ITEM: u32 = 8;
const DESKTOP_FRAME: u32 = 14;
const DIALOG: u32 = 16;
const FILLER: u32 = 20;
const FRAME: u32 = 23;
const GLASS_PANE: u32 = 24;
const HTML_CONTAINER: u32 = 25;
const INTERNAL_FRAME: u32 = 28;
const LAYERED_PANE: u32 = 30;
const LIST: u32 = 31;
const LIST_ITEM: u32 = 32;
const MENU: u32 = 33;
const MENU_BAR: u32 = 34;
const MENU_ITEM: u32 = 35;
const OPTION_PANE: u32 = 36;
const PAGE_TAB_LIST: u32 = 38;
const PANEL: u32 = 39;
const POPUP_MENU: u32 = 41;
const RADIO_BUTTON: u32 = 44;
const RADIO_MENU_ITEM: u32 = 45;
const ROOT_PANE: u32 = 46;
const SCROLL_BAR: u32 = 48;
const SCROLL_PANE: u32 = 49;
const SEPARATOR: u32 = 50;
const SLIDER: u32 = 51;
const SPIN_BUTTON: u32 = 52;
const SPLIT_PANE: u32 = 53;
const TABLE: u32 = 55;
const TEXT: u32 = 61;
const TOOL_BAR: u32 = 63;
const TOOL_TIP: u32 = 64;
const TREE: u32 = 65;
const TREE_TABLE: u32 = 66;
const VIEWPORT: u32 = 68;
const WINDOW: u32 = 69;
const APPLICATION: u32 = 75;
const AUTOCOMPLETE: u32 = 76;
const EDITBAR: u32 = 77;
const ENTRY: u32 = 79;
const DOCUMENT_FRAME: u32 = 82;
const SECTION: u32 = 85;
const FORM: u32 = 87;
const TABLE_ROW: u32 = 90;
const TREE_ITEM: u32 = 91;
const DOCUMENT_SPREADSHEET: u32 = 92;
const DOCUMENT_PRESENTATION: u32 = 93;
const DOCUMENT_TEXT: u32 = 94;
const DOCUMENT_EMAIL: u32 = 96;
const LIST_BOX: u32 = 98;
const GROUPING: u32 = 99;
const NOTIFICATION: u32 = 101;
const ARTICLE: u32 = 109;
const LANDMARK: u32 = 110;

/// Whether the element's name is drawn inside it, as on buttons and tabs. The names of windows,
/// groups and inputs only describe them.
pub(super) fn draws_its_name(role: u32) -> bool {
    !matches!(
        role,
        ALERT
            | APPLICATION
            | ARTICLE
            | DESKTOP_FRAME
            | DIALOG
            | DOCUMENT_EMAIL
            | DOCUMENT_FRAME
            | DOCUMENT_PRESENTATION
            | DOCUMENT_SPREADSHEET
            | DOCUMENT_TEXT
            | DOCUMENT_WEB
            | FILLER
            | FORM
            | FRAME
            | GLASS_PANE
            | GROUPING
            | HTML_CONTAINER
            | INTERNAL_FRAME
            | LANDMARK
            | LAYERED_PANE
            | LIST
            | LIST_BOX
            | MENU_BAR
            | OPTION_PANE
            | PAGE_TAB_LIST
            | PANEL
            | ROOT_PANE
            | SCROLL_BAR
            | SCROLL_PANE
            | SECTION
            | SEPARATOR
            | SLIDER
            | SPLIT_PANE
            | TABLE
            | TOOL_BAR
            | TREE
            | TREE_TABLE
            | VIEWPORT
            | WINDOW
    ) && !is_input(role)
        || role == COMBO_BOX
}

/// Whether the user types into it, so its name says what it is for.
pub(super) fn is_input(role: u32) -> bool {
    matches!(
        role,
        AUTOCOMPLETE | COMBO_BOX | EDITBAR | ENTRY | PASSWORD_TEXT | SPIN_BUTTON | TEXT
    )
}

/// Whether Chromium gives this role to any box in a page, or to one that a page calls code. The
/// latter counts as text.
pub(super) fn is_plain(role: u32) -> bool {
    matches!(role, SECTION | STATIC)
}

/// Whether Chromium gives the element the text of its label as its name, while the label itself is
/// missing.
pub(super) fn is_labelled_beside(role: u32) -> bool {
    matches!(role, CHECK_BOX | RADIO_BUTTON)
}

/// Whether the element is a window onto its text, which can be longer than what shows.
pub(super) fn scrolls_its_text(role: u32) -> bool {
    is_input(role) || role == TERMINAL
}

/// Whether the element can have a window of its own on screen.
pub(super) fn is_popup(role: u32) -> bool {
    matches!(
        role,
        ALERT
            | DIALOG
            | LIST
            | LIST_BOX
            | MENU
            | NOTIFICATION
            | PANEL
            | POPUP_MENU
            | TOOL_TIP
            | TREE
            | TREE_TABLE
            | WINDOW
    )
}

/// Whether the element is one of the choices in a menu or list.
pub(super) fn is_choice(role: u32) -> bool {
    matches!(
        role,
        CHECK_MENU_ITEM | LIST_ITEM | MENU | MENU_ITEM | RADIO_MENU_ITEM | TABLE_ROW | TREE_ITEM
    )
}
