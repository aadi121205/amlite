//! The CLI client: runs one command against the running amlite over the session bus.
//!
//! Transport and info go through MPRIS (`org.mpris.MediaPlayer2.amlite`), the same interface
//! media keys use. Things MPRIS can't express ("play my 10 newest songs") go through the app's
//! `cli-play` GAction (`org.gtk.Actions` on `io.github.amlite.Amlite`). It needs no display.

use std::io::Write;
use std::process::{Command as Process, Stdio};
use std::time::{Duration, Instant};

use amlite::cli::{self, Command, Level, RepeatArg, Seek, Status, Switch};
use gtk::gio::{self, prelude::*};
use gtk::glib::{self, Variant};

const APP_NAME: &str = "io.github.amlite.Amlite";
const APP_PATH: &str = "/io/github/amlite/Amlite";
const MPRIS_NAME: &str = "org.mpris.MediaPlayer2.amlite";
const MPRIS_PATH: &str = "/org/mpris/MediaPlayer2";
const PLAYER: &str = "org.mpris.MediaPlayer2.Player";
const TRACKLIST: &str = "org.mpris.MediaPlayer2.TrackList";
const ROOT: &str = "org.mpris.MediaPlayer2";
const CALL_TIMEOUT_MS: i32 = 5000;

type Res<T> = Result<T, String>;

/// `println!` that ignores a closed pipe (`amlite status | head -1`) instead of panicking.
macro_rules! say {
    ($($t:tt)*) => {{ let _ = writeln!(std::io::stdout(), $($t)*); }};
}

pub fn run(args: &[String]) -> u8 {
    let cmd = match cli::parse(args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("amlite: {e}\nTry 'amlite --help'.");
            return 2;
        }
    };
    match execute(cmd) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("amlite: {e}");
            1
        }
    }
}

fn execute(cmd: Command) -> Res<()> {
    match cmd {
        Command::Help => {
            let _ = write!(std::io::stdout(), "{}", cli::HELP);
        }
        Command::Version => say!("amlite {}", cli::VERSION),
        Command::Play { source: None, background, .. } => {
            let bus = session_bus()?;
            if !has_owner(&bus, MPRIS_NAME) {
                start_app(&bus, background)?;
                say!("Started amlite. Run 'amlite play' again once it has loaded to resume.");
            } else {
                player_call(&bus, "Play")?;
            }
        }
        Command::Play { source: Some(src), count, shuffle, background } => {
            let bus = session_bus()?;
            if !has_owner(&bus, APP_NAME) {
                start_app(&bus, background)?;
            }
            wait_for_action(&bus)?;
            let mut n = count.unwrap_or(cli::DEFAULT_COUNT);
            if src == amlite::cli::Source::RecentPlayed {
                n = n.min(cli::MAX_RECENT_PLAYED); // Apple's API returns at most this many
            }
            let arg = match &src {
                amlite::cli::Source::Playlist(name) => name.as_str(),
                _ => "",
            };
            let params = (src.wire(), arg, n, shuffle).to_variant();
            activate_action(&bus, "cli-play", Some(params))?;
            say!("{}", describe(&src, n, shuffle));
        }
        Command::Open => {
            let bus = session_bus()?;
            if has_owner(&bus, APP_NAME) {
                root_call(&bus, "Raise")?;
            } else {
                start_app(&bus, false)?;
            }
        }
        other => return execute_running(other),
    }
    Ok(())
}

