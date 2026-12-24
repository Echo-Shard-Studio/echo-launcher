#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

extern crate gpui_kit as gpui;

mod sync;
mod token;
mod worker;

use gpui_kit::component::button::*;
use gpui_kit::component::label::Label;
use gpui_kit::component::*;
use gpui_kit::*;
use tokio::sync::mpsc::UnboundedSender;
use worker::{Command, Pack, State};

struct Launcher {
    commands: UnboundedSender<Command>,
    state: State,
}

impl Launcher {
    fn new(cx: &mut Context<Self>) -> Self {
        let (commands, mut states) = worker::start();
        cx.spawn(async move |this, cx| {
            while let Some(state) = states.recv().await {
                let shown = this.update(cx, |this, cx| {
                    this.state = state;
                    cx.notify();
                });
                if shown.is_err() {
                    break;
                }
            }
        })
        .detach();
        Self { commands, state: State::Working("Starting…".into()) }
    }

    fn button(&self, id: &'static str, label: &'static str, command: Command) -> Button {
        let commands = self.commands.clone();
        Button::new(id).label(label).on_click(move |_, _, _| { let _ = commands.send(command); })
    }
}

impl Render for Launcher {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let page = div().v_flex().gap_4().size_full().items_center().justify_center().child(Label::new("Echo Launcher").text_2xl());
        match &self.state {
            State::Working(what) => page.child(Label::new(what.clone())),
            State::SignedOut { error } => page
                .children(error.clone().map(Label::new))
                .child(self.button("sign-in", "Sign in with Microsoft", Command::SignIn).primary()),
            State::EnterCode { code, url } => {
                let (code, url) = (code.clone(), url.clone());
                page.child(Label::new("Enter this code on the Microsoft page:"))
                    .child(Label::new(code.clone()).text_3xl())
                    .child(Button::new("open").primary().label("Copy code and open the page").on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(code.clone()));
                        cx.open_url(&url);
                    }))
            }
            State::Ready { player, notice } => page
                .child(Label::new(format!("Signed in as {player}")))
                .children(notice.clone().map(Label::new))
                .child(self.button("vanilla", "Play vanilla 1.21.1", Command::Play(Pack::Vanilla)).primary())
                .child(self.button("fabric", "Play Fabric 1.21.1", Command::Play(Pack::Fabric)))
                .child(self.button("sign-out", "Sign out", Command::SignOut)),
            State::Installing { done, total } => {
                page.child(Label::new(format!("Installing: {} / {} MB", done / 1_000_000, total / 1_000_000)))
            }
            State::Running => page.child(Label::new("Minecraft is running")),
        }
    }
}

fn main() {
    tracing_subscriber::fmt().with_max_level(tracing_subscriber::filter::LevelFilter::INFO).init();
    if let Err(error) = lighty_launcher::prelude::AppState::init("EchoLauncher") {
        eprintln!("Echo Launcher cannot find your data folder: {error}");
        std::process::exit(1);
    }
    gpui_kit::application().with_assets(gpui_kit::assets::Assets).run(|cx| {
        gpui_kit::init(cx);
        gpui_kit::open_window(WindowOptions::default(), cx, |_, cx| cx.new(Launcher::new)).detach_and_log_err(cx);
    });
}
