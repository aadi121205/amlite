mod art;
mod autoplay;
mod ctl;
mod engine;
mod integrations;
mod tour;
mod ui;

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gdk, gio};

const APP_ID: &str = "io.github.amlite.Amlite";

fn main() -> gtk::glib::ExitCode {
    // Command-line mode (`amlite play ...`, `--version`): a small D-Bus client, no window.
    let cli_args: Vec<String> = std::env::args().skip(1).collect();
    if amlite::cli::is_cli(&cli_args) {
        return gtk::glib::ExitCode::from(ctl::run(&cli_args));
    }

    gio::resources_register_include!("amlite.gresource").expect("register resources");

    // `--mock` runs the engine with fake data (no Apple account needed) for UI testing.
    let mut args: Vec<String> = std::env::args().collect();
    let mock = std::env::var_os("AMLITE_MOCK").is_some() || args.iter().any(|a| a == "--mock");
    args.retain(|a| a != "--mock");
    // `--background`: start with the window hidden (what `amlite play -b` launches).
    let background = args.iter().any(|a| a == "--background");
    args.retain(|a| a != "--background");

    // Renderer must be chosen before GTK initialises.
    if std::env::var_os("GSK_RENDERER").is_none() && amlite::config::Config::load().ui.low_memory {
        // SAFETY: single-threaded at this point, before any GTK/GLib threads exist.
        unsafe { std::env::set_var("GSK_RENDERER", "cairo") };
    }

    let app = adw::Application::builder().application_id(APP_ID).build();
    let state: Rc<RefCell<Option<Rc<ui::App>>>> = Rc::default();

    app.connect_startup(|_| {
        let css = gtk::CssProvider::new();
        css.load_from_resource("/io/github/amlite/style.css");
        gtk::style_context_add_provider_for_display(
            &gdk::Display::default().expect("display"),
            &css,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        // Dark-only overrides, swapped in/out as the system colour scheme changes.
        let dark = gtk::CssProvider::new();
        dark.load_from_resource("/io/github/amlite/style-dark.css");
        let apply = move |sm: &adw::StyleManager| {
            let display = gdk::Display::default().expect("display");
            if sm.is_dark() {
                gtk::style_context_add_provider_for_display(&display, &dark, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 1);
            } else {
                gtk::style_context_remove_provider_for_display(&display, &dark);
            }
        };
        let sm = adw::StyleManager::default();
        apply(&sm);
        sm.connect_dark_notify(apply);
    });

    let s = state.clone();
    app.connect_activate(move |app| {
        if let Some(a) = s.borrow().as_ref() {
            a.ui.window.present();
            return;
        }
        *s.borrow_mut() = Some(ui::App::new(app, mock, !background));
    });

    let s = state.clone();
    app.connect_shutdown(move |_| {
        if let Some(a) = s.borrow_mut().take() {
            a.shutdown();
        }
    });

    app.run_with_args(&args)
}
