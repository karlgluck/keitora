//! The drawer's Hosts section: the other machines rex lists, which of them the home uses,
//! and how each connection stands. A host is added, removed or given a new identity only
//! by the user's own press and a confirm; nothing here happens by itself. A connected host
//! offers "New lane…".
//!
//! Hosts are listed by the user's own rex (`rex hosts`). Keitora adds none, and never turns
//! on Tailscale or pairing. This has been run only against a test server on the same
//! machine.

use std::sync::Arc;

use futures::StreamExt;
use gpui_kit::base::TestTextExt;
use gpui_kit::prelude::*;
use gpui_kit::{div, px, Context, FontWeight, Render, SharedString, Task, TestSupportExt, Window};
use keitora_surfaces::hosts::{ADD_HOST_WARNING, NO_HOSTS_LISTED};
use keitora_surfaces::{Event, HostLink, HostRow, Hosts, Keitora};

use super::{level_color, note, section, section_title, Level, Stops};
use crate::assets::MONO_FONT;
use crate::dialog::confirm::{confirm, Choice, ConfirmOptions};
use crate::dialog::frame::{error_line, on, on_in, Button, Tone};
use crate::dialog::{remote_lane, Host};
use crate::ids;
use crate::theme::{hsla, RailTheme};

pub const TITLE: &str = "Hosts";
pub const LOADING: &str = "Reading rex's host list…";
pub const REFRESH: &str = "Refresh";
pub const ADD: &str = "Add…";
pub const REMOVE: &str = "Remove";
pub const ACCEPT: &str = "Accept new identity…";
pub const NEW_LANE: &str = "New lane…";
/// Said under the title: what a host is here, and that it has only been tried locally.
pub const INTRO: &str =
    "Other machines whose rex server this home opens lanes on. You make a machine reachable \
     yourself, through rex. Run so far only against a test server on this machine.";

/// What a row says beside the host's label.
pub fn row_detail(h: &HostRow) -> String {
    if h.local {
        return "this machine".into();
    }
    let lanes = match h.lanes {
        0 => String::new(),
        1 => ", 1 lane".into(),
        n => format!(", {n} lanes"),
    };
    match &h.link {
        Some(link) => format!("{}{lanes}", link.label()),
        None if h.endpoint.is_none() => "no address this version connects to".into(),
        None => "not used".into(),
    }
}

/// The colour level of a row's detail.
pub fn row_level(h: &HostRow) -> Level {
    match &h.link {
        Some(HostLink::Unreachable | HostLink::IdentityChanged { .. }) => Level::Error,
        _ => Level::Muted,
    }
}

/// Which actions a row offers, in the order drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowAction {
    Add,
    NewLane,
    Accept,
    Remove,
}

pub fn row_actions(h: &HostRow) -> Vec<RowAction> {
    if h.local {
        return Vec::new();
    }
    if !h.used {
        return if h.listed && h.endpoint.is_some() {
            vec![RowAction::Add]
        } else {
            Vec::new()
        };
    }
    let mut actions = Vec::new();
    match &h.link {
        Some(HostLink::Connected) => actions.push(RowAction::NewLane),
        Some(HostLink::IdentityChanged { .. }) => actions.push(RowAction::Accept),
        _ => {}
    }
    if h.lanes == 0 {
        actions.push(RowAction::Remove);
    }
    actions
}

/// The confirm before a host is added: what adding it means.
pub fn add_confirm(h: &HostRow) -> ConfirmOptions {
    let at = h.endpoint.as_deref().unwrap_or("its address");
    ConfirmOptions::new(
        format!("Add {}?", h.label),
        format!(
            "{ADD_HOST_WARNING}\n\nKeitora will connect to {at} and keep the identity that \
             server names. It only touches the lanes it opens there itself."
        ),
        "Add host",
    )
}

/// The confirm before a changed identity is taken: the old one and the one found.
pub fn accept_confirm(h: &HostRow) -> ConfirmOptions {
    let old = h.host_id.as_deref().unwrap_or("none");
    let found = match &h.link {
        Some(HostLink::IdentityChanged { found: Some(f) }) => f.as_str(),
        _ => "none",
    };
    ConfirmOptions::new(
        format!("Another machine answers as {}", h.label),
        format!(
            "The server at this host's address is not the one that was added.\n\nKept \
             identity:\n{old}\n\nIdentity it names now:\n{found}\n\nAccept only if you \
             replaced or reinstalled that machine yourself. Keitora will then run programs \
             on the machine that answers."
        ),
        "Accept new identity",
    )
    .danger()
}

