//! The home screen: enter an event code, or play an event joined before.

use echo_shared::api::{CODE_ALPHABET, CODE_LENGTH, normalize_code};
use gpui_kit::prelude::*;
use gpui_kit::*;
use jiff::{Timestamp, ZonedDateTime};
use rust_i18n::t;
use tokio::sync::mpsc::UnboundedSender;

use crate::events::Status;
use crate::tokens::*;
use crate::ui::{self, Look};
use crate::worker::{Command, Overview, Restore, Row, Task};

/// Files named in the restore question before "and 3 more".
const NAMED_FILES: usize = 5;

pub struct Home {
    commands: UnboundedSender<Command>,
    overview: Overview,
    /// The characters typed so far, without the dash.
    code: String,
    /// Waiting for the server to answer about the code.
    joining: bool,
    focus: FocusHandle,
    /// The code of the event whose page is open.
    open: Option<String>,
    /// Asking before the open event is deleted.
    removing: bool,
}

impl Home {
    pub fn new(commands: UnboundedSender<Command>, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle().tab_stop(true);
        Self { commands, overview: Overview::default(), code: String::new(), joining: false, focus, open: None, removing: false }
    }

    pub fn show(&mut self, overview: Overview, cx: &mut Context<Self>) {
        self.joining = false;
        // The code did its job once its event is in the list.
        if normalize_code(&self.code).is_some_and(|code| overview.events.iter().any(|event| event.code == code)) {
            self.code.clear();
        }
        self.removing = false;
        self.overview = overview;
        cx.notify();
    }

    pub fn focus_code(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
    }

    fn send(&self, command: Command) {
        let _ = self.commands.send(command);
    }

    fn can_join(&self) -> bool {
        self.code.len() == CODE_LENGTH && !self.joining
    }

    fn join(&mut self, cx: &mut Context<Self>) {
        if self.can_join() {
            self.joining = true;
            self.overview.code_error = None;
            self.send(Command::Join(self.code.clone()));
            cx.notify();
        }
    }

    /// Adds what was typed or pasted, skipping the dash and anything no code contains.
    fn enter(&mut self, typed: &str) {
        let typed = typed.chars().map(|c| c.to_ascii_uppercase()).filter(|c| u8::try_from(*c).is_ok_and(|c| CODE_ALPHABET.contains(&c)));
        let room = CODE_LENGTH - self.code.len();
        self.code.extend(typed.take(room));
    }

