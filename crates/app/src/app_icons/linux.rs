use x11rb::{
    connection::Connection,
    protocol::xproto::{AtomEnum, ConnectionExt},
};

use super::Picture;

/// Larger icons are only taken when there is nothing smaller.
const ENOUGH: u32 = 64;

/// No icon is larger than this. An app can claim any size.
const LARGEST: u32 = 1024;

/// How much of the property to ask for, in units of four bytes.
const MOST: u32 = 4 * 1024 * 1024;

/// The icon that the window hands to the window manager. Apps that expect the desktop to know
/// their icon, such as those of GNOME, leave it out.
pub(super) fn icon(window: u64) -> Option<Picture> {
    let window = u32::try_from(window).ok()?;
    let (x, _) = x11rb::connect(None).ok()?;
    let atom = x
        .intern_atom(true, b"_NET_WM_ICON")
        .ok()?
        .reply()
        .ok()?
        .atom;
    let property = x
        .get_property(false, window, atom, AtomEnum::CARDINAL, 0, MOST)
        .ok()?
        .reply()
        .ok()?;
    x.flush().ok()?;
    best(&property.value32()?.collect::<Vec<u32>>())
}

/// The property holds several icons, each as its width, its height and its pixels as ARGB.
fn best(mut data: &[u32]) -> Option<Picture> {
    let mut best: Option<(u32, u32, &[u32])> = None;
    while let [width, height, rest @ ..] = data {
        let (width, height) = (*width, *height);
        if width == 0 || height == 0 || width > LARGEST || height > LARGEST {
            break;
        }
        let Some((pixels, next)) = rest.split_at_checked((width * height) as usize) else {
            break;
        };
        let is_better = best.is_none_or(|(old, ..)| {
            if old < ENOUGH {
                width > old
            } else {
                width >= ENOUGH && width < old
            }
        });
        if is_better {
            best = Some((width, height, pixels));
        }
        data = next;
    }
    let (width, height, pixels) = best?;
    let pixels = pixels.iter().flat_map(|pixel| {
        let [a, r, g, b] = pixel.to_be_bytes();
        [r, g, b, a]
    });
    Some(Picture {
        width,
        height,
        pixels: pixels.collect(),
    })
}
