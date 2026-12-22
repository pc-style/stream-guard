//! The windows on an X11 display, front to back.

use std::{collections::HashMap, fs};

use pii_guard_core::Rect;
use x11rb::{
    connection::{Connection, RequestConnection},
    cookie::Cookie,
    errors::{ConnectionError, ReplyError, ReplyOrIdError},
    protocol::{
        damage::{self, ConnectionExt as _},
        res::{self, ConnectionExt as _},
        shape::{self, ConnectionExt as _},
        xfixes::{self, ConnectionExt as _},
        xproto::{
            Atom, AtomEnum, ConnectionExt as _, GetPropertyReply, ImageFormat, MapState,
            Window as WindowId, WindowClass,
        },
    },
    rust_connection::RustConnection,
};

use super::look::Picture;

x11rb::atom_manager! {
    Atoms: AtomsCookie {
        _NET_CLIENT_LIST,
        _NET_SUPPORTING_WM_CHECK,
        _NET_WM_NAME,
        _NET_WM_PID,
        _NET_WM_OPAQUE_REGION,
        _NET_WM_WINDOW_OPACITY,
        _GTK_FRAME_EXTENTS,
        UTF8_STRING,
    }
}

/// Smaller than any readable text, such as the invisible helper windows of toolkits.
const TOO_SMALL: f64 = 8.0;

#[derive(Clone)]
pub(super) struct Window {
    pub id: WindowId,
    pub process: Option<u32>,
    pub app: String,
    pub title: String,
    /// What the window covers on screen, without the shadow some apps draw around themselves.
    pub frame: Rect,
    /// The window as its app sees it, without what the window manager adds.
    pub inner: Rect,
    /// The window with everything around it.
    pub outer: Rect,
    /// Where other windows are drawn over it.
    pub in_front: Vec<Rect>,
    /// Not a menu, tooltip or other window that the window manager leaves alone.
    pub is_managed: bool,
    /// Where nothing behind it can show, as far as it says. Apps with rounded corners leave those
    /// out, and some the whole strips between them.
    pub solid: Vec<Rect>,
    /// Everything GNOME Shell draws on top of the windows: its top bar, menus and notifications.
    /// The X server knows nothing of these.
    pub is_stage: bool,
}

/// What it takes to find a window's content again.
#[derive(Clone)]
pub(super) struct Shown {
    pub id: WindowId,
    pub frame: Rect,
    pub inner: Rect,
    pub in_front: Vec<Rect>,
}

impl Window {
    pub fn shown(&self) -> Shown {
        Shown {
            id: self.id,
            frame: self.frame,
            inner: self.inner,
            in_front: self.in_front.clone(),
        }
    }

    /// The strip where the window manager draws the title.
    pub fn title_bar(&self) -> Option<Rect> {
        let strip = Rect::new(
            self.outer.x,
            self.outer.y,
            self.outer.w,
            self.inner.y - self.outer.y,
        );
        (strip.h >= TOO_SMALL).then_some(strip)
    }
}

pub(super) struct Desktop {
    connection: RustConnection,
    root: WindowId,
    atoms: Atoms,
    has_processes: bool,
    has_shapes: bool,
    has_damage: bool,
    /// Where the X server notes what was painted in a window since the last look.
    painted: HashMap<WindowId, (damage::Damage, xfixes::Region)>,
    /// Owned by the compositor while one runs. Without one, nothing is see-through.
    compositor: Atom,
}

impl Desktop {
    pub fn connect() -> Result<Self, String> {
        let failed = |error: &dyn std::fmt::Display| format!("no X11 display: {error}");
        let (connection, screen) = x11rb::connect(None).map_err(|error| failed(&error))?;
        let root = connection.setup().roots[screen].root;
        let atoms = Atoms::new(&connection)
            .map_err(|error| failed(&error))?
            .reply()
            .map_err(|error| failed(&error))?;
        let compositor = connection
            .intern_atom(false, format!("_NET_WM_CM_S{screen}").as_bytes())
            .map_err(|error| failed(&error))?
            .reply()
            .map_err(|error| failed(&error))?
            .atom;
        let has = |name| matches!(connection.extension_information(name), Ok(Some(_)));
        // The server refuses to work with a client that doesn't say which version it knows.
        let has_damage = has(damage::X11_EXTENSION_NAME)
            && has(xfixes::X11_EXTENSION_NAME)
            && connection
                .xfixes_query_version(5, 0)
                .is_ok_and(|version| version.reply().is_ok())
            && connection
                .damage_query_version(1, 1)
                .is_ok_and(|version| version.reply().is_ok());
        Ok(Self {
            has_damage,
            painted: HashMap::new(),
            has_processes: has(res::X11_EXTENSION_NAME),
            has_shapes: has(shape::X11_EXTENSION_NAME),
            root,
            atoms,
            compositor,
            connection,
        })
    }