    fn key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let key = &event.keystroke;
        if key.key == "enter" {
            return self.join(cx);
        }
        // The server is answering about this code.
        if self.joining {
            return;
        }
        let before = self.code.clone();
        if key.modifiers.secondary(cx) {
            if key.key == "v" && let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                self.code.clear();
                self.enter(&text);
            }
        } else if key.key == "backspace" {
            self.code.pop();
        } else if let Some(typed) = &key.key_char {
            self.enter(typed);
        }
        if self.code != before {
            self.overview.code_error = None;
        }
        cx.notify();
    }

    fn code_field(&self, focused: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let mut letters = self.code.chars();
        let typed = self.code.len();
        ui::slots((0..CODE_LENGTH).map(move |index| ui::slot(letters.next(), focused && index == typed.min(CODE_LENGTH - 1))).collect())
            .id("code")
            .role(Role::TextInput)
            .aria_label(t!("event_code"))
            .aria_value(self.code.clone())
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .on_click(cx.listener(|this, _, window, cx| this.focus.focus(window, cx)))
            .cursor_text()
    }

    fn open(&mut self, code: Option<String>, cx: &mut Context<Self>) {
        self.open = code;
        self.overview.notice = None;
        cx.notify();
    }

    /// Install, Update or Play, whichever the event needs.
    fn action(&self, id: impl Into<ElementId>, event: &Row, primary: bool, window: &mut Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let label = match event.status {
            Status::Install(_) => t!("install"),
            Status::Update(_) => t!("update"),
            Status::Soon | Status::Closed | Status::Ready => t!("play"),
        };
        let look = match event.status {
            Status::Soon | Status::Closed => Look::Disabled,
            _ => Look::primary_if(primary),
        };
        let code = event.code.clone();
        ui::button(id, label.clone(), look, window, cx)
            .aria_label(format!("{label} {}", event.info.name))
            .when(look != Look::Disabled, |button| {
                button.on_click(cx.listener(move |this, _, _, _| this.send(Command::Play { code: code.clone(), repair: false })))
            })
    }

    fn event_row(&self, index: usize, event: &Row, primary: bool, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let action = self.action(("play", index), event, primary, window, cx);
        let code = event.code.clone();
        let name = ui::link(("open", index), event.info.name.clone(), window, cx)
            .on_click(cx.listener(move |this, _, _, cx| this.open(Some(code.clone()), cx)));
        ui::row(index, name, detail(event, &ZonedDateTime::now()), action)
    }

    fn event_page(&self, event: &Row, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let play = self.action("play", event, true, window, cx);
        let organiser = t!("organised_by", name = event.organiser);
        // The address has its own row below.
        let mut short = event.clone();
        short.info.address.clear();
        let detail = [detail(&short, &ZonedDateTime::now()), organiser.into()].into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>();
        let options: Vec<_> = event
            .options
            .iter()
            .enumerate()
            .map(|(index, (option, on))| {
                let (code, id, on) = (event.code.clone(), option.id.clone(), *on);
                let switch = ui::switch(("option", index), option.name.clone(), on, window, cx).on_click(cx.listener(move |this, _, _, _| {
                    this.send(Command::Choose { code: code.clone(), option: id.clone(), on: !on });
                }));
                ui::row(index, option.name.clone(), "", switch)
            })
            .collect();
        let code = event.code.clone();
        let commands = self.commands.clone();
        let amounts = [None, Some(2), Some(4), Some(6), Some(8), Some(12), Some(16)];
        let amounts = amounts.map(|amount| (amount, amount.map_or(t!("automatic").into(), |amount: u32| t!("gigabytes", size = amount).into())));
        let memory = ui::tabs("memory", amounts, event.memory_mb.map(|memory| memory / 1024), window, cx, move |amount, _, _| {
            let _ = commands.send(Command::SetMemory { code: code.clone(), memory_mb: amount.map(|amount| amount * 1024) });
        });
        let recommended = event.info.memory_mb.map(|memory| t!("recommended", size = memory / 1024).into_owned()).unwrap_or_default();
        let memory = ui::row(0, t!("game_memory").into_owned(), recommended, memory.aria_label(t!("game_memory")));
        let address = (!event.info.address.is_empty()).then(|| {
            let address = event.info.address.clone();
            let copy = ui::button("copy", t!("copy"), Look::Secondary, window, cx)
                .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(address.clone())));
            ui::row(0, t!("server_address").into_owned(), event.info.address.clone(), copy)
        });
        let remove = ui::button("remove", t!("remove"), Look::Secondary, window, cx).on_click(cx.listener(|this, _, _, cx| {
            this.removing = true;
            cx.notify();
        }));
        ui::page(event.info.name.clone())
            .child(ui::quiet(detail.join(" · ")).mt(px(-MD_PX)).mb(px(LG_PX)))
            .child(div().flex().child(play))
            .children(self.overview.notice.clone().map(|notice| ui::error(notice).mt(px(MD_PX))))
            .children(event.banner.clone().map(|banner| {
                img(banner).id("banner").mt(px(LG_PX)).w_full().max_w(rems(50.)).h(rems(16.)).object_fit(ObjectFit::Cover)
            }))
            .when(!event.info.description.is_empty(), |page| {
                page.child(div().mt(px(LG_PX)).max_w(rems(40.)).child(event.info.description.clone()))
            })
            .children(address.map(|address| address.mt(px(LG_PX))))
            .child(memory)
            .when(!options.is_empty(), |page| {
                page.child(ui::heading(t!("extras"), 20.).mt(px(XL_PX)).mb(px(SM_PX))).children(options)
            })
            .child(div().flex().mt(px(XL_PX)).child(remove))
    }

    fn remove(&self, event: &Row, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let cancel = ui::button("cancel", t!("cancel"), Look::Secondary, window, cx).on_click(cx.listener(|this, _, _, cx| {
            this.removing = false;
            cx.notify();
        }));
        let code = event.code.clone();
        let action = ui::button("confirm", t!("remove"), Look::Danger, window, cx)
            .on_click(cx.listener(move |this, _, _, _| this.send(Command::Remove(code.clone()))));
        let loss = if event.installed { t!("remove_loss") } else { t!("remove_code", code = event.code) };
        ui::dialog(t!("remove_title", name = event.info.name), ui::quiet(loss), cancel, action)
    }

    fn restore(&self, restore: &Restore, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let name = self.overview.events.iter().find(|event| event.code == restore.code).map_or("", |event| &event.info.name);
        let more = restore.files.len().saturating_sub(NAMED_FILES);
        let files = div()
            .flex()
            .flex_col()
            .children(restore.files.iter().take(NAMED_FILES).map(|file| div().truncate().child(file.clone())))
            .when(more > 0, |files| files.child(ui::quiet(t!("more_files", count = more))));
        let content = div().flex().flex_col().gap(px(MD_PX)).child(ui::quiet(t!("restore_loss"))).child(files);
        let cancel = ui::button("cancel", t!("cancel"), Look::Secondary, window, cx).on_click(cx.listener(|this, _, _, cx| {
            this.overview.restore = None;
            cx.notify();
        }));
        let code = restore.code.clone();
        let action = ui::button("restore", t!("restore"), Look::Danger, window, cx)
            .on_click(cx.listener(move |this, _, _, _| this.send(Command::Play { code: code.clone(), repair: true })));
        ui::dialog(t!("restore_title", name = name), content, cancel, action)
    }
}

