//! Calls to other apps through the accessibility interface.

use std::{
    ffi::{CStr, c_char, c_void},
    mem, process, ptr,
    ptr::NonNull,
    sync::LazyLock,
    time::{Duration, Instant},
};

use objc2_application_services::{
    AXCopyMultipleAttributeOptions, AXError, AXUIElement, AXValue, AXValueType,
};
use objc2_core_foundation::{
    CFArray, CFAttributedString, CFBoolean, CFDictionary, CFNull, CFNumber, CFRange, CFRetained,
    CFString, CFType, CGPoint, CGRect, CGSize, Type,
};
use pii_guard_core::{Rect, Unreadable};

/// Longer than anything a window shows, in UTF-16 units.
const LONGEST_TEXT: usize = 1 << 20;

/// Less time than this isn't worth a call. Zero would even mean the system's own six seconds.
const SHORTEST_CALL: Duration = Duration::from_millis(1);

/// Why an app gave no answer that can be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Stop {
    /// The element no longer exists.
    Gone,
    /// Something inside the element went away while it was being read.
    Changed,
    TimedOut,
    /// The app paints text that it doesn't describe.
    Undescribed,
    /// The element is part of this process.
    Ours,
    Failed,
}

impl From<Stop> for Unreadable {
    fn from(stop: Stop) -> Self {
        match stop {
            Stop::TimedOut => Self::TimedOut,
            Stop::Undescribed => Self::NoText,
            Stop::Gone | Stop::Changed | Stop::Ours | Stop::Failed => Self::Failed,
        }
    }
}

/// How long calls may take.
#[derive(Clone, Copy, Debug)]
pub(super) struct Limits {
    pub(super) deadline: Instant,
    /// The most that one call may take, so that a part that hangs leaves time for the rest.
    pub(super) call: Duration,
}

/// Attributes that are asked for together, in one call.
pub(super) struct Names(CFRetained<CFArray<CFString>>);

// SAFETY: the array and its strings never change after they are made, and Core Foundation counts
// references atomically.
unsafe impl Send for Names {}
// SAFETY: as above.
unsafe impl Sync for Names {}

impl Names {
    pub(super) fn new(names: &[&'static str]) -> Self {
        let names: Vec<_> = names
            .iter()
            .map(|name| CFString::from_static_str(name))
            .collect();
        Self(CFArray::from_retained_objects(&names))
    }
}

/// An element of another app's interface.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) struct Element(CFRetained<AXUIElement>);

// SAFETY: an element is a process ID and a token, which never change, and Core Foundation counts
// references atomically. The timeout is the only part that changes. Only one thread at a time uses
// an element: the reader lends each app to one thread, and waits for all of them to end.
unsafe impl Send for Element {}

impl Element {
    pub(super) fn application(pid: i32) -> Self {
        // SAFETY: any number is allowed. Calls to a process that doesn't exist return an error.
        Self(unsafe { AXUIElement::new_application(pid) })
    }

    /// What any app shows at a point. No window of this process may be there, because the system
    /// would ask this process on this thread.
    pub(super) fn on_screen(x: f64, y: f64, limits: Limits) -> Result<Option<Self>, Stop> {
        // SAFETY: has no requirements.
        let screen = Self(unsafe { AXUIElement::new_system_wide() });
        let found = screen.at(x, y, limits);
        // SAFETY: as in `call`. For this element, the timeout is the one of the whole process, and
        // zero sets it back to what the system chose. All other calls set their own.
        unsafe { screen.0.set_messaging_timeout(0.0) };
        found
    }

    /// The process that answers for this element. Parts of a window can belong to others, such as
    /// the pages in Safari. Asks nobody.
    pub(super) fn pid(&self) -> Option<i32> {
        let mut pid = 0;
        // SAFETY: `pid` is valid for the write.
        let error = unsafe { self.0.pid(NonNull::from(&mut pid)) };
        (error == AXError::Success).then_some(pid)
    }