    /// The windows that show at least one pixel on `display`, and after them the stage of GNOME
    /// Shell when that runs the desktop. Windows of `skipped_process` are left out and hide
    /// nothing.
    pub fn windows(
        &self,
        display: &Rect,
        skipped_process: Option<u32>,
    ) -> Result<Vec<Window>, ReplyError> {
        let x = &self.connection;
        let clients = x.get_property(
            false,
            self.root,
            self.atoms._NET_CLIENT_LIST,
            AtomEnum::WINDOW,
            0,
            u32::MAX,
        )?;
        let compositor = x.get_selection_owner(self.compositor)?;
        let on_top_last = x.query_tree(self.root)?.reply()?.children;
        let composited = compositor.reply()?.owner != x11rb::NONE;
        let clients: Vec<WindowId> = clients
            .reply()?
            .value32()
            .map(Iterator::collect)
            .unwrap_or_default();
        let clients = self.with_ancestors(clients)?;

        let looks = on_top_last
            .iter()
            .rev()
            .map(|&id| {
                let shape = if self.has_shapes {
                    Some(x.shape_get_rectangles(id, shape::SK::BOUNDING)?)
                } else {
                    None
                };
                Ok((id, x.get_window_attributes(id)?, x.get_geometry(id)?, shape))
            })
            .collect::<Result<Vec<_>, ReplyError>>()?;

        let mut details = Vec::new();
        for (id, attributes, geometry, shape) in looks {
            // A window that closed in the meantime answers with an error.
            let (Ok(attributes), Ok(geometry)) = (attributes.reply(), geometry.reply()) else {
                continue;
            };
            if attributes.map_state != MapState::VIEWABLE
                || attributes.class == WindowClass::INPUT_ONLY
            {
                continue;
            }
            let border = f64::from(geometry.border_width);
            let outer = Rect::new(
                geometry.x.into(),
                geometry.y.into(),
                f64::from(geometry.width) + 2.0 * border,
                f64::from(geometry.height) + 2.0 * border,
            );
            if outer.w < TOO_SMALL || outer.h < TOO_SMALL || outer.intersection(display).is_none() {
                continue;
            }
            let client = clients
                .iter()
                .find(|(_, top)| *top == id)
                .map_or(id, |(client, _)| *client);
            let has_alpha = composited && geometry.depth == 32;
            // The whole window, or all of it but the rounded corners.
            let shape: Vec<Rect> = match shape.and_then(|shape| shape.reply().ok()) {
                Some(shape) => shape
                    .rectangles
                    .iter()
                    .map(|part| {
                        Rect::new(
                            outer.x + border + f64::from(part.x),
                            outer.y + border + f64::from(part.y),
                            part.width.into(),
                            part.height.into(),
                        )
                    })
                    .collect(),
                None => vec![outer],
            };
            let is_managed = !attributes.override_redirect || client != id;
            let questions = self.ask(id, client)?;
            details.push((id, client, outer, shape, has_alpha, is_managed, questions));
        }

        let mut visible = Vec::new();
        let mut hidden_by: Vec<Rect> = Vec::new();
        let mut in_front: Vec<Rect> = Vec::new();
        for (id, client, outer, shape, has_alpha, is_managed, questions) in details {
            let drawn_over = in_front
                .iter()
                .filter(|front| front.intersection(&outer).is_some())
                .copied()
                .collect();
            // A compositor has every window draw to a place of its own.
            if !composited {
                in_front.push(outer);
            }
            let Some(answers) = questions.answers() else {
                continue;
            };
            if skipped_process.is_some() && answers.process == skipped_process {
                continue;
            }
            let inner = if client == id {
                outer
            } else {
                answers.inner.unwrap_or(outer)
            };
            let frame = match answers.shadow {
                Some([left, right, top, bottom]) => Rect::new(
                    inner.x + left,
                    inner.y + top,
                    inner.w - left - right,
                    inner.h - top - bottom,
                ),
                None => outer,
            };
            let mut parts: Vec<Rect> = frame.intersection(display).into_iter().collect();
            for front in &hidden_by {
                parts = parts.iter().flat_map(|part| part.minus(front)).collect();
            }
            if parts.is_empty() {
                continue;
            }
            let solid = if composited && answers.translucent {
                Vec::new()
            } else if has_alpha {
                let opaque = answers.opaque.iter();
                opaque
                    .map(|part| Rect::new(inner.x + part.x, inner.y + part.y, part.w, part.h))
                    .collect()
            } else {
                shape
            };
            // What a window says can be from before it was resized.
            let solid = solid.iter().filter_map(|part| part.intersection(&frame));
            let solid: Vec<Rect> = solid.collect();
            hidden_by.extend(&solid);
            let app = [answers.app, answers.process.and_then(process_name)]
                .into_iter()
                .flatten()
                .find(|name| !name.is_empty())
                .unwrap_or_else(|| "Unknown app".into());
            visible.push(Window {
                id: client,
                process: answers.process,
                app,
                title: answers.title,
                frame,
                inner,
                outer,
                in_front: drawn_over,
                is_managed,
                solid,
                is_stage: false,
            });
        }
        visible.extend(self.stage()?);
        Ok(visible)
    }