/// Commands that only make sense when amlite is already running.
fn execute_running(cmd: Command) -> Res<()> {
    let bus = session_bus()?;
    if !has_owner(&bus, MPRIS_NAME) {
        return Err("amlite is not running. Start it with 'amlite' (or 'amlite play ...').".into());
    }
    match cmd {
        Command::Pause => player_call(&bus, "Pause")?,
        Command::Toggle => player_call(&bus, "PlayPause")?,
        Command::Stop => player_call(&bus, "Stop")?,
        Command::Next => player_call(&bus, "Next")?,
        Command::Prev => player_call(&bus, "Previous")?,
        Command::Quit => root_call(&bus, "Quit")?,
        Command::Seek(Seek::Rel(secs)) => {
            player_call_with(&bus, "Seek", Some(((secs * 1e6) as i64,).to_variant()))?;
        }
        Command::Seek(Seek::Abs(secs)) => {
            let track = get_prop(&bus, PLAYER, "Metadata")?
                .and_then(|m| lookup(&m, "mpris:trackid"))
                .and_then(|v| v.str().map(String::from))
                .ok_or("nothing is playing")?;
            let path = glib::variant::ObjectPath::try_from(track).map_err(|e| e.to_string())?;
            player_call_with(&bus, "SetPosition", Some((path, (secs * 1e6) as i64).to_variant()))?;
        }
        Command::Volume(None) => {
            let v = prop_f64(&bus, "Volume")?;
            say!("volume {}%", (v * 100.0).round());
        }
        Command::Volume(Some(level)) => {
            let cur = (prop_f64(&bus, "Volume")? * 100.0).round() as i32;
            let new = match level {
                Level::Abs(n) => n as i32,
                Level::Rel(d) => cur + d,
            }
            .clamp(0, 100);
            set_prop(&bus, "Volume", (new as f64 / 100.0).to_variant())?;
            say!("volume {new}%");
        }
        Command::Shuffle(arg) => {
            let cur = prop_bool(&bus, "Shuffle")?;
            let new = match arg {
                None => {
                    say!("shuffle {}", on_off(cur));
                    return Ok(());
                }
                Some(Switch::On) => true,
                Some(Switch::Off) => false,
                Some(Switch::Toggle) => !cur,
            };
            set_prop(&bus, "Shuffle", new.to_variant())?;
            say!("shuffle {}", on_off(new));
        }
        Command::Repeat(arg) => {
            let cur = prop_string(&bus, "LoopStatus")?;
            let new = match arg {
                None => {
                    say!("repeat {}", repeat_name(&cur));
                    return Ok(());
                }
                Some(RepeatArg::Off) => "None",
                Some(RepeatArg::One) => "Track",
                Some(RepeatArg::All) => "Playlist",
                // off -> all -> one -> off, like the in-app button
                Some(RepeatArg::Toggle) => match cur.as_str() {
                    "None" => "Playlist",
                    "Playlist" => "Track",
                    _ => "None",
                },
            };
            set_prop(&bus, "LoopStatus", new.to_variant())?;
            say!("repeat {}", repeat_name(new));
        }
        Command::Status { json } => {
            let s = read_status(&bus)?;
            if json {
                say!("{}", s.to_json());
            } else {
                let _ = write!(std::io::stdout(), "{}", s.render());
            }
        }
        Command::Queue => print_queue(&bus)?,
        // handled in `execute`
        Command::Help | Command::Version | Command::Play { .. } | Command::Open => unreachable!(),
    }
    Ok(())
}

fn on_off(b: bool) -> &'static str {
    if b { "on" } else { "off" }
}

fn repeat_name(loop_status: &str) -> &'static str {
    match loop_status {
        "Track" => "one",
        "Playlist" => "all",
        _ => "off",
    }
}

fn describe(src: &amlite::cli::Source, n: u32, shuffle: bool) -> String {
    let how = if shuffle { "shuffle" } else { "play" };
    let what = match src {
        amlite::cli::Source::RecentAdded => format!("your {n} most recently added songs"),
        amlite::cli::Source::RecentPlayed => format!("your {n} most recently played songs"),
        amlite::cli::Source::Playlist(name) => format!("playlist \"{name}\""),
    };
    // The app confirms or reports a problem (not signed in, no such playlist) in its own window.
    format!("Asked amlite to {how} {what}.")
}

// ───────────────────────────── D-Bus helpers ─────────────────────────────

fn session_bus() -> Res<gio::DBusConnection> {
    gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE)
        .map_err(|e| format!("can't reach the session bus: {e}"))
}