    /// Makes one call, and sorts out the errors that say nothing about what was asked for.
    fn call(
        &self,
        limits: Limits,
        send: impl FnOnce(&AXUIElement) -> AXError,
    ) -> Result<AXError, Stop> {
        // The system answers such a call by running this process's interface code on this thread,
        // which only the main thread may do.
        if self.pid().and_then(|pid| u32::try_from(pid).ok()) == Some(process::id()) {
            return Err(Stop::Ours);
        }
        let started = Instant::now();
        let left = limits.deadline.saturating_duration_since(started);
        let patience = left.min(limits.call);
        if patience < SHORTEST_CALL {
            return Err(Stop::TimedOut);
        }
        // SAFETY: only stores the number in the element, which no other thread is using.
        unsafe { self.0.set_messaging_timeout(patience.as_secs_f32()) };
        match send(&self.0) {
            AXError::InvalidUIElement => Err(Stop::Gone),
            // Also what an app that has just quit answers, but at once.
            AXError::CannotComplete if started.elapsed() >= patience.mul_f32(0.9) => {
                Err(Stop::TimedOut)
            }
            AXError::CannotComplete | AXError::APIDisabled => Err(Stop::Failed),
            error => Ok(error),
        }
    }

    /// Asks for several attributes at once.
    pub(super) fn get_all(&self, names: &Names, limits: Limits) -> Result<Values, Stop> {
        let mut values = ptr::null();
        let error = self.call(limits, |element| {
            // SAFETY: the names are strings, and `values` is valid for the write.
            unsafe {
                element.copy_multiple_attribute_values(
                    names.0.as_ref(),
                    AXCopyMultipleAttributeOptions(0),
                    NonNull::from(&mut values),
                )
            }
        })?;
        // SAFETY: the call hands over a reference to a new array, or null.
        let values = unsafe { owned(values, error) }.ok_or(Stop::Failed)?;
        let values = items(&values);
        if values.len() != names.0.len() {
            return Err(Stop::Failed);
        }
        Ok(Values(values))
    }

    /// Asks for one attribute. `None` when the element doesn't have it.
    pub(super) fn get(
        &self,
        name: &'static str,
        limits: Limits,
    ) -> Result<Option<CFRetained<CFType>>, Stop> {
        let name = CFString::from_static_str(name);
        let mut value = ptr::null();
        let error = self.call(limits, |element| {
            // SAFETY: `value` is valid for the write.
            unsafe { element.copy_attribute_value(&name, NonNull::from(&mut value)) }
        })?;
        // SAFETY: the call hands over a reference to the value, or null.
        Ok(unsafe { owned(value, error) })
    }

    /// Asks for an attribute that needs to know more, such as which range of text is meant.
    pub(super) fn ask(
        &self,
        name: &'static str,
        about: &CFType,
        limits: Limits,
    ) -> Result<Option<CFRetained<CFType>>, Stop> {
        let name = CFString::from_static_str(name);
        let mut value = ptr::null();
        let error = self.call(limits, |element| {
            // SAFETY: `about` is a valid object, and an app that expects another type refuses it.
            // `value` is valid for the write.
            unsafe {
                element.copy_parameterized_attribute_value(&name, about, NonNull::from(&mut value))
            }
        })?;
        // SAFETY: the call hands over a reference to the value, or null.
        Ok(unsafe { owned(value, error) })
    }

    /// Switches something on or off in the app.
    pub(super) fn set(&self, name: &'static str, on: bool, limits: Limits) -> Result<(), Stop> {
        let name = CFString::from_static_str(name);
        self.call(limits, |element| {
            // SAFETY: both are valid objects, and an app that expects another type refuses them.
            unsafe { element.set_attribute_value(&name, CFBoolean::new(on)) }
        })
        .map(drop)
    }

    /// The elements inside this one. An app that fails to say is an error, because leaving them
    /// out would lose text.
    pub(super) fn children(&self, limits: Limits) -> Result<Vec<Self>, Stop> {
        static CHILDREN: LazyLock<Names> = LazyLock::new(|| Names::new(&["AXChildren"]));
        self.get_all(&CHILDREN, limits)?.children(0)
    }