    /// The parts of these windows that were painted since the last call, relative to the window.
    /// All of a window that wasn't asked about then, or when the server doesn't say.
    pub fn painted(&mut self, windows: &[WindowId]) -> HashMap<WindowId, Vec<Rect>> {
        const ALL: Rect = Rect::new(0.0, 0.0, 65536.0, 65536.0);
        let mut painted: HashMap<_, _> = windows.iter().map(|&id| (id, vec![ALL])).collect();
        if !self.has_damage {
            return painted;
        }
        let x = &self.connection;
        // Each watched window sends one event per call.
        while let Ok(Some(_)) = x.poll_for_event() {}
        self.painted.retain(|id, (damage, region)| {
            let is_needed = windows.contains(id);
            if !is_needed {
                // The damage is gone already when the window is.
                let _ = x
                    .damage_destroy(*damage)
                    .map(|request| request.ignore_error());
                let _ = x
                    .xfixes_destroy_region(*region)
                    .map(|request| request.ignore_error());
            }
            is_needed
        });
        let answers: Vec<_> = self
            .painted
            .iter()
            .filter_map(|(&id, &(damage, region))| {
                x.damage_subtract(damage, x11rb::NONE, region)
                    .ok()?
                    .ignore_error();
                Some((id, x.xfixes_fetch_region(region).ok()?))
            })
            .collect();
        for (id, answer) in answers {
            if let Ok(region) = answer.reply() {
                let parts = region.rectangles.iter().map(|part| {
                    let (x, y) = (part.x.into(), part.y.into());
                    Rect::new(x, y, part.width.into(), part.height.into())
                });
                painted.insert(id, parts.collect());
            }
        }
        for &id in windows {
            if !self.painted.contains_key(&id)
                && let Ok(watch) = self.watch(id)
            {
                self.painted.insert(id, watch);
            }
        }
        painted
    }

    fn watch(&self, window: WindowId) -> Result<(damage::Damage, xfixes::Region), ReplyOrIdError> {
        let x = &self.connection;
        let (damage, region) = (x.generate_id()?, x.generate_id()?);
        x.damage_create(damage, window, damage::ReportLevel::NON_EMPTY)?
            .check()?;
        x.xfixes_create_region(region, &[])?.check()?;
        Ok((damage, region))
    }

