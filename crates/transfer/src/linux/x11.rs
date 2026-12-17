//! The X11 CLIPBOARD selection. A thread with its own connection and window owns the
//! selection while our content is on it, answers other clients (with INCR for large content),
//! reads other owners' content, and hears of new owners through XFixes.

use std::collections::HashMap;
use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::xfixes::{self, ConnectionExt as _, SelectionEventMask};
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ChangeWindowAttributesAux, ConnectionExt as _, CreateWindowAux, EventMask,
    PropMode, Property, SelectionNotifyEvent, SelectionRequestEvent, Timestamp, Window,
    WindowClass, SELECTION_NOTIFY_EVENT,
};
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;
use x11rb::NONE;

use super::backend::{
    drain_pipe, poke_pipe, wait_readable, wake_pipe, ClipboardBackend, Listener, Offer, ReadError,
};

/// How long an owner has to answer one request (and each INCR chunk).
const ANSWER_TIME: Duration = Duration::from_secs(2);
/// How long a client reading our content incrementally may pause.
const INCR_IDLE: Duration = Duration::from_secs(10);
/// Content above this size is sent incrementally.
const INCR_CHUNK: usize = 256 * 1024;
/// Longest wait for the backend thread to answer a call.
const CALL_TIME: Duration = Duration::from_secs(30);

fn err(e: impl std::fmt::Display) -> String {
    format!("X11 clipboard: {e}")
}

enum Call {
    Types(Sender<Result<Vec<String>, String>>),
    Read(String, usize, Sender<Result<Option<Vec<u8>>, ReadError>>),
    Write(Offer, Sender<Result<(), String>>),
    Stop,
}

/// The X11 clipboard backend; the work happens on its thread.
pub(crate) struct X11Clipboard {
    calls: Mutex<Sender<Call>>,
    wake: OwnedFd,
    listener: Arc<Mutex<Option<Listener>>>,
}

impl X11Clipboard {
    pub(crate) fn open() -> Result<Self, String> {
        let (wake_read, wake_write) = wake_pipe().map_err(err)?;
        let listener: Arc<Mutex<Option<Listener>>> = Arc::new(Mutex::new(None));
        let mut worker = Worker::connect(listener.clone())?;
        let (tx, rx) = channel();
        std::thread::Builder::new()
            .name("clipboard-x11".into())
            .spawn(move || worker.run(rx, wake_read))
            .map_err(err)?;
        Ok(Self {
            calls: Mutex::new(tx),
            wake: wake_write,
            listener,
        })
    }

    fn call<T>(&self, make: impl FnOnce(Sender<T>) -> Call) -> Option<T> {
        let (tx, rx) = channel();
        {
            let calls = self.calls.lock().unwrap_or_else(|e| e.into_inner());
            calls.send(make(tx)).ok()?;
        }
        poke_pipe(self.wake.as_raw_fd());
        rx.recv_timeout(CALL_TIME).ok()
    }
}

impl Drop for X11Clipboard {
    fn drop(&mut self) {
        let calls = self.calls.lock().unwrap_or_else(|e| e.into_inner());
        let _ = calls.send(Call::Stop);
        poke_pipe(self.wake.as_raw_fd());
    }
}

impl ClipboardBackend for X11Clipboard {
    fn types(&self) -> Result<Vec<String>, String> {
        self.call(Call::Types)
            .unwrap_or_else(|| Err(err("no answer")))
    }

    fn read(&self, type_name: &str, limit: usize) -> Result<Option<Vec<u8>>, ReadError> {
        let name = type_name.to_string();
        self.call(|tx| Call::Read(name, limit, tx))
            .unwrap_or_else(|| Err(ReadError::Failed(err("no answer"))))
    }

    fn write(&self, offer: Offer) -> Result<(), String> {
        self.call(|tx| Call::Write(offer, tx))
            .unwrap_or_else(|| Err(err("no answer")))
    }

    fn set_listener(&self, listener: Option<Listener>) {
        *self.listener.lock().unwrap_or_else(|e| e.into_inner()) = listener;
    }
}

/// A client reading our content incrementally.
struct Outgoing {
    requestor: Window,
    property: Atom,
    kind: Atom,
    data: Arc<Vec<u8>>,
    sent: usize,
    idle_until: Instant,
}