    /// What this app shows at a point.
    pub(super) fn at(&self, x: f64, y: f64, limits: Limits) -> Result<Option<Self>, Stop> {
        let mut found = ptr::null();
        let error = self.call(limits, |element| {
            // SAFETY: `found` is valid for the write.
            unsafe {
                element.copy_element_at_position(x as f32, y as f32, NonNull::from(&mut found))
            }
        })?;
        // SAFETY: the call hands over a reference to the element, or null.
        Ok(unsafe { owned(found, error) }.map(Self))
    }

    /// The window server's number for the window that holds this element.
    pub(super) fn window_id(&self, limits: Limits) -> Result<Option<u32>, Stop> {
        type GetWindow = unsafe extern "C-unwind" fn(&AXUIElement, NonNull<u32>) -> AXError;
        static GET_WINDOW: LazyLock<Option<GetWindow>> = LazyLock::new(|| {
            let function = private_function(c"_AXUIElementGetWindow")?;
            // SAFETY: the function takes an element and a pointer to a window ID, and returns an
            // error code. Window managers have used it that way for many versions of macOS.
            Some(unsafe { mem::transmute::<NonNull<c_void>, GetWindow>(function) })
        });
        let Some(get_window) = *GET_WINDOW else {
            return Ok(None);
        };
        let mut id = 0;
        // SAFETY: `id` is valid for the write.
        let error = self.call(limits, |e| unsafe { get_window(e, NonNull::from(&mut id)) })?;
        Ok((error == AXError::Success && id != 0).then_some(id))
    }

    /// The rectangle around a range of the element's text, counted in UTF-16 units.
    pub(super) fn bounds(
        &self,
        start: usize,
        end: usize,
        limits: Limits,
    ) -> Result<Option<Rect>, Stop> {
        let Some(range) = range_value(start, end) else {
            return Ok(None);
        };
        Ok(self
            .ask("AXBoundsForRange", &range, limits)?
            .and_then(|value| unpack(&value, AXValueType::CGRect, CGRect::ZERO))
            .map(|r| Rect::new(r.origin.x, r.origin.y, r.size.width, r.size.height)))
    }

    /// A part of the element's text.
    pub(super) fn string(
        &self,
        start: usize,
        end: usize,
        limits: Limits,
    ) -> Result<Option<String>, Stop> {
        let Some(range) = range_value(start, end) else {
            return Ok(None);
        };
        match self.ask("AXStringForRange", &range, limits)? {
            Some(value) => text(&value),
            None => Ok(None),
        }
    }

    /// Everything in a web page that is scrolled into view, in reading order. `None` when the app
    /// doesn't offer that.
    pub(super) fn in_view(&self, limits: Limits) -> Result<Option<Vec<Self>>, Stop> {
        let keys = [
            "AXSearchKey",
            "AXDirection",
            "AXVisibleOnly",
            "AXResultsLimit",
        ];
        let keys = keys.map(CFString::from_static_str);
        let anything = CFString::from_static_str("AXAnyTypeSearchKey");
        let forwards = CFString::from_static_str("AXDirectionNext");
        // Without a limit, WebKit stops at the first result. It reads -1 as the largest number,
        // and Chrome as no limit.
        let unlimited = CFNumber::new_i32(-1);
        let values: [&CFType; 4] = [&anything, &forwards, CFBoolean::new(true), &unlimited];
        let what = CFDictionary::<CFString, CFType>::from_slices(
            &keys.each_ref().map(|key| &**key),
            &values,
        );
        let found = self.ask("AXUIElementsForSearchPredicate", &what, limits)?;
        Ok(found.and_then(|value| elements(&value)))
    }
}

/// The answers to [`Names`], in the same order.
pub(super) struct Values(Vec<CFRetained<CFType>>);

impl Values {
    pub(super) fn text(&self, index: usize) -> Result<Option<String>, Stop> {
        self.0.get(index).map_or(Ok(None), |value| text(value))
    }