pub struct HostsSection {
    hosts: Arc<dyn Hosts>,
    rows: Option<Vec<HostRow>>,
    error: Option<SharedString>,
    busy: bool,
    stops: Stops,
    _events: Task<()>,
}

impl HostsSection {
    pub fn new(keitora: &Keitora, cx: &mut Context<Self>) -> Self {
        let mut events = keitora.subscribe();
        // A host's state changes on its own (it stops answering, it comes back).
        let follow = cx.spawn(async move |this, cx| {
            while let Some(event) = events.next().await {
                if event == Event::HostsChanged
                    && this.update(cx, |s: &mut Self, cx| s.reload(cx)).is_err()
                {
                    return;
                }
            }
        });
        let mut section = HostsSection {
            hosts: Arc::clone(&keitora.hosts),
            rows: None,
            error: None,
            busy: false,
            stops: Stops::default(),
            _events: follow,
        };
        section.reload(cx);
        section
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        let read = self.hosts.hosts_list();
        cx.spawn(async move |this, cx| {
            let rows = read.await;
            let _ = this.update(cx, |s, cx| {
                match rows {
                    Ok(rows) => {
                        s.rows = Some(rows);
                    }
                    Err(e) => {
                        s.rows.get_or_insert_with(Vec::new);
                        s.error = Some(e.message().to_string().into());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Runs one host action after its confirm, then reads the list again.
    fn act<T: 'static>(
        &mut self,
        ask: Option<(Host, ConfirmOptions)>,
        call: impl FnOnce(&dyn Hosts) -> keitora_surfaces::BackendFuture<T> + 'static,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        self.error = None;
        let hosts = Arc::clone(&self.hosts);
        cx.spawn(async move |this, cx| {
            if let Some((host, opts)) = ask {
                let asked = cx.update(|cx| confirm(&host, opts, cx));
                if asked.await != Choice::Confirm {
                    return;
                }
            }
            if this.update(cx, |s, cx| s.set_busy(true, cx)).is_err() {
                return;
            }
            let done = call(hosts.as_ref()).await;
            let _ = this.update(cx, |s, cx| {
                if let Err(e) = done {
                    s.error = Some(e.message().to_string().into());
                }
                s.set_busy(false, cx);
                s.reload(cx);
            });
        })
        .detach();
    }

    /// The rows as last read, once the list has come.
    #[cfg(any(test, feature = "perf"))]
    pub fn rows(&self) -> Option<&[HostRow]> {
        self.rows.as_deref()
    }

    /// The refusal the section shows, if its last action was refused.
    #[cfg(any(test, feature = "perf"))]
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Press `action` on the row of host `label`, as its button does: refused when the row
    /// does not offer it now. (A scripted run presses through here.)
    #[cfg(any(test, feature = "perf"))]
    pub fn press(
        &mut self,
        label: &str,
        action: RowAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let row = (self.rows.iter().flatten())
            .find(|h| h.label == label)
            .cloned()
            .ok_or_else(|| format!("no host {label} is listed"))?;
        if self.busy || !row_actions(&row).contains(&action) {
            return Err(format!(
                "{label} ({}) does not offer {action:?} now",
                row_detail(&row)
            ));
        }
        match action {
            RowAction::Add => self.add(&row, window, cx),
            RowAction::NewLane => self.new_lane(&row, window, cx),
            RowAction::Accept => self.accept(&row, window, cx),
            RowAction::Remove => self.remove(&row, cx),
        }
        Ok(())
    }

    fn set_busy(&mut self, busy: bool, cx: &mut Context<Self>) {
        self.busy = busy;
        cx.notify();
    }

    fn add(&mut self, row: &HostRow, window: &mut Window, cx: &mut Context<Self>) {
        let host = Host::for_window(window, cx);
        let label = row.label.clone();
        self.act(
            Some((host, add_confirm(row))),
            move |h| h.host_add(&label),
            cx,
        );
    }

    fn accept(&mut self, row: &HostRow, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = row.host_id.clone() else {
            return;
        };
        let host = Host::for_window(window, cx);
        self.act(
            Some((host, accept_confirm(row))),
            move |h| h.host_accept_identity(&id),
            cx,
        );
    }

    fn remove(&mut self, row: &HostRow, cx: &mut Context<Self>) {
        let Some(id) = row.host_id.clone() else {
            return;
        };
        self.act(None, move |h| h.host_remove(&id), cx);
    }

    fn new_lane(&mut self, row: &HostRow, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = row.host_id.clone() else {
            return;
        };
        let host = Host::for_window(window, cx);
        let asked = remote_lane::ask(&host, Arc::clone(&self.hosts), id, row.label.clone(), cx);
        cx.spawn(async move |this, cx| {
            if asked.await.is_some() {
                let _ = this.update(cx, |s, cx| s.reload(cx));
            }
        })
        .detach();
    }
}

fn mono_line(text: impl Into<SharedString>, t: &RailTheme) -> gpui_kit::Div {
    let text = text.into();
    div()
        .font_family(MONO_FONT)
        .text_size(px(10.5))
        .text_color(hsla(t.tx3))
        .child(div().child(text.clone()).test_text(text))
}

impl Render for HostsSection {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *RailTheme::of(cx);
        let this = cx.weak_entity();
        let busy = self.busy;
        let stops = &mut self.stops;
        let rows = self.rows.clone();
        let loading = rows.is_none().then(|| note(LOADING, &t));
        let rows = rows.unwrap_or_default();
        let none_listed = (!rows.is_empty() || loading.is_none()) && rows.iter().all(|h| h.local);
        let drawn: Vec<_> = rows
            .iter()
            .map(|h| {
                let detail = row_detail(h);
                let head = div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(12.))
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(hsla(t.tx1))
                            .child(h.label.clone())
                            .test_text(h.label.clone()),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(hsla(level_color(row_level(h), &t)))
                            .child(detail.clone())
                            .test_text(detail),
                    );
                let buttons: Vec<_> = row_actions(h)
                    .into_iter()
                    .map(|action| {
                        let row = h.clone();
                        let (id, label, tone) = match action {
                            RowAction::Add => (ids::settings_host_add(&h.label), ADD, Tone::Ghost),
                            RowAction::NewLane => {
                                (ids::settings_host_lane(&h.label), NEW_LANE, Tone::Accent)
                            }
                            RowAction::Accept => {
                                (ids::settings_host_accept(&h.label), ACCEPT, Tone::Danger)
                            }
                            RowAction::Remove => {
                                (ids::settings_host_remove(&h.label), REMOVE, Tone::Ghost)
                            }
                        };
                        let button = Button::new(id.clone(), label, tone)
                            .disabled(busy)
                            .focus(stops.of(id, cx));
                        match action {
                            RowAction::Add => {
                                button.on_click(on_in(&this, move |s, w, cx| s.add(&row, w, cx)))
                            }
                            RowAction::NewLane => button
                                .on_click(on_in(&this, move |s, w, cx| s.new_lane(&row, w, cx))),
                            RowAction::Accept => {
                                button.on_click(on_in(&this, move |s, w, cx| s.accept(&row, w, cx)))
                            }
                            RowAction::Remove => {
                                button.on_click(on(&this, move |s, cx| s.remove(&row, cx)))
                            }
                        }
                    })
                    .collect();
                div()
                    .id(ids::settings_host(&h.label))
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(head)
                    .children(h.endpoint.clone().map(|e| mono_line(e, &t).truncate()))
                    .children(
                        (h.used && !h.local)
                            .then(|| h.host_id.clone())
                            .flatten()
                            .map(|id| mono_line(format!("identity {id}"), &t).truncate()),
                    )
                    .when(!buttons.is_empty(), |d| {
                        d.child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap(px(8.))
                                .mt(px(4.))
                                .children(buttons),
                        )
                    })
                    .test_support()
                    .into_any_element()
            })
            .collect();
        let refresh = Button::new(ids::SETTINGS_HOSTS_REFRESH, REFRESH, Tone::Ghost)
            .disabled(busy)
            .focus(stops.of(ids::SETTINGS_HOSTS_REFRESH, cx))
            .on_click(on(&this, |s, cx| s.reload(cx)));
        section(ids::SETTINGS_HOSTS)
            .child(section_title(ids::SETTINGS_HOSTS, TITLE, &t))
            .child(note(INTRO, &t))
            .children(loading)
            .children(drawn)
            .children(none_listed.then(|| note(NO_HOSTS_LISTED, &t)))
            .children(
                self.error
                    .clone()
                    .map(|e| error_line(ids::SETTINGS_HOSTS_ERROR, e, cx)),
            )
            .child(div().flex().flex_wrap().gap(px(8.)).child(refresh))
            .test_support()
    }
}

/// What the section's rows say and offer; the drawing is `render`'s.
#[cfg(test)]
mod tests {
    use super::*;

    fn row(label: &str, used: bool, link: Option<HostLink>, lanes: u32) -> HostRow {
        HostRow {
            label: label.into(),
            host_id: Some(format!("id-{label}")),
            endpoint: Some(format!("https://{label}.example.com")),
            used,
            local: false,
            listed: true,
            link,
            lanes,
        }
    }

    #[test]
    fn a_row_says_its_state_and_its_lanes() {
        assert_eq!(row_detail(&row("host-a", false, None, 0)), "not used");
        let connected = row("host-a", true, Some(HostLink::Connected), 2);
        assert_eq!(row_detail(&connected), "connected, 2 lanes");
        let down = row("host-b", true, Some(HostLink::Unreachable), 1);
        assert_eq!(row_detail(&down), "unreachable, 1 lane");
        assert_eq!(row_level(&down), Level::Error);
        assert_eq!(row_level(&connected), Level::Muted);
        let mut local = row("this-machine", true, Some(HostLink::Connected), 0);
        local.local = true;
        assert_eq!(row_detail(&local), "this machine");
        let mut no_address = row("host-e", false, None, 0);
        no_address.endpoint = None;
        assert_eq!(
            row_detail(&no_address),
            "no address this version connects to"
        );
    }

    #[test]
    fn a_row_offers_only_what_its_state_allows() {
        use RowAction::*;
        assert_eq!(row_actions(&row("host-a", false, None, 0)), [Add]);
        let connected = row("host-a", true, Some(HostLink::Connected), 0);
        assert_eq!(row_actions(&connected), [NewLane, Remove]);
        // A host with a lane is not removed, and one that does not answer takes no lane.
        let busy = row("host-a", true, Some(HostLink::Connected), 1);
        assert_eq!(row_actions(&busy), [NewLane]);
        let down = row("host-b", true, Some(HostLink::Unreachable), 1);
        assert_eq!(row_actions(&down), []);
        let changed = row(
            "host-c",
            true,
            Some(HostLink::IdentityChanged { found: None }),
            0,
        );
        assert_eq!(row_actions(&changed), [Accept, Remove]);
        let mut local = row("this-machine", true, Some(HostLink::Connected), 0);
        local.local = true;
        assert_eq!(row_actions(&local), []);
        let mut no_address = row("host-e", false, None, 0);
        no_address.endpoint = None;
        assert_eq!(row_actions(&no_address), []);
    }

    #[test]
    fn adding_a_host_says_it_lets_keitora_run_programs_there() {
        let opts = add_confirm(&row("host-a", false, None, 0));
        assert!(opts.body.contains(ADD_HOST_WARNING), "{}", opts.body);
        assert!(opts.body.contains("https://host-a.example.com"));
        assert_eq!(opts.confirm_label.as_ref(), "Add host");
    }

    #[test]
    fn accepting_an_identity_shows_the_old_one_and_the_new() {
        let changed = row(
            "host-c",
            true,
            Some(HostLink::IdentityChanged {
                found: Some("id-other".into()),
            }),
            0,
        );
        let opts = accept_confirm(&changed);
        assert!(opts.body.contains("id-host-c"), "{}", opts.body);
        assert!(opts.body.contains("id-other"), "{}", opts.body);
        assert_eq!(opts.tone, Tone::Danger);
    }
}
