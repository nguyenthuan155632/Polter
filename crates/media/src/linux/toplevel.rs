//! The toplevel windows of a wlroots compositor, as window sharing on Wayland names them:
//! ext-foreign-toplevel-list-v1 lists them with a stable identifier, which becomes the window
//! number ([`id_of`]); the capture of one window finds it again by that number. Activating a
//! window goes through wlr-foreign-toplevel-management-unstable-v1, whose handles carry no
//! identifier: they are matched by app id and title, in the order both lists give them.

use std::collections::HashMap;

use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::{wl_registry, wl_seat};
use wayland_client::{event_created_child, Connection, Dispatch, EventQueue, Proxy, QueueHandle};
use wayland_protocols::ext::foreign_toplevel_list::v1::client::{
    ext_foreign_toplevel_handle_v1 as ext_handle, ext_foreign_toplevel_list_v1 as ext_list,
};
use wayland_protocols_wlr::foreign_toplevel::v1::client::{
    zwlr_foreign_toplevel_handle_v1 as wlr_handle, zwlr_foreign_toplevel_manager_v1 as wlr_manager,
};

use crate::error::MediaError;

/// Globals window sharing needs: the list, captures of one toplevel, and copies of them.
const NEEDED: [&str; 3] = [
    "ext_foreign_toplevel_list_v1",
    "ext_foreign_toplevel_image_capture_source_manager_v1",
    "ext_image_copy_capture_manager_v1",
];

/// Round trips waited for the lists to arrive.
const ROUND_TRIPS: usize = 3;

/// One toplevel window.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Toplevel {
    /// Window number: [`id_of`] its identifier.
    pub id: u32,
    /// The compositor's identifier, unique for as long as the compositor runs.
    pub identifier: String,
    /// Title; private, never logged.
    pub title: String,
    /// The app's id (`xdg_toplevel.app_id`, the class of an X client).
    pub app_id: String,
    /// The window has the keyboard, when the compositor says (wlr management).
    pub activated: Option<bool>,
}

/// The window number of a toplevel identifier: the same name hash as output ids.
pub fn id_of(identifier: &str) -> u32 {
    polter_desktop::output_id(identifier)
}

fn connect() -> Result<Connection, MediaError> {
    Connection::connect_to_env()
        .map_err(|e| MediaError::Message(format!("Cannot connect to the Wayland compositor: {e}")))
}

fn lost(e: impl std::fmt::Display) -> MediaError {
    MediaError::Message(format!("The Wayland compositor connection was lost: {e}"))
}

/// Whether the compositor lists toplevels and copies one of them: window sharing and window
/// stills work.
pub fn offered() -> bool {
    let Ok(conn) = connect() else {
        return false;
    };
    let Ok((globals, _)) = registry_queue_init::<State>(&conn) else {
        return false;
    };
    globals.contents().with_list(|list| {
        NEEDED
            .iter()
            .all(|n| list.iter().any(|g| g.interface == *n))
    })
}

/// Every toplevel the compositor lists, in the order it lists them.
pub fn list() -> Result<Vec<Toplevel>, MediaError> {
    Ok(Lists::read(false)?.toplevels())
}

/// Activates toplevel `id` (raises it and gives it the keyboard) through wlr management; false
/// when the compositor does not offer it or the window is not found.
pub fn activate(id: u32) -> bool {
    let Ok(lists) = Lists::read(true) else {
        return false;
    };
    let Some(index) = lists.ext.iter().position(|t| t.toplevel.id == id) else {
        return false;
    };
    let (Some(handle), Some(seat)) = (lists.matching(index), lists.seat.as_ref()) else {
        return false;
    };
    handle.activate(seat);
    lists.queue.flush().is_ok() && lists.conn.roundtrip().is_ok()
}

/// One ext handle as it is described.
#[derive(Default)]
struct ExtEntry {
    toplevel: Toplevel,
    closed: bool,
}

/// One wlr handle as it is described.
#[derive(Default)]
struct WlrEntry {
    handle: Option<wlr_handle::ZwlrForeignToplevelHandleV1>,
    title: String,
    app_id: String,
    activated: bool,
    closed: bool,
}

#[derive(Default)]
struct State {
    ext: Vec<ExtEntry>,
    ext_index: HashMap<wayland_client::backend::ObjectId, usize>,
    wlr: Vec<WlrEntry>,
    wlr_index: HashMap<wayland_client::backend::ObjectId, usize>,
}

/// Both lists read over one connection.
struct Lists {
    conn: Connection,
    queue: EventQueue<State>,
    ext: Vec<ExtEntry>,
    wlr: Vec<WlrEntry>,
    seat: Option<wl_seat::WlSeat>,
}