fn call(
    bus: &gio::DBusConnection,
    name: &str,
    path: &str,
    iface: &str,
    method: &str,
    params: Option<Variant>,
) -> Res<Variant> {
    bus.call_sync(
        Some(name),
        path,
        iface,
        method,
        params.as_ref(),
        None,
        gio::DBusCallFlags::NONE,
        CALL_TIMEOUT_MS,
        gio::Cancellable::NONE,
    )
    .map_err(|e| format!("{method}: {}", e.message()))
}

fn has_owner(bus: &gio::DBusConnection, name: &str) -> bool {
    call(bus, "org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "NameHasOwner", Some((name,).to_variant()))
        .ok()
        .and_then(|v| v.child_value(0).get::<bool>())
        .unwrap_or(false)
}

fn player_call(bus: &gio::DBusConnection, method: &str) -> Res<()> {
    player_call_with(bus, method, None)
}

fn player_call_with(bus: &gio::DBusConnection, method: &str, params: Option<Variant>) -> Res<()> {
    call(bus, MPRIS_NAME, MPRIS_PATH, PLAYER, method, params).map(|_| ())
}

fn root_call(bus: &gio::DBusConnection, method: &str) -> Res<()> {
    call(bus, MPRIS_NAME, MPRIS_PATH, ROOT, method, None).map(|_| ())
}

/// `org.freedesktop.DBus.Properties.Get`, unboxed. `None` if the property is missing.
fn get_prop(bus: &gio::DBusConnection, iface: &str, prop: &str) -> Res<Option<Variant>> {
    match call(bus, MPRIS_NAME, MPRIS_PATH, "org.freedesktop.DBus.Properties", "Get", Some((iface, prop).to_variant())) {
        Ok(v) => Ok(Some(unbox(v.child_value(0)))),
        Err(e) if e.contains("UnknownProperty") => Ok(None),
        Err(e) => Err(e),
    }
}

fn set_prop(bus: &gio::DBusConnection, prop: &str, value: Variant) -> Res<()> {
    call(
        bus,
        MPRIS_NAME,
        MPRIS_PATH,
        "org.freedesktop.DBus.Properties",
        "Set",
        Some((PLAYER, prop, value).to_variant()),
    )
    .map(|_| ())
}

fn prop_f64(bus: &gio::DBusConnection, prop: &str) -> Res<f64> {
    get_prop(bus, PLAYER, prop)?.and_then(|v| v.get::<f64>()).ok_or_else(|| format!("no {prop}"))
}

fn prop_bool(bus: &gio::DBusConnection, prop: &str) -> Res<bool> {
    get_prop(bus, PLAYER, prop)?.and_then(|v| v.get::<bool>()).ok_or_else(|| format!("no {prop}"))
}

fn prop_string(bus: &gio::DBusConnection, prop: &str) -> Res<String> {
    get_prop(bus, PLAYER, prop)?.and_then(|v| v.get::<String>()).ok_or_else(|| format!("no {prop}"))
}

/// Look up `key` in an `a{sv}` dictionary and unbox the value.
fn lookup(dict: &Variant, key: &str) -> Option<Variant> {
    glib::VariantDict::new(Some(dict)).lookup_value(key, None).map(unbox)
}

/// Unwrap a `v` (variant-in-variant); other values pass through.
fn unbox(v: Variant) -> Variant {
    if v.type_() == glib::VariantTy::VARIANT { v.as_variant().unwrap_or(v) } else { v }
}

fn first_string(v: &Variant) -> String {
    if let Some(s) = v.str() {
        return s.to_string();
    }
    v.get::<Vec<String>>().and_then(|a| a.into_iter().next()).unwrap_or_default()
}

fn read_status(bus: &gio::DBusConnection) -> Res<Status> {
    let meta = get_prop(bus, PLAYER, "Metadata")?;
    let text = |k: &str| meta.as_ref().and_then(|m| lookup(m, k)).map(|v| first_string(&v)).unwrap_or_default();
    // Position is not signalled over D-Bus, so it is always read fresh.
    let position_us = get_prop(bus, PLAYER, "Position")?.and_then(|v| v.get::<i64>()).unwrap_or(0);
    let length_us = meta.as_ref().and_then(|m| lookup(m, "mpris:length")).and_then(|v| v.get::<i64>()).unwrap_or(0);
    Ok(Status {
        state: prop_string(bus, "PlaybackStatus").unwrap_or_else(|_| "Stopped".into()),
        title: text("xesam:title"),
        artist: text("xesam:artist"),
        album: text("xesam:album"),
        position_s: position_us as f64 / 1e6,
        length_s: length_us as f64 / 1e6,
        volume: prop_f64(bus, "Volume").unwrap_or(1.0),
        shuffle: prop_bool(bus, "Shuffle").unwrap_or(false),
        repeat: prop_string(bus, "LoopStatus").unwrap_or_else(|_| "None".into()),
    })
}

fn print_queue(bus: &gio::DBusConnection) -> Res<()> {
    let tracks = get_prop(bus, TRACKLIST, "Tracks")?
        .map(|v| v.iter().filter_map(|t| t.str().map(String::from)).collect::<Vec<_>>())
        .unwrap_or_default();
    if tracks.is_empty() {
        say!("The queue is empty");
        return Ok(());
    }
    let paths: Vec<glib::variant::ObjectPath> =
        tracks.iter().filter_map(|t| glib::variant::ObjectPath::try_from(t.clone()).ok()).collect();
    let metas = call(bus, MPRIS_NAME, MPRIS_PATH, TRACKLIST, "GetTracksMetadata", Some((paths,).to_variant()))?
        .child_value(0);
    let current = get_prop(bus, PLAYER, "Metadata")?
        .and_then(|m| lookup(&m, "mpris:trackid"))
        .and_then(|v| v.str().map(String::from));
    for (i, m) in metas.iter().enumerate() {
        let text = |k: &str| lookup(&m, k).map(|v| first_string(&v)).unwrap_or_default();
        let marker = if current.as_deref() == tracks.get(i).map(String::as_str) { ">" } else { " " };
        let (title, artist) = (text("xesam:title"), text("xesam:artist"));
        if artist.is_empty() {
            say!("{marker} {:>3}. {title}", i + 1);
        } else {
            say!("{marker} {:>3}. {title} - {artist}", i + 1);
        }
    }
    Ok(())
}

// ───────────────────────────── app actions and launching ─────────────────────────────

fn activate_action(bus: &gio::DBusConnection, name: &str, param: Option<Variant>) -> Res<()> {
    let params: Vec<Variant> = param.into_iter().collect();
    let platform: std::collections::HashMap<String, Variant> = Default::default();
    call(bus, APP_NAME, APP_PATH, "org.gtk.Actions", "Activate", Some((name, params, platform).to_variant())).map(|_| ())
}

/// Wait until the app is up and has registered the `cli-play` action (the window is built first).
fn wait_for_action(bus: &gio::DBusConnection) -> Res<()> {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let ready = call(bus, APP_NAME, APP_PATH, "org.gtk.Actions", "Describe", Some(("cli-play",).to_variant())).is_ok();
        if ready {
            return Ok(());
        }
        if Instant::now() > deadline {
            return Err("amlite did not become ready in 30 s".into());
        }
        std::thread::sleep(Duration::from_millis(150));
    }
}

/// Launch the GUI (window hidden with `background`) detached from this terminal and wait until it owns its bus name.
fn start_app(bus: &gio::DBusConnection, background: bool) -> Res<()> {
    let exe = std::env::current_exe().map_err(|e| format!("can't find myself: {e}"))?;
    let mut child = Process::new(exe);
    if background {
        child.arg("--background");
    }
    child
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("couldn't start amlite: {e}"))?;
    let deadline = Instant::now() + Duration::from_secs(20);
    while !has_owner(bus, APP_NAME) {
        if Instant::now() > deadline {
            return Err("amlite did not start in 20 s (is a display available?)".into());
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    Ok(())
}
