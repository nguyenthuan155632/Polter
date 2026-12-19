//! The tabs of a shared terminal window in the API: the list in the answers that share a
//! window, the watch that keeps viewers current, and `POST /api/sessions/<id>/tab`.

use std::sync::Arc;

use polter_json::Object;
use polter_media::StreamHub;

use super::{window_gone, Host, HostError, HostResult};
use crate::tabs::{read_tab_ref, TabError, TabHooks, TabWatch, Terminals, TAB_POLL};
use crate::window::{WindowReport, WindowShares};

/// The watch of the tabs of the windows the sessions of `media` share.
pub(super) fn tab_watch(shares: &Arc<WindowShares>, media: &StreamHub) -> Arc<TabWatch> {
    let terminals = Terminals::live(shares.system().clone());
    let (sessions, followed, lookup) = (media.clone(), media.clone(), shares.clone());
    let hooks = TabHooks {
        shared: Box::new(move |session, follow| {
            let source = match follow {
                true => followed.follow_window(session)?,
                false => sessions.session_source(session)?,
            };
            Some(source.window_id().and_then(|id| lookup.current(id)))
        }),
        post: Box::new({
            let media = media.clone();
            move |session, text| media.post(session, text)
        }),
    };
    TabWatch::new(terminals, hooks, Some(TAB_POLL))
}

impl Host {
    /// Session `session` shares `shared` now: adds the window's tabs to its answer `json`
    /// (`"tabs": [...]`, empty when it has none) and watches them for the viewer.
    pub(super) fn watch_tabs(&self, session: &str, shared: &WindowReport, json: &mut Object) {
        let Some(tabs) = &self.tabs else {
            return;
        };
        tabs.watch(session);
        json.insert("tabs", tabs.answer(session, &shared.window));
    }

    /// Switches the terminal a session shares to a tab: `{"tab": "<id>", "title": "<seen>"}`.
    /// Answers `{"window": "<id>", "tabs": [...]}` with the window shown then (another one
    /// after a native tab switch, of which the viewer heard with `moved` first).
    pub(super) fn session_tab(&self, session: &str, body: &Object) -> HostResult<Object> {
        let Some(tabs) = &self.tabs else {
            return Err(HostError::new("This computer cannot switch tabs.", 404));
        };
        let Some(tab) = read_tab_ref(body) else {
            return Err(HostError::new("Send the tab to show.", 400));
        };
        // On the request's thread, never the main one: the switch waits for the tab to show.
        let (window, list) = tabs.switch(session, &tab).map_err(|error| match error {
            TabError::SessionGone => HostError::new("The session has ended.", 404),
            TabError::NoWindow => window_gone(),
            TabError::NoTabs | TabError::NoSuchTab => {
                HostError::new("That tab is no longer open.", 404)
            }
            TabError::Refused => HostError::new("The tab could not be shown.", 409),
        })?;
        Ok(polter_json::object! {
            "window" => window.id.to_string(),
            "tabs" => list.to_json(),
        })
    }
}
