//! The organiser's screens: their events, and for each its details, its files and its team.

use std::path::PathBuf;

use echo_shared::api::{EventInfo, ManagedEvent};
use echo_shared::{Loader, LockMode, PackOption};
use gpui_kit::component::input::{Input, InputState, Textarea, TextareaState};
use gpui_kit::prelude::*;
use gpui_kit::*;
use jiff::civil::DateTime;
use jiff::tz::TimeZone;
use jiff::Timestamp;
use rust_i18n::t;
use tokio::sync::mpsc::UnboundedSender;

use crate::publish::{self, Draft, Entry, Extra, Rule};
use crate::tokens::*;
use crate::ui::{self, Look};
use crate::worker::{Command, Open, Organised, Task};

const DATE: &str = "%Y-%m-%d %H:%M";
/// Files named in a question before "and 3 more".
const NAMED_FILES: usize = 5;

#[derive(Clone, Copy, PartialEq)]
enum Page {
    List,
    New,
    Event,
}

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Details,
    Files,
    Team,
}

pub struct Organise {
    commands: UnboundedSender<Command>,
    data: Organised,
    page: Page,
    tab: Tab,
    /// Waiting for the server.
    busy: bool,
    error: Option<String>,

    name: Entity<InputState>,
    description: Entity<TextareaState>,
    address: Entity<InputState>,
    start: Entity<InputState>,
    memory: Entity<InputState>,
    /// A new picture, not sent yet.
    banner: Option<PathBuf>,

    folder: Option<PathBuf>,
    entries: Vec<Entry>,
    extras: Vec<Extra>,
    /// The files page differs from what is published.
    touched: bool,
    minecraft: Entity<InputState>,
    loader: Loader,
    loader_version: Entity<InputState>,

    member: Entity<InputState>,
    /// Asking before what was typed is lost.
    leaving: bool,
    /// The next answer is about the details, so they are filled again. Others leave what was typed.
    saving: bool,
}

