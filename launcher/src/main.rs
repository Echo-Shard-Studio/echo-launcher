#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

extern crate gpui_kit as gpui;

mod events;
mod home;
mod organise;
mod publish;
mod sync;
mod token;
// Copied from the art direction, so some values have no use yet.
#[allow(dead_code)]
mod tokens;
mod ui;
mod update;
mod worker;

use gpui_kit::prelude::*;
use gpui_kit::*;
use lighty_launcher::prelude::AppState;
use rust_i18n::t;
use tokio::sync::mpsc::UnboundedSender;
use home::Home;
use organise::Organise;
use tokens::*;
use ui::Look;
use worker::{Command, State};

rust_i18n::i18n!("locales", fallback = "en");

const NAME: &str = "Echo Launcher";

struct Launcher {
    commands: UnboundedSender<Command>,
    state: State,
    /// Kept between states, so a code being typed survives them.
    home: Entity<Home>,
    organise: Entity<Organise>,
}

impl Launcher {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (commands, mut states) = worker::start();
        cx.spawn_in(window, async move |this, cx| {
            while let Some(state) = states.recv().await {
                if this.update_in(cx, |this, window, cx| this.show(state, window, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
        let home = cx.new(|cx| Home::new(commands.clone(), cx));
        let organise = cx.new(|cx| Organise::new(commands.clone(), window, cx));
        Self { commands, state: State::Working(t!("signing_in").into()), home, organise }
    }

    fn show(&mut self, state: State, window: &mut Window, cx: &mut Context<Self>) {
        if let State::Home(overview) = &state {
            let arriving = !matches!(self.state, State::Home(_));
            self.home.update(cx, |home, cx| {
                home.show(overview.clone(), cx);
                if arriving {
                    home.focus_code(window, cx);
                }
            });
        }
        if let State::Organise(organised) = &state {
            self.organise.update(cx, |organise, cx| organise.show(organised.clone(), window, cx));
        }
        self.state = state;
        cx.notify();
    }

    fn button(
        &self,
        id: &'static str,
        label: impl Into<SharedString>,
        look: Look,
        command: Command,
        window: &mut Window,
        cx: &mut App,
    ) -> Stateful<Div> {
        let commands = self.commands.clone();
        ui::button(id, label, look, window, cx).on_click(move |_, _, _| { let _ = commands.send(command.clone()); })
    }
}

impl Render for Launcher {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = match &self.state {
            State::Working(what) => ui::welcome(NAME, 56., ui::quiet(what.clone())).into_any_element(),
            State::SignedOut { error } => {
                let sign_in = self.button("sign-in", t!("sign_in"), Look::Primary, Command::SignIn, window, cx);
                let content = div().flex().flex_col().items_start().gap(px(LG_PX)).children(error.clone().map(ui::error)).child(sign_in);
                let notice = ui::quiet(t!("notice")).text_size(rems(0.875)).line_height(relative(1.4));
                ui::welcome(NAME, 56., content)
                    .child(notice.absolute().left(px(56.)).bottom(px(LG_PX)).w(rems(26.)))
                    .into_any_element()
            }
            State::EnterCode { code, url } => {
                let letters = code.chars().map(|letter| ui::slot(Some(letter), false)).collect();
                let (copied, url) = (code.clone(), url.clone());
                let open = ui::button("open", t!("copy_and_open"), Look::Primary, window, cx).on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(copied.clone()));
                    cx.open_url(&url);
                });
                let code = ui::slots(letters).id("code").role(Role::Label).aria_label(code.clone());
                let content = div().flex().flex_col().items_start().gap(px(LG_PX)).child(code).child(open);
                ui::welcome(t!("microsoft_code"), 36., content).into_any_element()
            }
            State::Home(_) => return self.home.clone().into_any_element(),
            State::Organise(_) => return self.organise.clone().into_any_element(),
            State::Progress { title, done, total } => {
                let figure = t!("progress", done = done / 1_000_000, total = total / 1_000_000);
                ui::page(title.clone())
                    .child(ui::quiet(figure).mb(px(SM_PX)))
                    .child(ui::progress(title.clone(), *done as f32 / (*total).max(1) as f32))
                    .into_any_element()
            }
            State::Running => ui::welcome(NAME, 56., ui::quiet(t!("running"))).into_any_element(),
        };
        ui::screen(Empty, content, window, cx).into_any_element()
    }
}

/// Writes what happens to `launcher.log`, as Windows shows no terminal. The previous one stays beside it.
fn start_log(folder: &std::path::Path) {
    let log = || {
        std::fs::create_dir_all(folder)?;
        let path = folder.join("launcher.log");
        let _ = std::fs::rename(&path, folder.join("launcher.old.log"));
        std::fs::File::create(path)
    };
    let logger = tracing_subscriber::fmt().with_max_level(tracing_subscriber::filter::LevelFilter::INFO);
    match log() {
        Ok(file) if !cfg!(debug_assertions) => logger.with_ansi(false).with_writer(std::sync::Mutex::new(file)).init(),
        _ => logger.init(),
    }
    std::panic::set_hook(Box::new(|panic| tracing::error!("{panic}")));
    tracing::info!("Echo Launcher {}", env!("CARGO_PKG_VERSION"));
}

fn main() {
    if let Err(error) = AppState::init("EchoLauncher") {
        eprintln!("Echo Launcher cannot find your data folder: {error}");
        std::process::exit(1);
    }
    start_log(AppState::data_dir());
    // ponytail: only Windows has an installer. Linux players update however they got the launcher.
    let updates = AppState::data_dir().join("update");
    if cfg!(windows) && update::install(&updates) {
        return;
    }
    rust_i18n::set_locale(&sys_locale::get_locale().unwrap_or_default());
    gpui_kit::application().with_assets(gpui_kit::assets::Assets).run(|cx| {
        gpui_kit::init(cx);
        ui::init(cx);
        if let Err(error) = cx.text_system().add_fonts(ui::fonts()) {
            tracing::warn!("The fonts could not be loaded: {error}");
        }
        cx.on_text_scale_factor_change(|cx| cx.refresh_windows()).detach();
        let options = WindowOptions {
            titlebar: Some(TitlebarOptions { title: Some(NAME.into()), ..Default::default() }),
            window_min_size: Some(size(px(960.), px(640.))),
            ..Default::default()
        };
        gpui_kit::open_window(options, cx, |window, cx| cx.new(|cx| Launcher::new(window, cx))).detach_and_log_err(cx);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `ECHO_PICTURES=<folder> cargo test -p echo-launcher picture -- --ignored`
    // The glob import above brings another `test` with it.
    #[core::prelude::v1::test]
    #[ignore]
    fn picture() {
        rust_i18n::set_locale(&std::env::var("ECHO_LANGUAGE").unwrap_or("en".into()));
        for (name, state) in [
            ("working", State::Working(t!("signing_in").into())),
            ("signed-out", State::SignedOut { error: None }),
            ("sign-in-error", State::SignedOut { error: Some(t!("not_owned").into()) }),
            ("microsoft-code", State::EnterCode { code: "K7QFM2XR".into(), url: String::new() }),
            ("installing", State::Progress { title: t!("installing").into(), done: 31_000_000, total: 48_000_000 }),
            ("running", State::Running),
        ] {
            ui::tests::picture(name, move |window, cx| {
                let commands = tokio::sync::mpsc::unbounded_channel().0;
                let home = cx.new(|cx| Home::new(commands.clone(), cx));
                let organise = cx.new(|cx| Organise::new(commands.clone(), window, cx));
                Launcher { commands, state, home, organise }
            });
        }
    }
}