/// When it starts, where, and what is left to download.
fn detail(event: &Row, now: &ZonedDateTime) -> String {
    let size = |bytes: u64| t!("megabytes", size = bytes.div_ceil(1_000_000)).into_owned();
    let starts = event.info.starts_at.and_then(|at| starts(at, now));
    let address = (!event.info.address.is_empty()).then(|| event.info.address.clone());
    let parts = match event.status {
        Status::Closed => vec![Some(t!("closed").into())],
        Status::Soon => vec![starts, Some(t!("not_ready").into())],
        Status::Install(bytes) | Status::Update(bytes) => vec![starts, Some(size(bytes))],
        Status::Ready => vec![starts, address],
    };
    parts.into_iter().flatten().collect::<Vec<_>>().join(" · ")
}

/// "Saturday 20:00" within a week, "3 January 20:00" later, nothing once it has started.
fn starts(at: i64, now: &ZonedDateTime) -> Option<String> {
    let at = Timestamp::from_second(at).ok()?.to_zoned_datetime(now.time_zone().clone());
    if at <= *now {
        return None;
    }
    let time = at.strftime("%H:%M");
    let name = |list: &str, index: i8| list.split(' ').nth(index as usize).unwrap_or_default().to_owned();
    let days = now.date().until(at.date()).ok()?.get_days();
    Some(match days {
        0..7 => format!("{} {time}", name(&t!("days"), at.weekday().to_monday_zero_offset())),
        _ => format!("{} {} {time}", at.day(), name(&t!("months"), at.month() - 1)),
    })
}

impl Render for Home {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let organise = ui::button("organise", t!("organise"), Look::Secondary, window, cx)
            .on_click(cx.listener(|this, _, _, _| this.send(Command::Organise(Task::List))));
        let sign_out = ui::button("sign-out", t!("sign_out"), Look::Secondary, window, cx)
            .on_click(cx.listener(|this, _, _, _| this.send(Command::SignOut)));
        let corner = div().flex().items_center().gap(px(MD_PX)).child(ui::quiet(self.overview.player.clone())).child(organise).child(sign_out);
        if let Some(restore) = self.overview.restore.clone() {
            let content = self.restore(&restore, window, cx);
            return ui::screen(corner, content, window, cx);
        }
        let open = self.overview.events.iter().find(|event| self.open.as_ref() == Some(&event.code)).cloned();
        if let Some(event) = open {
            if self.removing {
                let content = self.remove(&event, window, cx);
                return ui::screen(corner, content, window, cx);
            }
            let back = ui::button("back", t!("back"), Look::Secondary, window, cx).on_click(cx.listener(|this, _, _, cx| this.open(None, cx)));
            let content = self.event_page(&event, window, cx);
            return ui::screen(back, content, window, cx);
        }