/// Our content: each target with its bytes.
type Entries = Vec<(Atom, Arc<Vec<u8>>)>;

struct Atoms {
    clipboard: Atom,
    targets: Atom,
    timestamp: Atom,
    incr: Atom,
    utf8: Atom,
    string: Atom,
    text: Atom,
    integer: Atom,
    atom: Atom,
    transfer: Atom,
    stamp: Atom,
}

struct Worker {
    conn: RustConnection,
    window: Window,
    atoms: Atoms,
    names: HashMap<Atom, String>,
    ids: HashMap<String, Atom>,
    offer: Option<(Entries, Timestamp)>,
    outgoing: Vec<Outgoing>,
    listener: Arc<Mutex<Option<Listener>>>,
    max_property: usize,
}

impl Worker {
    fn connect(listener: Arc<Mutex<Option<Listener>>>) -> Result<Self, String> {
        let (conn, screen) = x11rb::connect(None).map_err(err)?;
        let root = conn
            .setup()
            .roots
            .get(screen)
            .ok_or_else(|| err("no screen"))?
            .root;
        let window = conn.generate_id().map_err(err)?;
        conn.create_window(
            0,
            window,
            root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            0,
            &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        )
        .map_err(err)?;
        let intern = |name: &str| -> Result<Atom, String> {
            Ok(conn
                .intern_atom(false, name.as_bytes())
                .map_err(err)?
                .reply()
                .map_err(err)?
                .atom)
        };
        let atoms = Atoms {
            clipboard: intern("CLIPBOARD")?,
            targets: intern("TARGETS")?,
            timestamp: intern("TIMESTAMP")?,
            incr: intern("INCR")?,
            utf8: intern("UTF8_STRING")?,
            string: AtomEnum::STRING.into(),
            text: intern("TEXT")?,
            integer: AtomEnum::INTEGER.into(),
            atom: AtomEnum::ATOM.into(),
            transfer: intern("POLTER_CLIPBOARD")?,
            stamp: intern("POLTER_STAMP")?,
        };
        if conn
            .extension_information(xfixes::X11_EXTENSION_NAME)
            .map_err(err)?
            .is_some()
        {
            conn.xfixes_query_version(5, 0)
                .map_err(err)?
                .reply()
                .map_err(err)?;
            conn.xfixes_select_selection_input(
                window,
                atoms.clipboard,
                SelectionEventMask::SET_SELECTION_OWNER
                    | SelectionEventMask::SELECTION_WINDOW_DESTROY
                    | SelectionEventMask::SELECTION_CLIENT_CLOSE,
            )
            .map_err(err)?;
        }
        conn.flush().map_err(err)?;
        let max_property = conn.maximum_request_bytes().saturating_sub(64).max(4096);
        Ok(Self {
            conn,
            window,
            atoms,
            names: HashMap::new(),
            ids: HashMap::new(),
            offer: None,
            outgoing: Vec::new(),
            listener,
            max_property,
        })
    }

    fn run(&mut self, calls: Receiver<Call>, wake: OwnedFd) {
        let xfd = self.conn.stream().as_raw_fd();
        loop {
            if self.pump().is_err() {
                return;
            }
            loop {
                match calls.try_recv() {
                    Ok(Call::Stop) | Err(std::sync::mpsc::TryRecvError::Disconnected) => return,
                    Ok(call) => self.answer(call),
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                }
            }
            let _ = self.conn.flush();
            let ready = wait_readable(&[xfd, wake.as_raw_fd()], 1000);
            if ready.get(1) == Some(&true) {
                drain_pipe(wake.as_raw_fd());
            }
        }
    }

    /// Handles every event already received.
    fn pump(&mut self) -> Result<(), String> {
        while let Some(event) = self.conn.poll_for_event().map_err(err)? {
            self.handle(event);
        }
        let now = Instant::now();
        self.outgoing.retain(|o| o.idle_until > now);
        Ok(())
    }

    fn answer(&mut self, call: Call) {
        match call {
            Call::Types(tx) => {
                let _ = tx.send(self.types());
            }
            Call::Read(name, limit, tx) => {
                let _ = tx.send(self.read(&name, limit));
            }
            Call::Write(offer, tx) => {
                let _ = tx.send(self.write(offer));
            }
            Call::Stop => {}
        }
    }