    /// What a window shows in these places, wherever it is by now. They are given as they were on
    /// the desktop when the window was listed. `None` when part of them is off the screen, outside
    /// of the window or behind another one, or when the screen has an unusual format.
    pub fn look(&self, window: &Shown, places: &[Rect]) -> Option<Vec<Picture>> {
        let is_drawn_over = |place: &Rect| {
            window
                .in_front
                .iter()
                .any(|f| f.intersection(place).is_some())
        };
        if places.iter().any(is_drawn_over) {
            return None;
        }
        let (x, y) = (window.inner.x, window.inner.y);
        let images = places.iter().map(|place| {
            let place = place.moved(-x, -y);
            let (left, top) = (place.x.floor(), place.y.floor());
            let (w, h) = (place.right().ceil() - left, place.bottom().ceil() - top);
            let (w, h) = (w as u16, h as u16);
            let format = ImageFormat::Z_PIXMAP;
            let image = self.connection.get_image(
                format,
                window.id,
                left as i16,
                top as i16,
                w,
                h,
                u32::MAX,
            );
            image.map(|image| (usize::from(w), image))
        });
        let images: Vec<_> = images.collect::<Result<_, ConnectionError>>().ok()?;
        let pictures = images.into_iter().map(|(width, image)| {
            let image = image.reply().ok()?;
            let pixels = image.data.as_chunks::<4>().0.iter();
            // One of the four is unused, and is always the same.
            let brightness =
                |pixel: &[u8; 4]| pixel.iter().map(|&part| u32::from(part)).sum::<u32>() / 4;
            matches!(image.depth, 24 | 32).then(|| Picture {
                width,
                pixels: pixels.map(|pixel| brightness(pixel) as u8).collect(),
            })
        });
        // Every request has to be answered, also when one fails.
        let pictures: Vec<_> = pictures.collect();
        pictures.into_iter().collect()
    }

    fn stage(&self) -> Result<Option<Window>, ReplyError> {
        let x = &self.connection;
        let manager = self.atoms._NET_SUPPORTING_WM_CHECK;
        let manager = x.get_property(false, self.root, manager, AtomEnum::WINDOW, 0, 1)?;
        let screen = x.get_geometry(self.root)?;
        let Some(manager) = manager.reply()?.value32().and_then(|mut ids| ids.next()) else {
            return Ok(None);
        };
        let Some(answers) = self.ask(manager, manager)?.answers() else {
            return Ok(None);
        };
        let screen = screen.reply()?;
        let frame = Rect::new(0.0, 0.0, screen.width.into(), screen.height.into());
        Ok((answers.title == "GNOME Shell").then_some(Window {
            id: manager,
            process: answers.process,
            app: answers.title,
            title: String::new(),
            frame,
            inner: frame,
            outer: frame,
            in_front: Vec::new(),
            is_managed: false,
            solid: Vec::new(),
            is_stage: true,
        }))
    }

    /// Pairs each app window with the window right below the root that contains it, which is the
    /// window manager's frame when it has one.
    fn with_ancestors(
        &self,
        clients: Vec<WindowId>,
    ) -> Result<Vec<(WindowId, WindowId)>, ReplyError> {
        let mut found = Vec::new();
        let mut climbing: Vec<_> = clients.into_iter().map(|client| (client, client)).collect();
        while !climbing.is_empty() {
            let parents = climbing
                .iter()
                .map(|&(_, at)| self.connection.query_tree(at))
                .collect::<Result<Vec<_>, _>>()?;
            let mut next = Vec::new();
            for ((client, at), parent) in climbing.into_iter().zip(parents) {
                match parent.reply() {
                    Ok(tree) if tree.parent == self.root => found.push((client, at)),
                    Ok(tree) if tree.parent != x11rb::NONE => next.push((client, tree.parent)),
                    _ => {}
                }
            }
            climbing = next;
        }
        Ok(found)
    }