    /// Whether the app failed to say, rather than not having the attribute.
    pub(super) fn failed(&self, index: usize) -> bool {
        let error = self
            .0
            .get(index)
            .and_then(|value| unpack(value, AXValueType::AXError, AXError::Success));
        error.is_some_and(|error| {
            !matches!(
                error,
                AXError::NoValue | AXError::AttributeUnsupported | AXError::NotImplemented
            )
        })
    }

    /// Whether the element has this attribute.
    pub(super) fn has(&self, index: usize) -> bool {
        // In place of a missing one, the system puts an error or its null value.
        self.0.get(index).is_some_and(|value| {
            value.downcast_ref::<AXValue>().is_none() && value.downcast_ref::<CFNull>().is_none()
        })
    }

    pub(super) fn element(&self, index: usize) -> Option<Element> {
        self.0.get(index).and_then(|value| element(value))
    }

    pub(super) fn elements(&self, index: usize) -> Option<Vec<Element>> {
        self.0.get(index).and_then(|value| elements(value))
    }

    pub(super) fn children(&self, index: usize) -> Result<Vec<Element>, Stop> {
        if self.failed(index) {
            return Err(Stop::Failed);
        }
        Ok(self.elements(index).unwrap_or_default())
    }

    /// The rectangle made of a position and a size, when both make sense.
    pub(super) fn frame(&self, position: usize, size: usize) -> Option<Rect> {
        let at = unpack(self.0.get(position)?, AXValueType::CGPoint, CGPoint::ZERO)?;
        let size = unpack(self.0.get(size)?, AXValueType::CGSize, CGSize::ZERO)?;
        Some(Rect::new(at.x, at.y, size.width, size.height)).filter(Rect::is_usable)
    }

    /// Where something without any width or height is. Browsers say that of what is out of view.
    pub(super) fn nowhere(&self, position: usize, size: usize) -> Option<Rect> {
        let at = unpack(self.0.get(position)?, AXValueType::CGPoint, CGPoint::ZERO)?;
        let size = unpack(self.0.get(size)?, AXValueType::CGSize, CGSize::ZERO)?;
        let is_nowhere = size.width == 0.0 || size.height == 0.0;
        is_nowhere.then(|| Rect::new(at.x, at.y, size.width, size.height))
    }

    pub(super) fn strings(&self, index: usize) -> Vec<String> {
        self.0
            .get(index)
            .map(|value| strings(value))
            .unwrap_or_default()
    }