impl Organise {
    pub fn new(commands: UnboundedSender<Command>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut input = |placeholder: &'static str| {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
            // The buttons depend on what is typed.
            cx.observe(&input, |_, _, cx| cx.notify()).detach();
            input
        };
        let (name, address, start, memory) = (input(""), input(""), input("2026-12-31 20:00"), input(""));
        let (minecraft, loader_version, member) = (input(""), input(""), input(""));
        let description = cx.new(|cx| TextareaState::new(window, cx).auto_grow(3, 8));
        cx.observe(&description, |_, _, cx| cx.notify()).detach();
        Self {
            commands,
            data: Organised::default(),
            page: Page::List,
            tab: Tab::Details,
            busy: false,
            error: None,
            name,
            description,
            address,
            start,
            memory,
            banner: None,
            folder: None,
            entries: vec![],
            extras: vec![],
            touched: false,
            minecraft,
            loader: Loader::Fabric,
            loader_version,
            member,
            leaving: false,
            saving: false,
        }
    }

    /// Draws the server's answer, keeping what was typed unless another event opens or all went well.
    pub fn show(&mut self, data: Organised, window: &mut Window, cx: &mut Context<Self>) {
        let before = self.data.open.as_ref().map(|open| open.code.clone());
        let created = self.page == Page::New && data.open.is_some();
        let fresh = data.error.is_none() && data.blocked.is_empty();
        let saved = std::mem::take(&mut self.saving) && fresh;
        (self.busy, self.leaving) = (false, false);
        self.error = data.error.clone();
        self.data = data;
        match self.data.open.clone() {
            None if self.page == Page::New && !fresh => {}
            None => self.page = Page::List,
            Some(open) => {
                let other = before.as_ref() != Some(&open.code);
                self.page = Page::Event;
                if other {
                    self.tab = if created && fresh { Tab::Files } else { Tab::Details };
                }
                // A new event whose picture failed keeps it, to try again.
                if (other && !created) || saved {
                    self.fill_details(window, cx);
                }
                if other || (fresh && self.tab == Tab::Files) {
                    self.fill_files(&open, window, cx);
                }
                if fresh {
                    set(&self.member, "", window, cx);
                }
            }
        }
        cx.notify();
    }

    fn event(&self) -> Option<&ManagedEvent> {
        let code = &self.data.open.as_ref().filter(|_| self.page == Page::Event)?.code;
        self.data.events.iter().find(|event| event.code == *code)
    }

    fn fill_details(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let info = self.event().map(|event| event.info.clone()).unwrap_or_default();
        set(&self.name, &info.name, window, cx);
        self.description.update(cx, |input, cx| input.set_value(info.description, window, cx));
        set(&self.address, &info.address, window, cx);
        set(&self.start, &info.starts_at.and_then(|at| show_date(at, &TimeZone::system())).unwrap_or_default(), window, cx);
        set(&self.memory, &info.memory_mb.map(|memory| (memory / 1024).to_string()).unwrap_or_default(), window, cx);
        self.banner = None;
    }

    fn fill_files(&mut self, open: &Open, window: &mut Window, cx: &mut Context<Self>) {
        let pack = open.pack.as_ref();
        set(&self.minecraft, pack.map_or("", |pack| &pack.minecraft), window, cx);
        set(&self.loader_version, pack.map_or("", |pack| &pack.loader_version), window, cx);
        self.loader = pack.map_or(Loader::Fabric, |pack| pack.loader);
        (self.folder, self.entries, self.extras, self.touched) = (None, vec![], vec![], false);
        if let Some(folder) = open.folder.clone() {
            self.read_folder(folder, window, cx);
        }
    }

    /// Lists the folder in the background: it can hold thousands of files.
    fn read_folder(&mut self, folder: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let pack = self.data.open.as_ref().and_then(|open| open.pack.clone());
        let read = folder.clone();
        let entries = cx.background_spawn(async move {
            let extras = pack.as_ref().map(|pack| publish::extras(&read, pack)).unwrap_or_default();
            Ok::<_, std::io::Error>((publish::entries(&read, pack.as_ref())?, extras, publish::versions(&read)))
        });
        self.folder = Some(folder.clone());
        self.entries.clear();
        cx.spawn_in(window, async move |this, cx| {
            let entries = entries.await;
            let _ = this.update_in(cx, |this, window, cx| {
                // Another folder or event was opened meanwhile.
                if this.folder.as_ref() != Some(&folder) {
                    return;
                }
                match entries {
                    Ok((entries, extras, versions)) => {
                        (this.entries, this.extras) = (entries, extras);
                        if let Some(versions) = versions {
                            this.loader = versions.loader;
                            set(&this.minecraft, &versions.minecraft, window, cx);
                            set(&this.loader_version, &versions.loader_version, window, cx);
                        }
                    }
                    Err(error) => {
                        tracing::warn!("{}: {error}", folder.display());
                        this.folder = None;
                        this.error = Some(t!("unreadable", path = folder.display()).into());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn pick(
        &self,
        directories: bool,
        multiple: bool,
        window: &Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, Vec<PathBuf>, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let paths = cx.prompt_for_paths(PathPromptOptions { files: !directories, directories, multiple, prompt: None });
        cx.spawn_in(window, async move |this, cx| {
            let picked = paths.await;
            let _ = this.update_in(cx, |this, window, cx| {
                match picked {
                    Ok(Ok(Some(paths))) => then(this, paths, window, cx),
                    Ok(Err(error)) => this.error = Some(t!("no_file_window", error = error).into()),
                    _ => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn add_extras(&mut self, paths: Vec<PathBuf>) {
        let Some(folder) = &self.folder else { return };
        for path in paths {
            let inside = path.strip_prefix(folder).ok().and_then(|path| path.to_str()).map(|path| path.replace('\\', "/"));
            let Some(path_inside) = inside else {
                self.error = Some(t!("not_in_folder", path = path.display()).into());
                continue;
            };
            if !self.extras.iter().any(|extra| extra.path == path_inside) {
                let name = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
                // An older file may have left this id to an extra that follows another file now.
                let mut id = path_inside.clone();
                while self.extras.iter().any(|extra| extra.option.id == id) {
                    id.push('+');
                }
                self.extras.push(Extra { option: PackOption { id, name, default: false }, path: path_inside });
                self.touched = true;
            }
        }
    }

    fn run(&mut self, task: Task, cx: &mut Context<Self>) {
        self.busy = true;
        self.error = None;
        let _ = self.commands.send(Command::Organise(task));
        cx.notify();
    }

    /// The details as typed, or what is wrong with them.
    fn info(&self, cx: &App) -> Result<EventInfo, String> {
        let text = |input: &Entity<InputState>| input.read(cx).value().trim().to_owned();
        let (start, memory, address) = (text(&self.start), text(&self.memory), text(&self.address));
        let name = text(&self.name);
        if name.chars().count() > 80 {
            return Err(t!("name_too_long").into());
        }
        let description = self.description.read(cx).value().trim().to_owned();
        if description.chars().count() > 4000 {
            return Err(t!("description_too_long").into());
        }
        if address.len() > 255 || address.contains(char::is_whitespace) {
            return Err(t!("bad_address").into());
        }
        let starts_at = match start.as_str() {
            "" => None,
            start => Some(read_date(start, &TimeZone::system()).ok_or_else(|| t!("bad_start").to_string())?),
        };
        let memory_mb = match memory.as_str() {
            "" => None,
            memory => {
                let memory = memory.parse::<u32>().ok().filter(|memory| (1..=64).contains(memory));
                Some(memory.ok_or_else(|| t!("bad_memory").to_string())? * 1024)
            }
        };
        let banner = self.event().and_then(|event| event.info.banner.clone());
        Ok(EventInfo { name, description, address, starts_at, memory_mb, banner })
    }

    /// Whether leaving would lose something.
    fn unsaved(&self, cx: &App) -> bool {
        let details = self.info(cx);
        self.banner.is_some()
            || match (self.page, self.event()) {
                (Page::New, _) => details.as_ref() != Ok(&EventInfo::default()),
                (Page::Event, Some(event)) => self.touched || details.as_ref() != Ok(&event.info),
                _ => false,
            }
    }

    fn leave(&mut self, cx: &mut Context<Self>) {
        (self.page, self.error, self.data.open, self.banner, self.leaving) = (Page::List, None, None, None, false);
        cx.notify();
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        match self.info(cx) {
            Ok(info) => {
                let code = self.event().map(|event| event.code.clone());
                self.saving = true;
                self.run(Task::Save { code, info, banner: self.banner.clone() }, cx);
            }
            Err(error) => {
                self.error = Some(error);
                cx.notify();
            }
        }
    }

    fn publish(&mut self, may_share: Vec<String>, cx: &mut Context<Self>) {
        let (Some(event), Some(folder)) = (self.event(), &self.folder) else { return };
        let draft = Draft {
            code: event.code.clone(),
            folder: folder.clone(),
            minecraft: self.minecraft.read(cx).value().into(),
            loader: self.loader,
            loader_version: self.loader_version.read(cx).value().into(),
            entries: self.entries.clone(),
            extras: self.extras.clone(),
            may_share,
        };
        self.run(Task::Publish(draft), cx);
    }

    fn button(
        &self,
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        look: Look,
        window: &mut Window,
        cx: &mut Context<Self>,
        act: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        let look = if self.busy { Look::Disabled } else { look };
        ui::button(id, label, look, window, cx).when(look != Look::Disabled, |button| {
            button.on_click(cx.listener(move |this, _, window, cx| act(this, window, cx)))
        })
    }

    fn list(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let new = self.button("new", t!("new_event"), Look::Primary, window, cx, |this, window, cx| {
            this.page = Page::New;
            this.error = None;
            this.fill_details(window, cx);
            this.name.update(cx, |name, cx| name.focus(window, cx));
            cx.notify();
        });
        if self.data.events.is_empty() {
            return ui::welcome(t!("organised_events"), 36., new).into_any_element();
        }
        let rows: Vec<_> = self
            .data
            .events
            .iter()
            .enumerate()
            .map(|(index, event)| {
                let open = event.code.clone();
                let edit = self
                    .button(("edit", index), t!("edit"), Look::Secondary, window, cx, move |this, _, cx| this.run(Task::Open(open.clone()), cx))
                    .aria_label(format!("{} {}", t!("edit"), event.info.name));
                let open = event.code.clone();
                let name = ui::link(("event", index), event.info.name.clone(), window, cx)
                    .on_click(cx.listener(move |this, _, _, cx| this.run(Task::Open(open.clone()), cx)));
                ui::row(index, name, format!("{} · {}", event.code, status(event)), edit)
            })
            .collect();
        ui::page(t!("organised_events"))
            .child(div().flex().mb(px(LG_PX)).child(new))
            .children(self.error.clone().map(|error| ui::error(error).mb(px(MD_PX))))
            .children(rows)
            .into_any_element()
    }

    fn details(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let event = self.event();
        let named = !self.name.read(cx).value().trim().is_empty();
        let changed = self.banner.is_some() || event.is_none_or(|event| self.info(cx).as_ref() != Ok(&event.info));
        let look = if named && changed { Look::Primary } else { Look::Disabled };
        let label = if event.is_some() { t!("save") } else { t!("create") };
        let save = self.button("save", label, look, window, cx, |this, _, cx| this.save(cx));
        let picture = match (&self.banner, event.is_some_and(|event| event.info.banner.is_some())) {
            (Some(path), _) => path.file_name().unwrap_or_default().to_string_lossy().into_owned(),
            (None, true) => t!("chosen").into(),
            (None, false) => String::new(),
        };
        let choose = self.button("banner", t!("choose"), Look::Secondary, window, cx, |this, window, cx| {
            this.pick(false, false, window, cx, |this, paths, _, _| this.banner = paths.into_iter().next());
        });
        let close = event.filter(|event| event.is_owner).map(|event| {
            let (code, closed) = (event.code.clone(), !event.disabled);
            let label = if closed { t!("close_event") } else { t!("reopen_event") };
            self.button("close", label, Look::Secondary, window, cx, move |this, _, cx| {
                this.run(Task::SetClosed { code: code.clone(), closed }, cx);
            })
        });
        let focused = self.description.read(cx).focus_handle(cx).is_focused(window);
        let description = Textarea::new(&self.description).appearance(false).text_size(rems(1.)).aria_label(t!("description"));
        div()
            .flex()
            .flex_col()
            .gap(px(MD_PX))
            .max_w(rems(40.))
            .child(text_field(t!("name"), &self.name, window, cx))
            .child(ui::field(t!("description"), description, focused))
            .child(text_field(t!("server_address"), &self.address, window, cx))
            .child(
                div()
                    .flex()
                    .gap(px(MD_PX))
                    .child(text_field(t!("start"), &self.start, window, cx).flex_1())
                    .child(text_field(t!("memory"), &self.memory, window, cx).flex_1()),
            )
            .child(ui::row(0, t!("banner").into_owned(), picture, choose))
            .children(self.error.clone().map(ui::error))
            .child(div().flex().gap(px(MD_PX)).child(save).children(close))
    }

    fn files(&self, event: &ManagedEvent, window: &mut Window, cx: &mut Context<Self>) -> Div {
        // The server shows the pack of an open event only, and publishing without its rules would lose them.
        if event.disabled {
            return div().child(ui::quiet(t!("reopen_first")));
        }
        let choose = self.button("folder", t!("choose"), Look::Secondary, window, cx, |this, window, cx| {
            this.pick(true, false, window, cx, |this, paths, window, cx| {
                if let Some(folder) = paths.into_iter().next() {
                    this.error = None;
                    this.touched = true;
                    this.read_folder(publish::game_folder(folder), window, cx);
                }
            });
        });
        let folder = self.folder.as_ref().map(|folder| folder.display().to_string()).unwrap_or_default();
        let weak = cx.weak_entity();
        let loaders = [Loader::Vanilla, Loader::Fabric, Loader::Quilt, Loader::Forge, Loader::NeoForge].map(|loader| (loader, format!("{loader:?}")));
        let loaders = ui::tabs("loader", loaders, self.loader, window, cx, {
            let weak = weak.clone();
            move |loader, _, cx| {
                let _ = weak.update(cx, |this, cx| {
                    (this.loader, this.touched) = (loader, true);
                    cx.notify();
                });
            }
        });
        let versions = div()
            .flex()
            .gap(px(MD_PX))
            .max_w(rems(40.))
            .child(text_field(t!("minecraft_version"), &self.minecraft, window, cx).flex_1())
            .when(self.loader != Loader::Vanilla, |line| {
                line.child(text_field(t!("loader_version", loader = format!("{:?}", self.loader)), &self.loader_version, window, cx).flex_1())
            });

        let entries: Vec<_> = self
            .entries
            .iter()
            .enumerate()
            .map(|(index, entry)| {
                let mut rules = vec![(Rule::LeaveOut, t!("leave_out").into_owned()), (Rule::Free, t!("free").into())];
                if entry.is_folder {
                    rules.push((Rule::Locked(LockMode::Repair), t!("repair").into()));
                    rules.push((Rule::Locked(LockMode::Refuse), t!("refuse").into()));
                }
                let weak = weak.clone();
                let rules = ui::tabs(&format!("rule-{}", entry.name), rules, entry.rule, window, cx, move |rule, _, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        if let Some(entry) = this.entries.get_mut(index) {
                            entry.rule = rule;
                            this.touched = true;
                        }
                        cx.notify();
                    });
                });
                ui::row(index, entry.name.clone(), t!("megabytes", size = entry.size.div_ceil(1_000_000)).into_owned(), rules.aria_label(entry.name.clone()))
            })
            .collect();

        let extras: Vec<_> = self
            .extras
            .iter()
            .enumerate()
            .map(|(index, Extra { option, path })| {
                let switch = ui::switch(("default", index), format!("{} {}", option.name, t!("on_by_default")), option.default, window, cx)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(extra) = this.extras.get_mut(index) {
                            extra.option.default = !extra.option.default;
                            this.touched = true;
                        }
                        cx.notify();
                    }));
                let remove = self
                    .button(("drop", index), t!("remove"), Look::Secondary, window, cx, move |this, _, cx| {
                        if index < this.extras.len() {
                            this.extras.remove(index);
                            this.touched = true;
                        }
                        cx.notify();
                    })
                    .aria_label(format!("{} {}", t!("remove"), option.name));
                let actions = div().flex().items_center().gap(px(MD_PX)).child(ui::quiet(t!("on_by_default"))).child(switch).child(remove);
                let file = path.rsplit('/').next().filter(|file| !file.starts_with(&option.name)).unwrap_or_default().to_owned();
                ui::row(index, option.name.clone(), file, actions)
            })
            .collect();
        let add = self.button("add-extra", t!("add_extras"), Look::Secondary, window, cx, |this, window, cx| {
            this.error = None;
            this.pick(false, true, window, cx, |this, paths, _, _| this.add_extras(paths));
        });

        let filled = |input: &Entity<InputState>| !input.read(cx).value().trim().is_empty();
        let ready = self.entries.iter().any(|entry| entry.rule != Rule::LeaveOut)
            && filled(&self.minecraft)
            && (self.loader == Loader::Vanilla || filled(&self.loader_version));
        let publish = self.button("publish", t!("publish"), if ready { Look::Primary } else { Look::Disabled }, window, cx, |this, _, cx| {
            this.publish(vec![], cx);
        });

        let current = event.versions.first();
        let history: Vec<_> = event
            .versions
            .iter()
            .enumerate()
            .map(|(index, version)| {
                let (code, version) = (event.code.clone(), *version);
                let restore = (Some(&version) != current).then(|| {
                    self.button(("restore", index), t!("restore"), Look::Secondary, window, cx, move |this, _, cx| {
                        this.run(Task::Restore { code: code.clone(), version }, cx);
                    })
                    .aria_label(format!("{} {version}", t!("restore")))
                });
                let detail = if restore.is_none() { t!("current").into_owned() } else { String::new() };
                ui::row(index, t!("version", number = version).into_owned(), detail, div().children(restore))
            })
            .collect();
        let section = |title| ui::heading(title, 20.).mt(px(XL_PX)).mb(px(SM_PX));
        div()
            .child(ui::row(0, t!("game_folder").into_owned(), folder, choose))
            .children(entries)
            .child(div().mt(px(LG_PX)).child(loaders))
            .child(versions.mt(px(MD_PX)))
            .when(!self.entries.is_empty(), |files| {
                files.child(section(t!("extras"))).children(extras).child(div().flex().mt(px(SM_PX)).child(add))
            })
            .children(self.error.clone().map(|error| ui::error(error).mt(px(LG_PX))))
            .child(div().flex().mt(px(LG_PX)).child(publish))
            .when(!history.is_empty(), |files| files.child(section(t!("versions"))).children(history))
    }

    fn team(&self, event: &ManagedEvent, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let rows: Vec<_> = event
            .organisers
            .iter()
            .enumerate()
            .map(|(index, name)| {
                let (code, member) = (event.code.clone(), name.clone());
                let remove = event.is_owner.then(|| {
                    self.button(("member", index), t!("remove"), Look::Secondary, window, cx, move |this, _, cx| {
                        this.run(Task::SetOrganiser { code: code.clone(), name: member.clone(), member: false }, cx);
                    })
                    .aria_label(format!("{} {name}", t!("remove")))
                });
                ui::row(index, name.clone(), "", div().children(remove))
            })
            .collect();
        let add = event.is_owner.then(|| {
            let typed = !self.member.read(cx).value().trim().is_empty();
            let code = event.code.clone();
            let add = self.button("add-member", t!("add"), if typed { Look::Primary } else { Look::Disabled }, window, cx, move |this, _, cx| {
                let name = this.member.read(cx).value().trim().to_owned();
                this.run(Task::SetOrganiser { code: code.clone(), name, member: true }, cx);
            });
            let field = text_field(t!("minecraft_name"), &self.member, window, cx).w(rems(20.));
            div().flex().items_end().gap(px(MD_PX)).mb(px(LG_PX)).child(field).child(add)
        });
        div()
            .children(add)
            .children(self.error.clone().map(|error| ui::error(error).mb(px(LG_PX))))
            .when(rows.is_empty() && !event.is_owner, |team| team.child(ui::quiet(t!("nobody_else"))))
            .children(rows)
    }

    fn blocked(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let paths = &self.data.blocked;
        let more = paths.len().saturating_sub(NAMED_FILES);
        let files = div()
            .flex()
            .flex_col()
            .children(paths.iter().take(NAMED_FILES).map(|file| div().truncate().child(file.clone())))
            .when(more > 0, |files| files.child(ui::quiet(t!("more_files", count = more))));
        let content = div().flex().flex_col().gap(px(MD_PX)).child(ui::quiet(t!("blocked_reason"))).child(files);
        let cancel = self.button("cancel", t!("cancel"), Look::Secondary, window, cx, |this, _, cx| {
            this.data.blocked.clear();
            cx.notify();
        });
        let publish = self.button("share", t!("publish"), Look::Primary, window, cx, |this, _, cx| {
            let paths = std::mem::take(&mut this.data.blocked);
            this.publish(paths, cx);
        });
        ui::dialog(t!("blocked_title"), content, cancel, publish)
    }
}

fn status(event: &ManagedEvent) -> String {
    let state = match event.versions.first() {
        _ if event.disabled => t!("closed"),
        Some(version) => t!("version", number = version),
        None => t!("not_published"),
    };
    let installs = if event.installs == 1 { t!("one_install") } else { t!("installs", count = event.installs) };
    format!("{state} · {installs}")
}

fn text_field(label: impl Into<SharedString>, input: &Entity<InputState>, window: &Window, cx: &App) -> Div {
    let label = label.into();
    let focused = input.read(cx).focus_handle(cx).is_focused(window);
    ui::field(label.clone(), Input::new(input).appearance(false).text_size(rems(1.)).aria_label(label), focused)
}

fn set(input: &Entity<InputState>, value: &str, window: &mut Window, cx: &mut App) {
    input.update(cx, |input, cx| input.set_value(value.to_owned(), window, cx));
}

fn show_date(at: i64, zone: &TimeZone) -> Option<String> {
    Some(Timestamp::from_second(at).ok()?.to_zoned_datetime(zone.clone()).strftime(DATE).to_string())
}

fn read_date(typed: &str, zone: &TimeZone) -> Option<i64> {
    let date = DateTime::strptime(DATE, typed).ok()?;
    Some(date.to_zoned_datetime(zone.clone()).ok()?.timestamp().as_second())
}

impl Render for Organise {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let list = self.page == Page::List;
        let back = self.button("back", t!("back"), Look::Secondary, window, cx, move |this, _, cx| {
            if list {
                let _ = this.commands.send(Command::Home);
            } else if this.unsaved(cx) {
                this.leaving = true;
                cx.notify();
            } else {
                this.leave(cx);
            }
        });
        if self.leaving {
            let cancel = self.button("cancel", t!("cancel"), Look::Secondary, window, cx, |this, _, cx| {
                this.leaving = false;
                cx.notify();
            });
            let discard = self.button("discard", t!("discard"), Look::Danger, window, cx, |this, _, cx| this.leave(cx));
            let content = ui::dialog(t!("discard_title"), ui::quiet(t!("discard_loss")), cancel, discard);
            return ui::screen(Empty, content, window, cx);
        }
        let content = match (self.page, self.event().cloned()) {
            (Page::New, _) => ui::page(t!("new_event")).child(self.details(window, cx)).into_any_element(),
            (Page::Event, Some(_)) if !self.data.blocked.is_empty() => self.blocked(window, cx).into_any_element(),
            (Page::Event, Some(event)) => {
                let code = event.code.clone();
                let copy = ui::button("copy", t!("copy_code"), Look::Secondary, window, cx)
                    .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(code.clone())));
                let weak = cx.weak_entity();
                let tabs = [(Tab::Details, t!("details").into_owned()), (Tab::Files, t!("files").into()), (Tab::Team, t!("team").into())];
                let tabs = ui::tabs("tabs", tabs, self.tab, window, cx, move |tab, _, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        (this.tab, this.error) = (tab, None);
                        cx.notify();
                    });
                });
                let tab = match self.tab {
                    Tab::Details => self.details(window, cx),
                    Tab::Files => self.files(&event, window, cx),
                    Tab::Team => self.team(&event, window, cx),
                };
                ui::page(event.info.name.clone())
                    .child(ui::row(0, event.code.clone(), status(&event), copy).mt(px(-MD_PX)))
                    .child(tabs.mt(px(SM_PX)).mb(px(LG_PX)))
                    .child(tab)
                    .into_any_element()
            }
            _ => self.list(window, cx),
        };
        ui::screen(back, content, window, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use echo_shared::{FORMAT, Pack};

    #[core::prelude::v1::test]
    fn dates_come_back_as_they_were_typed() {
        let paris = TimeZone::get("Europe/Paris").unwrap();
        let at = read_date("2026-12-26 20:00", &paris).unwrap();
        assert_eq!(at, "2026-12-26T19:00:00Z".parse::<Timestamp>().unwrap().as_second());
        assert_eq!(show_date(at, &paris).unwrap(), "2026-12-26 20:00");
        for typed in ["26/12/2026 20:00", "2026-13-01 20:00", "2026-12-26", "demain"] {
            assert_eq!(read_date(typed, &paris), None, "{typed}");
        }
    }

    /// `ECHO_PICTURES=<folder> cargo test -p echo-launcher picture -- --ignored`
    #[core::prelude::v1::test]
    #[ignore]
    fn picture() {
        let event = |code: &str, name: &str, versions, disabled| ManagedEvent {
            code: code.into(),
            info: EventInfo { name: name.into(), address: "play.koth.fr".into(), starts_at: Some(1_798_311_600), memory_mb: Some(4096), ..Default::default() },
            is_owner: true,
            disabled,
            installs: 42,
            versions,
            organisers: vec!["Alix_".into(), "Morgan".into()],
        };
        let events = vec![event("K7QF-M2XR", "KOTH SMP", vec![3, 2, 1], false), event("AAAA-AAAA", "Deep Dark Hunt", vec![], false), event("BBBB-BBBB", "Last year", vec![8], true)];
        let pack = Pack {
            format: FORMAT,
            version: 3,
            minecraft: "1.21.1".into(),
            loader: Loader::Fabric,
            loader_version: "0.16.14".into(),
            files: vec![],
            locks: vec![],
            player_owned: vec![],
            options: vec![],
        };
        let open = Some(Open { code: "K7QF-M2XR".into(), pack: Some(pack), folder: None });
        let base = Organised { events, open, ..Default::default() };
        let blocked = vec!["mods/closed.jar".into()];
        for (name, page, tab, data) in [
            ("organise-none", Page::List, Tab::Details, Organised::default()),
            ("organise-list", Page::List, Tab::Details, Organised { open: None, ..base.clone() }),
            ("organise-details", Page::Event, Tab::Details, base.clone()),
            ("organise-files", Page::Event, Tab::Files, base.clone()),
            ("organise-team", Page::Event, Tab::Team, Organised { error: Some(t!("unknown_organiser").into()), ..base.clone() }),
            ("organise-blocked", Page::Event, Tab::Files, Organised { blocked, ..base.clone() }),
            ("organise-leave", Page::Event, Tab::Details, base.clone()),
            ("organise-new", Page::New, Tab::Details, base.clone()),
        ] {
            ui::tests::picture(name, move |window, cx| {
                let mut organise = Organise::new(tokio::sync::mpsc::unbounded_channel().0, window, cx);
                organise.show(data, window, cx);
                (organise.page, organise.tab) = (page, tab);
                if page == Page::New {
                    organise.fill_details(window, cx);
                }
                assert!(!organise.unsaved(cx), "{name}: nothing was changed yet");
                if page != Page::List {
                    let name = organise.name.read(cx).value();
                    set(&organise.name, "Another name", window, cx);
                    assert!(organise.unsaved(cx));
                    set(&organise.name, &name, window, cx);
                }
                let entry = |name: &str, is_folder, size, rule| Entry { name: name.into(), is_folder, size, rule };
                organise.leaving = name == "organise-leave";
                organise.extras = vec![Extra { option: PackOption { id: "mods/iris.jar".into(), name: "iris".into(), default: true }, path: "mods/iris.jar".into() }];
                organise.folder = Some("/home/nooxee/koth/minecraft".into());
                organise.entries = vec![
                    entry("config", true, 900_000, Rule::Free),
                    entry("mods", true, 212_000_000, Rule::Locked(LockMode::Repair)),
                    entry("saves", true, 80_000_000, Rule::LeaveOut),
                    entry("options.txt", false, 4_000, Rule::LeaveOut),
                ];
                organise
            });
        }
    }
}