        let join = ui::button("join", t!("join"), if self.can_join() { Look::Primary } else { Look::Disabled }, window, cx)
            .on_click(cx.listener(|this, _, _, cx| this.join(cx)));
        // A complete code makes joining the likeliest next action.
        let mut primary = self.code.len() < CODE_LENGTH;
        let events = self.overview.events.clone();
        let rows: Vec<_> = events
            .iter()
            .enumerate()
            .map(|(index, event)| {
                let playable = !matches!(event.status, Status::Soon | Status::Closed);
                let primary = playable && std::mem::take(&mut primary);
                self.event_row(index, event, primary, window, cx)
            })
            .collect();
        let code = div()
            .child(
                div()
                    .flex()
                    .items_center()
                    // Beside the field, the button would sit on the picture.
                    .when(rows.is_empty(), |line| line.flex_col().items_start())
                    .gap(px(LG_PX))
                    .child(self.code_field(self.focus.is_focused(window), cx))
                    .child(join),
            )
            .children(self.overview.code_error.clone().map(|error| ui::error(error).mt(px(SM_PX))))
            .children(self.overview.notice.clone().map(|notice| ui::error(notice).mt(px(LG_PX))));
        let content = if rows.is_empty() {
            ui::welcome(t!("event_code"), 36., code).into_any_element()
        } else {
            let events = div()
                .mt(px(XL_PX + LG_PX))
                .child(ui::heading(t!("your_events"), 20.).mb(px(SM_PX)))
                .children(rows);
            ui::page(t!("event_code")).child(code).child(events).into_any_element()
        };
        ui::screen(corner, content, window, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use echo_shared::PackOption;
    use echo_shared::api::EventInfo;

    #[core::prelude::v1::test]
    fn the_start_is_short_and_goes_away() {
        let now: ZonedDateTime = "2026-12-24T15:00[Europe/Paris]".parse().unwrap();
        let at = |text: &str| starts(text.parse::<ZonedDateTime>().unwrap().timestamp().as_second(), &now);
        assert_eq!(at("2026-12-24T14:59[Europe/Paris]"), None);
        assert_eq!(at("2026-12-26T19:00[UTC]").as_deref(), Some("Saturday 20:00"));
        // A week later has the same name as today.
        assert_eq!(at("2026-12-31T09:05[Europe/Paris]").as_deref(), Some("31 December 09:05"));
        assert_eq!(at("2027-02-03T20:00[Europe/Paris]").as_deref(), Some("3 February 20:00"));
    }

    /// `ECHO_PICTURES=<folder> cargo test -p echo-launcher picture -- --ignored`
    // The glob import above brings another `test` with it.
    #[core::prelude::v1::test]
    #[ignore]
    fn picture() {
        let soon = Timestamp::now().as_second() + 2 * 86_400;
        let event = |code: &str, name: &str, starts_at, status| Row {
            code: code.into(),
            info: EventInfo {
                name: name.into(),
                description: "Hold the hill for ten minutes. Teams of four, one life each.\n\nVoice chat is on: bring a microphone.".into(),
                address: "play.koth.fr".into(),
                starts_at,
                ..Default::default()
            },
            organiser: "nooxee".into(),
            status,
            installed: true,
            memory_mb: Some(6144),
            options: [("Shaders", true), ("Minimap", false)]
                .map(|(name, on)| (PackOption { id: name.into(), name: name.into(), default: on }, on))
                .into(),
            banner: (code == "AAAA-AAAA").then(|| concat!(env!("CARGO_MANIFEST_DIR"), "/images/city.webp").into()),
        };
        let events = vec![
            event("K7QF-M2XR", "KOTH SMP", Some(soon), Status::Ready),
            event("AAAA-AAAA", "Deep Dark Hunt", None, Status::Update(48_000_000)),
            event("BBBB-BBBB", "Les Bâtisseurs", Some(soon + 86_400 * 9), Status::Install(312_000_000)),
            event("CCCC-CCCC", "Hide and Seek", Some(soon), Status::Soon),
            event("DDDD-DDDD", "Last year", None, Status::Closed),
        ];
        let base = Overview { player: "nooxee".into(), events, ..Default::default() };
        let files = (1..=7).map(|index| format!("mods/added-{index}.jar")).collect();
        for (name, code, removing) in [("event", "K7QF-M2XR", false), ("event-banner", "AAAA-AAAA", false), ("remove", "K7QF-M2XR", true)] {
            let overview = base.clone();
            ui::tests::picture(name, move |_, cx| {
                let mut home = Home::new(tokio::sync::mpsc::unbounded_channel().0, cx);
                home.show(overview, cx);
                home.open(Some(code.into()), cx);
                home.removing = removing;
                home
            });
        }
        for (name, typed, overview) in [
            ("first", "", Overview { events: vec![], ..base.clone() }),
            ("typing", "k7qf-m", base.clone()),
            ("complete", "ZZZZ-ZZZZ", base.clone()),
            ("wrong-code", "ZZZZ-ZZZZ", Overview { code_error: Some(t!("unknown_code").into()), ..base.clone() }),
            ("launch-error", "", Overview { notice: Some(t!("launch_failed").into()), ..base.clone() }),
            ("restore", "", Overview { restore: Some(Restore { code: "K7QF-M2XR".into(), files }), ..base.clone() }),
        ] {
            ui::tests::picture(name, move |window, cx| {
                let mut home = Home::new(tokio::sync::mpsc::unbounded_channel().0, cx);
                home.show(overview, cx);
                home.focus_code(window, cx);
                home.enter(typed);
                home
            });
        }
    }
}
