//! Display modes of wlroots compositors through `wlr-output-management-unstable-v1`: the heads
//! and their modes, and a configuration that switches one head's mode, keeping every other
//! head as it is (the protocol wants every head in a configuration).

use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::wl_registry;
use wayland_client::{event_created_child, Connection, Dispatch, Proxy, QueueHandle};
use wayland_protocols_wlr::output_management::v1::client::{
    zwlr_output_configuration_head_v1 as config_head, zwlr_output_configuration_v1 as config,
    zwlr_output_head_v1 as head, zwlr_output_manager_v1 as manager, zwlr_output_mode_v1 as mode,
};

use crate::{output_id, ModeList, OutputMode};

/// One mode of a head.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Mode {
    pub width: i32,
    pub height: i32,
    /// Millihertz, 0 when unknown.
    pub refresh: i32,
    pub preferred: bool,
    gone: bool,
}

/// One head (output) as the manager describes it.
#[derive(Debug, Default)]
pub(crate) struct Head {
    proxy: Option<head::ZwlrOutputHeadV1>,
    pub name: String,
    pub enabled: bool,
    /// Index into `modes` of the current mode.
    pub current: Option<usize>,
    pub modes: Vec<Mode>,
    mode_proxies: Vec<mode::ZwlrOutputModeV1>,
    /// The head is turned by 90 or 270 degrees.
    pub quarter_turn: bool,
    gone: bool,
}

/// Outcome of an applied configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcome {
    Succeeded,
    Failed,
    Cancelled,
}

#[derive(Default)]
struct State {
    heads: Vec<Head>,
    serial: Option<u32>,
    outcome: Option<Outcome>,
}

impl State {
    fn head_of(&mut self, proxy: &head::ZwlrOutputHeadV1) -> Option<&mut Head> {
        self.heads
            .iter_mut()
            .find(|h| h.proxy.as_ref().is_some_and(|p| p.id() == proxy.id()))
    }

    fn mode_of(&mut self, proxy: &mode::ZwlrOutputModeV1) -> Option<&mut Mode> {
        self.heads.iter_mut().find_map(|h| {
            let i = h.mode_proxies.iter().position(|p| p.id() == proxy.id())?;
            h.modes.get_mut(i)
        })
    }
}

/// An open connection with the manager and its heads read.
struct Session {
    queue: wayland_client::EventQueue<State>,
    manager: manager::ZwlrOutputManagerV1,
    state: State,
}

fn open() -> Result<Session, String> {
    let conn = Connection::connect_to_env()
        .map_err(|e| format!("Cannot connect to the Wayland compositor: {e}"))?;
    let (globals, mut queue) =
        registry_queue_init::<State>(&conn).map_err(|e| format!("Wayland registry: {e}"))?;
    let qh = queue.handle();
    let manager: manager::ZwlrOutputManagerV1 = globals
        .bind(&qh, 1..=2, ())
        .map_err(|_| "This compositor does not let other programs change display modes.")?;
    let mut state = State::default();
    // Heads, then their modes, then `done` with the serial.
    for _ in 0..3 {
        queue
            .roundtrip(&mut state)
            .map_err(|e| format!("Wayland: {e}"))?;
        if state.serial.is_some() {
            break;
        }
    }
    if state.serial.is_none() {
        return Err("The compositor did not describe its outputs.".into());
    }
    Ok(Session {
        queue,
        manager,
        state,
    })
}

/// Whether the compositor offers output management.
pub(crate) fn available() -> bool {
    open().is_ok()
}

/// The heads of the compositor, without their protocol objects.
pub(crate) fn heads() -> Result<Vec<Head>, String> {
    let session = open()?;
    Ok(session
        .state
        .heads
        .into_iter()
        .filter(|h| !h.gone)
        .map(|h| Head {
            proxy: None,
            mode_proxies: Vec::new(),
            ..h
        })
        .collect())
}

/// The modes of output `id`; `None` when the head lists no modes (virtual outputs take any
/// size), so the caller falls back to wl_output.
pub(crate) fn mode_list(id: u32) -> Option<ModeList> {
    let heads = heads().ok()?;
    let head = heads.iter().find(|h| output_id(&h.name) == id)?;
    if head.modes.is_empty() {
        return None;
    }
    Some(list_of(head))
}

pub(crate) fn list_of(head: &Head) -> ModeList {
    ModeList {
        modes: head
            .modes
            .iter()
            .enumerate()
            .filter(|(_, m)| !m.gone)
            .map(|(i, m)| OutputMode {
                id: i as u32,
                width: u32::try_from(m.width).unwrap_or(0),
                height: u32::try_from(m.height).unwrap_or(0),
                refresh_mhz: u32::try_from(m.refresh).unwrap_or(0),
                current: head.current == Some(i),
                preferred: m.preferred,
            })
            .collect(),
        quarter_turn: head.quarter_turn,
        can_switch: true,
    }
}

/// What to set on the head.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Target {
    /// Mode `n` of the head's list.
    Listed(u32),
    /// Any size, at a refresh rate in millihertz (0 lets the compositor pick).
    Custom(i32, i32, i32),
}

/// Sets the mode of output `id`; a configuration the compositor cancels (the outputs changed
/// meanwhile) is tried once more.
pub(crate) fn set(id: u32, target: Target) -> Result<(), String> {
    for _ in 0..2 {
        match apply(id, target)? {
            Outcome::Succeeded => return Ok(()),
            Outcome::Failed => return Err("The compositor refused the display mode.".into()),
            Outcome::Cancelled => continue,
        }
    }
    Err("The outputs kept changing; try again.".into())
}