    /// A start and an end.
    pub(super) fn range(&self, index: usize) -> Option<(usize, usize)> {
        let none = CFRange {
            location: 0,
            length: 0,
        };
        let range = unpack(self.0.get(index)?, AXValueType::CFRange, none)?;
        let start = usize::try_from(range.location).ok()?;
        Some((
            start,
            start.checked_add(usize::try_from(range.length).ok()?)?,
        ))
    }
}

/// Takes over what a call returned.
///
/// # Safety
///
/// `value` must be null, or a reference that the caller owns.
unsafe fn owned<T: Type>(value: *const T, error: AXError) -> Option<CFRetained<T>> {
    let value = NonNull::new(value.cast_mut())?;
    // SAFETY: the caller owns it and passes it on.
    let value = unsafe { CFRetained::from_raw(value) };
    (error == AXError::Success).then_some(value)
}

/// What an array holds.
fn items(array: &CFArray) -> Vec<CFRetained<CFType>> {
    // SAFETY: arrays that come from accessibility calls hold only Core Foundation objects.
    let array = unsafe { &*ptr::from_ref(array).cast::<CFArray<CFType>>() };
    array.to_vec()
}

pub(super) fn element(value: &CFType) -> Option<Element> {
    value
        .downcast_ref()
        .map(|e: &AXUIElement| Element(e.retain()))
}

fn elements(value: &CFType) -> Option<Vec<Element>> {
    let array = items(value.downcast_ref()?);
    Some(array.iter().filter_map(|value| element(value)).collect())
}

/// The strings in an array.
fn strings(value: &CFType) -> Vec<String> {
    let array = value.downcast_ref().map(items).unwrap_or_default();
    array
        .iter()
        .filter_map(|value| text(value).ok().flatten())
        .collect()
}

/// The text in a value. `None` when it holds something else, such as a number.
pub(super) fn text(value: &CFType) -> Result<Option<String>, Stop> {
    if let Some(string) = value.downcast_ref::<CFString>() {
        return copy(string).map(Some);
    }
    let attributed = value.downcast_ref::<CFAttributedString>();
    let string = attributed.and_then(CFAttributedString::string);
    string.map(|string| copy(&string)).transpose()
}

/// Copies a string so that every UTF-16 unit keeps its place, also where the text is broken.
fn copy(string: &CFString) -> Result<String, Stop> {
    let length = string.length();
    let units = usize::try_from(length).map_err(|_| Stop::Failed)?;
    if units > LONGEST_TEXT {
        return Err(Stop::Failed);
    }
    let mut buffer = vec![0; units];
    let all = CFRange {
        location: 0,
        length,
    };
    // SAFETY: the buffer has room for the whole string.
    unsafe { string.characters(all, buffer.as_mut_ptr()) };
    Ok(String::from_utf16_lossy(&buffer))
}

pub(super) fn truth(value: &CFType) -> Option<bool> {
    value.downcast_ref().map(CFBoolean::as_bool)
}

pub(super) fn count(value: &CFType) -> Option<usize> {
    usize::try_from(value.downcast_ref::<CFNumber>()?.as_i64()?).ok()
}

fn range_value(start: usize, end: usize) -> Option<CFRetained<AXValue>> {
    let mut range = CFRange {
        location: isize::try_from(start).ok()?,
        length: isize::try_from(end.checked_sub(start)?).ok()?,
    };
    // SAFETY: the pointer is to a range, as the type says.
    unsafe { AXValue::new(AXValueType::CFRange, NonNull::from(&mut range).cast()) }
}

/// Plain values that apps wrap in an `AXValue`.
trait Plain: Copy {}
impl Plain for CGPoint {}
impl Plain for CGSize {}
impl Plain for CGRect {}
impl Plain for CFRange {}
impl Plain for AXError {}

/// Takes a plain value out of its wrapper. `T` and `kind` must be the same type, which
/// `AXValueGetValue` checks only for the wrapped value.
fn unpack<T: Plain>(value: &CFType, kind: AXValueType, mut out: T) -> Option<T> {
    let size = match kind {
        AXValueType::CGPoint => size_of::<CGPoint>(),
        AXValueType::CGSize => size_of::<CGSize>(),
        AXValueType::CGRect => size_of::<CGRect>(),
        AXValueType::CFRange => size_of::<CFRange>(),
        AXValueType::AXError => size_of::<AXError>(),
        _ => return None,
    };
    let value = value.downcast_ref::<AXValue>()?;
    // SAFETY: `out` has the size of what is written, which holds only numbers. A wrapper that
    // holds another type writes nothing and returns false.
    let same =
        size == size_of::<T>() && unsafe { value.value(kind, NonNull::from(&mut out).cast()) };
    same.then_some(out)
}

/// Finds a function that Apple's headers don't mention, so that the app still starts when a new
/// version of macOS no longer has it.
pub(super) fn private_function(name: &CStr) -> Option<NonNull<c_void>> {
    unsafe extern "C" {
        fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
    }
    /// `RTLD_DEFAULT`: search everything that is loaded.
    const EVERYWHERE: *mut c_void = ptr::without_provenance_mut(-2_isize as usize);
    // SAFETY: the name ends with a zero, and the handle is the one for searching everything.
    NonNull::new(unsafe { dlsym(EVERYWHERE, name.as_ptr()) })
}