    fn atom(&mut self, name: &str) -> Result<Atom, String> {
        if let Some(&atom) = self.ids.get(name) {
            return Ok(atom);
        }
        let atom = self
            .conn
            .intern_atom(false, name.as_bytes())
            .map_err(err)?
            .reply()
            .map_err(err)?
            .atom;
        self.ids.insert(name.to_string(), atom);
        self.names.insert(atom, name.to_string());
        Ok(atom)
    }

    fn name(&mut self, atom: Atom) -> Option<String> {
        if let Some(name) = self.names.get(&atom) {
            return Some(name.clone());
        }
        let reply = self.conn.get_atom_name(atom).ok()?.reply().ok()?;
        let name = String::from_utf8(reply.name).ok()?;
        self.names.insert(atom, name.clone());
        self.ids.insert(name.clone(), atom);
        Some(name)
    }

    fn owner(&self) -> Result<Window, String> {
        Ok(self
            .conn
            .get_selection_owner(self.atoms.clipboard)
            .map_err(err)?
            .reply()
            .map_err(err)?
            .owner)
    }

    fn own_offer(&self) -> Option<&Entries> {
        self.offer.as_ref().map(|(o, _)| o)
    }

    fn types(&mut self) -> Result<Vec<String>, String> {
        let owner = self.owner()?;
        if owner == NONE {
            return Ok(Vec::new());
        }
        let atoms: Vec<Atom> = if owner == self.window {
            self.own_offer()
                .map(|o| o.iter().map(|(a, _)| *a).collect())
                .unwrap_or_default()
        } else {
            match self.convert(self.atoms.targets, 64 * 1024) {
                Ok(Some((_, data))) => data
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|c| u32::from_ne_bytes(*c))
                    .collect(),
                Ok(None) => Vec::new(),
                Err(ReadError::TooLarge) => Vec::new(),
                Err(ReadError::Failed(why)) => return Err(why),
            }
        };
        Ok(atoms.into_iter().filter_map(|a| self.name(a)).collect())
    }

    fn read(&mut self, name: &str, limit: usize) -> Result<Option<Vec<u8>>, ReadError> {
        let target = self.atom(name).map_err(ReadError::Failed)?;
        let owner = self.owner().map_err(ReadError::Failed)?;
        if owner == NONE {
            return Ok(None);
        }
        if owner == self.window {
            let data = self
                .own_offer()
                .and_then(|o| o.iter().find(|(a, _)| *a == target))
                .map(|(_, d)| d.as_ref().clone());
            return match data {
                Some(d) if d.len() > limit => Err(ReadError::TooLarge),
                other => Ok(other),
            };
        }
        Ok(self.convert(target, limit)?.map(|(_, data)| data))
    }

    /// Waits for an event matching `want`, handling the others, until `deadline`.
    fn wait_for(
        &mut self,
        deadline: Instant,
        want: impl Fn(&Event) -> bool,
    ) -> Result<Option<Event>, String> {
        let xfd = self.conn.stream().as_raw_fd();
        loop {
            while let Some(event) = self.conn.poll_for_event().map_err(err)? {
                if want(&event) {
                    return Ok(Some(event));
                }
                self.handle(event);
            }
            let now = Instant::now();
            if now >= deadline {
                return Ok(None);
            }
            self.conn.flush().map_err(err)?;
            let left = (deadline - now).as_millis().clamp(1, 1000) as i32;
            wait_readable(&[xfd], left);
        }
    }

    /// Asks the owner for the selection in `target`; follows INCR.
    fn convert(
        &mut self,
        target: Atom,
        limit: usize,
    ) -> Result<Option<(Atom, Vec<u8>)>, ReadError> {
        let failed = |e: String| ReadError::Failed(e);
        let (window, clipboard, property) =
            (self.window, self.atoms.clipboard, self.atoms.transfer);
        self.conn
            .delete_property(window, property)
            .map_err(|e| failed(err(e)))?;
        self.conn
            .convert_selection(window, clipboard, target, property, x11rb::CURRENT_TIME)
            .map_err(|e| failed(err(e)))?;
        self.conn.flush().map_err(|e| failed(err(e)))?;
        let notice = self
            .wait_for(Instant::now() + ANSWER_TIME, |e| {
                matches!(e, Event::SelectionNotify(n) if n.requestor == window && n.selection == clipboard)
            })
            .map_err(failed)?;
        let Some(Event::SelectionNotify(notice)) = notice else {
            return Err(failed(err("the clipboard owner did not answer")));
        };
        if notice.property == NONE {
            return Ok(None);
        }
        let reply = self
            .conn
            .get_property(true, window, property, AtomEnum::ANY, 0, u32::MAX / 4)
            .map_err(|e| failed(err(e)))?
            .reply()
            .map_err(|e| failed(err(e)))?;
        if reply.type_ != self.atoms.incr {
            if reply.value.len() > limit {
                return Err(ReadError::TooLarge);
            }
            return Ok(Some((reply.type_, reply.value)));
        }
        // INCR: each deletion asks for the next chunk; an empty chunk ends the transfer.
        self.conn.flush().map_err(|e| failed(err(e)))?;
        let mut data = Vec::new();
        let mut kind = NONE;
        loop {
            let event = self
                .wait_for(Instant::now() + ANSWER_TIME, |e| {
                    matches!(e, Event::PropertyNotify(p)
                        if p.window == window && p.atom == property && p.state == Property::NEW_VALUE)
                })
                .map_err(failed)?;
            if event.is_none() {
                return Err(failed(err("the clipboard owner stopped sending")));
            }
            let chunk = self
                .conn
                .get_property(true, window, property, AtomEnum::ANY, 0, u32::MAX / 4)
                .map_err(|e| failed(err(e)))?
                .reply()
                .map_err(|e| failed(err(e)))?;
            self.conn.flush().map_err(|e| failed(err(e)))?;
            if chunk.value.is_empty() {
                return Ok(Some((kind, data)));
            }
            kind = chunk.type_;
            if data.len() + chunk.value.len() > limit {
                // Stop listening; the owner gives up when its property is not deleted.
                return Err(ReadError::TooLarge);
            }
            data.extend_from_slice(&chunk.value);
        }
    }

    /// A server timestamp, from a property change on our window.
    fn now_stamp(&mut self) -> Result<Timestamp, String> {
        let (window, stamp) = (self.window, self.atoms.stamp);
        self.conn
            .change_property8(PropMode::APPEND, window, stamp, AtomEnum::STRING, &[])
            .map_err(err)?;
        self.conn.flush().map_err(err)?;
        let event = self.wait_for(
            Instant::now() + ANSWER_TIME,
            |e| matches!(e, Event::PropertyNotify(p) if p.window == window && p.atom == stamp),
        )?;
        match event {
            Some(Event::PropertyNotify(p)) => Ok(p.time),
            _ => Ok(x11rb::CURRENT_TIME),
        }
    }

    fn write(&mut self, offer: Offer) -> Result<(), String> {
        let mut entries = Vec::with_capacity(offer.len());
        for (name, data) in offer {
            entries.push((self.atom(&name)?, data));
        }
        let time = self.now_stamp()?;
        self.offer = Some((entries, time));
        self.conn
            .set_selection_owner(self.window, self.atoms.clipboard, time)
            .map_err(err)?;
        if self.owner()? != self.window {
            self.offer = None;
            return Err(err("another program holds the clipboard"));
        }
        Ok(())
    }

    fn notify(&self) {
        let listener = self
            .listener
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(listener) = listener {
            listener();
        }
    }

    fn handle(&mut self, event: Event) {
        match event {
            Event::SelectionRequest(request) => self.serve(&request),
            Event::SelectionClear(clear) if clear.selection == self.atoms.clipboard => {
                self.offer = None;
            }
            Event::XfixesSelectionNotify(notice) if notice.selection == self.atoms.clipboard => {
                if notice.owner != self.window {
                    self.offer = None;
                    self.notify();
                }
            }
            Event::PropertyNotify(p) if p.state == Property::DELETE => {
                self.send_next(p.window, p.atom)
            }
            _ => {}
        }
    }

    fn refuse(&self, request: &SelectionRequestEvent) {
        self.reply(request, NONE);
    }

    fn reply(&self, request: &SelectionRequestEvent, property: Atom) {
        let event = SelectionNotifyEvent {
            response_type: SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: request.time,
            requestor: request.requestor,
            selection: request.selection,
            target: request.target,
            property,
        };
        let _ = self
            .conn
            .send_event(false, request.requestor, EventMask::NO_EVENT, event);
        let _ = self.conn.flush();
    }

    fn serve(&mut self, request: &SelectionRequestEvent) {
        let Some((entries, since)) = self.offer.clone() else {
            return self.refuse(request);
        };
        if request.selection != self.atoms.clipboard
            || (request.time != x11rb::CURRENT_TIME && request.time < since)
        {
            return self.refuse(request);
        }
        // Obsolete clients leave the property empty and mean the target.
        let property = if request.property == NONE {
            request.target
        } else {
            request.property
        };
        let (requestor, target) = (request.requestor, request.target);
        let done = if target == self.atoms.targets {
            let mut list = vec![self.atoms.targets, self.atoms.timestamp];
            list.extend(entries.iter().map(|(a, _)| *a));
            self.conn
                .change_property32(
                    PropMode::REPLACE,
                    requestor,
                    property,
                    self.atoms.atom,
                    &list,
                )
                .is_ok()
        } else if target == self.atoms.timestamp {
            self.conn
                .change_property32(
                    PropMode::REPLACE,
                    requestor,
                    property,
                    self.atoms.integer,
                    &[since],
                )
                .is_ok()
        } else if let Some((_, data)) = entries.iter().find(|(a, _)| *a == target) {
            let kind = if target == self.atoms.text {
                self.atoms.utf8
            } else {
                target
            };
            let data = if target == self.atoms.string {
                Arc::new(latin1(data))
            } else {
                data.clone()
            };
            self.put(requestor, property, kind, data)
        } else {
            false
        };
        self.reply(request, if done { property } else { NONE });
    }

    /// Stores content on the requestor's property, incrementally when it is large.
    fn put(&mut self, requestor: Window, property: Atom, kind: Atom, data: Arc<Vec<u8>>) -> bool {
        let chunk = INCR_CHUNK.min(self.max_property);
        if data.len() <= chunk {
            return self
                .conn
                .change_property8(PropMode::REPLACE, requestor, property, kind, &data)
                .is_ok();
        }
        let watch = ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE);
        if self
            .conn
            .change_window_attributes(requestor, &watch)
            .is_err()
        {
            return false;
        }
        let size = u32::try_from(data.len()).unwrap_or(u32::MAX);
        let ok = self
            .conn
            .change_property32(
                PropMode::REPLACE,
                requestor,
                property,
                self.atoms.incr,
                &[size],
            )
            .is_ok();
        if ok {
            self.outgoing
                .retain(|o| !(o.requestor == requestor && o.property == property));
            self.outgoing.push(Outgoing {
                requestor,
                property,
                kind,
                data,
                sent: 0,
                idle_until: Instant::now() + INCR_IDLE,
            });
        }
        ok
    }

    /// The requestor deleted the property: the next chunk, or the empty one that ends it.
    fn send_next(&mut self, window: Window, property: Atom) {
        let chunk = INCR_CHUNK.min(self.max_property);
        let Some(index) = self
            .outgoing
            .iter()
            .position(|o| o.requestor == window && o.property == property)
        else {
            return;
        };
        let out = &mut self.outgoing[index];
        let end = (out.sent + chunk).min(out.data.len());
        let piece = out.data[out.sent..end].to_vec();
        let finished = piece.is_empty();
        out.sent = end;
        out.idle_until = Instant::now() + INCR_IDLE;
        let (kind, requestor) = (out.kind, out.requestor);
        let _ = self
            .conn
            .change_property8(PropMode::REPLACE, requestor, property, kind, &piece);
        let _ = self.conn.flush();
        if finished {
            self.outgoing.remove(index);
        }
    }
}

/// UTF-8 text as ISO 8859-1 for the `STRING` target; other characters become `?`.
fn latin1(utf8: &[u8]) -> Vec<u8> {
    String::from_utf8_lossy(utf8)
        .chars()
        .map(|c| u8::try_from(u32::from(c)).unwrap_or(b'?'))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn string_target_is_latin1() {
        assert_eq!(
            latin1("caf\u{e9} \u{111}".as_bytes()),
            b"caf\xe9 ?".to_vec()
        );
    }
}