fn apply(id: u32, target: Target) -> Result<Outcome, String> {
    let mut session = open()?;
    let qh = session.queue.handle();
    let serial = session.state.serial.unwrap_or(0);
    let state = &session.state;
    let Some(wanted) = state
        .heads
        .iter()
        .position(|h| !h.gone && output_id(&h.name) == id)
    else {
        return Err("That display is not available.".into());
    };
    if let Target::Listed(n) = target {
        let listed = state.heads[wanted]
            .modes
            .get(n as usize)
            .is_some_and(|m| !m.gone);
        if !listed {
            return Err("The display does not offer that mode.".into());
        }
    }
    let configuration = session.manager.create_configuration(serial, &qh, ());
    for (i, h) in state.heads.iter().enumerate().filter(|(_, h)| !h.gone) {
        let Some(proxy) = &h.proxy else {
            continue;
        };
        if !h.enabled && i != wanted {
            configuration.disable_head(proxy);
            continue;
        }
        // An enabled head keeps its state; only the wanted one gets a mode.
        let settings = configuration.enable_head(proxy, &qh, ());
        if i == wanted {
            match target {
                Target::Listed(n) => settings.set_mode(&h.mode_proxies[n as usize]),
                Target::Custom(w, hh, r) => settings.set_custom_mode(w, hh, r),
            }
        }
    }
    configuration.apply();
    session.state.outcome = None;
    while session.state.outcome.is_none() {
        session
            .queue
            .blocking_dispatch(&mut session.state)
            .map_err(|e| format!("Wayland: {e}"))?;
    }
    configuration.destroy();
    let _ = session.queue.roundtrip(&mut session.state);
    Ok(session.state.outcome.unwrap_or(Outcome::Failed))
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

impl Dispatch<manager::ZwlrOutputManagerV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &manager::ZwlrOutputManagerV1,
        event: manager::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            manager::Event::Head { head } => state.heads.push(Head {
                proxy: Some(head),
                ..Head::default()
            }),
            manager::Event::Done { serial } => state.serial = Some(serial),
            _ => {}
        }
    }

    event_created_child!(State, manager::ZwlrOutputManagerV1, [
        manager::EVT_HEAD_OPCODE => (head::ZwlrOutputHeadV1, ()),
    ]);
}

impl Dispatch<head::ZwlrOutputHeadV1, ()> for State {
    fn event(
        state: &mut Self,
        proxy: &head::ZwlrOutputHeadV1,
        event: head::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let current_of = |h: &Head, m: &mode::ZwlrOutputModeV1| {
            h.mode_proxies.iter().position(|p| p.id() == m.id())
        };
        let Some(h) = state.head_of(proxy) else {
            return;
        };
        match event {
            head::Event::Name { name } => h.name = name,
            head::Event::Enabled { enabled } => h.enabled = enabled != 0,
            head::Event::Mode { mode } => {
                h.mode_proxies.push(mode);
                h.modes.push(Mode::default());
            }
            head::Event::CurrentMode { mode } => h.current = current_of(h, &mode),
            head::Event::Transform { transform } => {
                use wayland_client::protocol::wl_output::Transform;
                h.quarter_turn = matches!(
                    transform.into_result(),
                    Ok(Transform::_90
                        | Transform::_270
                        | Transform::Flipped90
                        | Transform::Flipped270)
                );
            }
            head::Event::Finished => h.gone = true,
            _ => {}
        }
    }

    event_created_child!(State, head::ZwlrOutputHeadV1, [
        head::EVT_MODE_OPCODE => (mode::ZwlrOutputModeV1, ()),
    ]);
}

impl Dispatch<mode::ZwlrOutputModeV1, ()> for State {
    fn event(
        state: &mut Self,
        proxy: &mode::ZwlrOutputModeV1,
        event: mode::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(m) = state.mode_of(proxy) else {
            return;
        };
        match event {
            mode::Event::Size { width, height } => (m.width, m.height) = (width, height),
            mode::Event::Refresh { refresh } => m.refresh = refresh,
            mode::Event::Preferred => m.preferred = true,
            mode::Event::Finished => m.gone = true,
            _ => {}
        }
    }
}

impl Dispatch<config::ZwlrOutputConfigurationV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &config::ZwlrOutputConfigurationV1,
        event: config::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.outcome = match event {
            config::Event::Succeeded => Some(Outcome::Succeeded),
            config::Event::Failed => Some(Outcome::Failed),
            config::Event::Cancelled => Some(Outcome::Cancelled),
            _ => state.outcome,
        };
    }
}

impl Dispatch<config_head::ZwlrOutputConfigurationHeadV1, ()> for State {
    fn event(
        _: &mut Self,
        _: &config_head::ZwlrOutputConfigurationHeadV1,
        _: config_head::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(w: i32, h: i32, preferred: bool) -> Mode {
        Mode {
            width: w,
            height: h,
            refresh: 60_000,
            preferred,
            gone: false,
        }
    }

    #[test]
    fn lists_keep_mode_positions_as_ids() {
        let mut gone = mode(800, 600, false);
        gone.gone = true;
        let head = Head {
            name: "DP-1".into(),
            enabled: true,
            current: Some(2),
            modes: vec![mode(1920, 1080, true), gone, mode(1280, 720, false)],
            ..Head::default()
        };
        let list = list_of(&head);
        assert!(list.can_switch);
        assert_eq!(list.modes.len(), 2);
        assert_eq!(list.modes[0].id, 0);
        assert!(list.modes[0].preferred && !list.modes[0].current);
        assert_eq!(list.modes[1].id, 2);
        assert_eq!((list.modes[1].width, list.modes[1].height), (1280, 720));
        assert!(list.modes[1].current);
    }
}