    fn ask(&self, top: WindowId, client: WindowId) -> Result<Questions<'_>, ReplyError> {
        let x = &self.connection;
        let get = |window, atom, kind: Atom| x.get_property(false, window, atom, kind, 0, 1024);
        Ok(Questions {
            process: if self.has_processes {
                Some(x.res_query_client_ids(&[res::ClientIdSpec {
                    client,
                    mask: res::ClientIdMask::LOCAL_CLIENT_PID,
                }])?)
            } else {
                None
            },
            claimed_process: get(client, self.atoms._NET_WM_PID, AtomEnum::CARDINAL.into())?,
            class: get(client, AtomEnum::WM_CLASS.into(), AtomEnum::STRING.into())?,
            title: get(client, self.atoms._NET_WM_NAME, self.atoms.UTF8_STRING)?,
            old_title: get(client, AtomEnum::WM_NAME.into(), AtomEnum::ANY.into())?,
            shadow: get(
                client,
                self.atoms._GTK_FRAME_EXTENTS,
                AtomEnum::CARDINAL.into(),
            )?,
            opaque: get(
                client,
                self.atoms._NET_WM_OPAQUE_REGION,
                AtomEnum::CARDINAL.into(),
            )?,
            opacity: [
                get(
                    top,
                    self.atoms._NET_WM_WINDOW_OPACITY,
                    AtomEnum::CARDINAL.into(),
                )?,
                get(
                    client,
                    self.atoms._NET_WM_WINDOW_OPACITY,
                    AtomEnum::CARDINAL.into(),
                )?,
            ],
            position: x.translate_coordinates(client, self.root, 0, 0)?,
            size: x.get_geometry(client)?,
        })
    }
}

type Property<'a> = Cookie<'a, RustConnection, GetPropertyReply>;

/// Everything asked about one window, before waiting for any answer.
struct Questions<'a> {
    process: Option<Cookie<'a, RustConnection, res::QueryClientIdsReply>>,
    claimed_process: Property<'a>,
    class: Property<'a>,
    title: Property<'a>,
    old_title: Property<'a>,
    shadow: Property<'a>,
    opaque: Property<'a>,
    opacity: [Property<'a>; 2],
    position: Cookie<'a, RustConnection, x11rb::protocol::xproto::TranslateCoordinatesReply>,
    size: Cookie<'a, RustConnection, x11rb::protocol::xproto::GetGeometryReply>,
}

struct Answers {
    process: Option<u32>,
    app: Option<String>,
    title: String,
    inner: Option<Rect>,
    /// Left, right, top, bottom.
    shadow: Option<[f64; 4]>,
    /// Relative to the app's window.
    opaque: Vec<Rect>,
    translucent: bool,
}

impl Questions<'_> {
    /// `None` when the window closed in the meantime.
    fn answers(self) -> Option<Answers> {
        let numbers = |property: Property| -> Vec<u32> {
            property
                .reply()
                .ok()
                .and_then(|reply| reply.value32().map(Iterator::collect))
                .unwrap_or_default()
        };
        let text = |property: Property| {
            property
                .reply()
                .map(|reply| String::from_utf8_lossy(&reply.value).into_owned())
                .unwrap_or_default()
        };
        let position = self.position.reply().ok()?;
        let size = self.size.reply().ok()?;
        // The server knows which process is connected. What the window claims comes second,
        // because a sandboxed app only knows its process number inside the sandbox.
        let process = self
            .process
            .and_then(|process| process.reply().ok())
            .and_then(|reply| reply.ids.first()?.value.first().copied())
            .or_else(|| numbers(self.claimed_process).first().copied());
        // Two zero-terminated strings, the name of the instance and that of the app.
        let app = text(self.class).split('\0').nth(1).map(str::to_owned);
        let title = Some(text(self.title))
            .filter(|title| !title.is_empty())
            .unwrap_or_else(|| text(self.old_title));
        let shadow = match numbers(self.shadow)[..] {
            [left, right, top, bottom] => Some([left, right, top, bottom].map(f64::from)),
            _ => None,
        };
        let opaque = numbers(self.opaque)
            .as_chunks()
            .0
            .iter()
            .map(|&[x, y, w, h]| Rect::new(x.into(), y.into(), w.into(), h.into()))
            .collect();
        let translucent = self.opacity.into_iter().any(|opacity| {
            numbers(opacity)
                .first()
                .is_some_and(|&opacity| opacity != u32::MAX)
        });
        Some(Answers {
            process,
            app,
            title,
            inner: Some(Rect::new(
                position.dst_x.into(),
                position.dst_y.into(),
                size.width.into(),
                size.height.into(),
            )),
            shadow,
            opaque,
            translucent,
        })
    }
}

fn process_name(process: u32) -> Option<String> {
    let name = fs::read_to_string(format!("/proc/{process}/comm")).ok()?;
    Some(name.trim_end().to_owned())
}