impl Lists {
    fn read(with_seat: bool) -> Result<Lists, MediaError> {
        let conn = connect()?;
        let (globals, mut queue) = registry_queue_init::<State>(&conn).map_err(lost)?;
        let qh = queue.handle();
        let list: ext_list::ExtForeignToplevelListV1 = globals
            .bind(&qh, 1..=1, ())
            .map_err(|_| MediaError::Message("The compositor does not list its windows.".into()))?;
        let manager: Option<wlr_manager::ZwlrForeignToplevelManagerV1> =
            globals.bind(&qh, 1..=3, ()).ok();
        let seat: Option<wl_seat::WlSeat> = with_seat
            .then(|| globals.bind(&qh, 1..=1, ()).ok())
            .flatten();
        let mut state = State::default();
        for _ in 0..ROUND_TRIPS {
            queue.roundtrip(&mut state).map_err(lost)?;
        }
        list.stop();
        if let Some(manager) = &manager {
            manager.stop();
        }
        let ext = state.ext.into_iter().filter(|e| !e.closed).collect();
        let wlr = state.wlr.into_iter().filter(|e| !e.closed).collect();
        Ok(Lists {
            conn,
            queue,
            ext,
            wlr,
            seat,
        })
    }

    /// The wlr handle of ext toplevel `index`: the n-th wlr handle with its app id and title,
    /// where it is the n-th ext toplevel with them.
    fn matching(&self, index: usize) -> Option<&wlr_handle::ZwlrForeignToplevelHandleV1> {
        let wanted = &self.ext[index].toplevel;
        let same = |title: &str, app_id: &str| title == wanted.title && app_id == wanted.app_id;
        let nth = self.ext[..index]
            .iter()
            .filter(|e| same(&e.toplevel.title, &e.toplevel.app_id))
            .count();
        self.wlr
            .iter()
            .filter(|w| same(&w.title, &w.app_id))
            .nth(nth)?
            .handle
            .as_ref()
    }

    fn toplevels(&self) -> Vec<Toplevel> {
        (0..self.ext.len())
            .filter(|&i| !self.ext[i].toplevel.identifier.is_empty())
            .map(|i| {
                let mut toplevel = self.ext[i].toplevel.clone();
                if !self.wlr.is_empty() {
                    let wanted = &toplevel;
                    let nth = self.ext[..i]
                        .iter()
                        .filter(|e| {
                            e.toplevel.title == wanted.title && e.toplevel.app_id == wanted.app_id
                        })
                        .count();
                    toplevel.activated = self
                        .wlr
                        .iter()
                        .filter(|w| w.title == wanted.title && w.app_id == wanted.app_id)
                        .nth(nth)
                        .map(|w| w.activated);
                }
                toplevel
            })
            .collect()
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for State {
    fn event(
        _: &mut Self,
        _: &wl_seat::WlSeat,
        _: wl_seat::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ext_list::ExtForeignToplevelListV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ext_list::ExtForeignToplevelListV1,
        event: ext_list::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_list::Event::Toplevel { toplevel } = event {
            state.ext_index.insert(toplevel.id(), state.ext.len());
            state.ext.push(ExtEntry::default());
        }
    }

    event_created_child!(State, ext_list::ExtForeignToplevelListV1, [
        ext_list::EVT_TOPLEVEL_OPCODE => (ext_handle::ExtForeignToplevelHandleV1, ()),
    ]);
}

impl Dispatch<ext_handle::ExtForeignToplevelHandleV1, ()> for State {
    fn event(
        state: &mut Self,
        handle: &ext_handle::ExtForeignToplevelHandleV1,
        event: ext_handle::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(entry) = state
            .ext_index
            .get(&handle.id())
            .and_then(|&i| state.ext.get_mut(i))
        else {
            return;
        };
        let toplevel = &mut entry.toplevel;
        match event {
            ext_handle::Event::Identifier { identifier } => {
                toplevel.id = id_of(&identifier);
                toplevel.identifier = identifier;
            }
            ext_handle::Event::Title { title } => toplevel.title = title,
            ext_handle::Event::AppId { app_id } => toplevel.app_id = app_id,
            ext_handle::Event::Closed => entry.closed = true,
            _ => {}
        }
    }
}

impl Dispatch<wlr_manager::ZwlrForeignToplevelManagerV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &wlr_manager::ZwlrForeignToplevelManagerV1,
        event: wlr_manager::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wlr_manager::Event::Toplevel { toplevel } = event {
            state.wlr_index.insert(toplevel.id(), state.wlr.len());
            state.wlr.push(WlrEntry {
                handle: Some(toplevel),
                ..WlrEntry::default()
            });
        }
    }

    event_created_child!(State, wlr_manager::ZwlrForeignToplevelManagerV1, [
        wlr_manager::EVT_TOPLEVEL_OPCODE => (wlr_handle::ZwlrForeignToplevelHandleV1, ()),
    ]);
}

impl Dispatch<wlr_handle::ZwlrForeignToplevelHandleV1, ()> for State {
    fn event(
        state: &mut Self,
        handle: &wlr_handle::ZwlrForeignToplevelHandleV1,
        event: wlr_handle::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(entry) = state
            .wlr_index
            .get(&handle.id())
            .and_then(|&i| state.wlr.get_mut(i))
        else {
            return;
        };
        match event {
            wlr_handle::Event::Title { title } => entry.title = title,
            wlr_handle::Event::AppId { app_id } => entry.app_id = app_id,
            wlr_handle::Event::State { state: states } => {
                let activated = u32::from(wlr_handle::State::Activated);
                entry.activated = states
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .any(|&c| u32::from_ne_bytes(c) == activated);
            }
            wlr_handle::Event::Closed => entry.closed = true,
            _ => {}
        }
    }
}
