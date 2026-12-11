//! Command-line interface: argument parsing and status formatting.
//!
//! The CLI is a thin client. It never plays anything itself: it talks to the running amlite
//! over D-Bus (see `src/ctl.rs` in the binary). Everything here is pure so it can be tested.
//! There is deliberately no sign-in command; sign in once in the app.

use serde_json::{json, Value};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Where `play` takes its songs from.
#[derive(Debug, Clone, PartialEq)]
pub enum Source {
    /// Songs most recently added to your library (newest first).
    RecentAdded,
    /// Songs you played most recently.
    RecentPlayed,
    /// A library playlist, matched by name.
    Playlist(String),
}

impl Source {
    /// Name used on the wire (the app's `cli-play` action).
    pub fn wire(&self) -> &'static str {
        match self {
            Source::RecentAdded => "recent-added",
            Source::RecentPlayed => "recent-played",
            Source::Playlist(_) => "playlist",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Seek {
    Abs(f64),
    Rel(f64),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Level {
    Abs(u32),
    Rel(i32),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Switch {
    On,
    Off,
    Toggle,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RepeatArg {
    Off,
    One,
    All,
    Toggle,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    Help,
    Version,
    /// `source: None` resumes playback.
    /// `background`: if amlite has to be started, keep its window hidden.
    Play { source: Option<Source>, count: Option<u32>, shuffle: bool, background: bool },
    Pause,
    Toggle,
    Stop,
    Next,
    Prev,
    Seek(Seek),
    Volume(Option<Level>),
    Shuffle(Option<Switch>),
    Repeat(Option<RepeatArg>),
    Status { json: bool },
    Queue,
    Open,
    Quit,
}

/// Default number of songs for `recent-added` / `recent-played` / `shuffle-recent`.
pub const DEFAULT_COUNT: u32 = 10;
/// Most songs a single `play` may queue from a recent list.
pub const MAX_COUNT: u32 = 100;
/// Apple's recently-played tracks endpoint returns at most this many.
pub const MAX_RECENT_PLAYED: u32 = 30;

pub const HELP: &str = "\
amlite: a lightweight Apple Music client for Linux

USAGE
  amlite                          open the app
  amlite <command> [args]         control a running amlite from the terminal

PLAYBACK
  play                            resume playback
  play recent-added [-n N] [-s]   play your N most recently added songs (default 10)
  play recent-played [-n N] [-s]  play your N most recently played songs (default 10)
  play playlist NAME [-s]         play a library playlist (name match is not case-sensitive)
  shuffle-recent [N]              shuffle your N most recently added songs (default 10)
  pause | toggle | stop
  next | prev
  seek SECONDS                    jump to a position; +N / -N seek relative to now
  volume [0-100 | +N | -N]        show or set the volume
  shuffle [on|off|toggle]         show or set shuffle
  repeat [off|one|all|toggle]     show or set repeat

INFO
  status [--json]                 what is playing, position, volume, shuffle, repeat
  queue                           the play queue
  --version, -V                   print the version
  --help, -h                      this text

APP
  open                            show the window (starts amlite if needed)
  quit                            quit amlite

OPTIONS for play
  -n, --count N                   how many songs (1-100; recent-played holds at most 30)
  -s, --shuffle                   shuffle the songs
  -b, --background                if amlite has to be started, keep its window hidden
                                  (also for 'shuffle-recent'; 'amlite --background' starts it hidden)

`play` and `shuffle-recent` start amlite if it is not running and send the request to it; if
something goes wrong (not signed in, no such playlist) amlite says so in its window. Signing in is
done in the app, not here. Exit status: 0 ok, 1 amlite not reachable or the request failed, 2 bad usage.
";

fn num(s: &str, what: &str) -> Result<f64, String> {
    s.parse::<f64>().ok().filter(|v| v.is_finite()).ok_or_else(|| format!("{what}: '{s}' is not a number"))
}

fn count(s: &str) -> Result<u32, String> {
    match s.parse::<u32>() {
        Ok(n) if (1..=MAX_COUNT).contains(&n) => Ok(n),
        _ => Err(format!("count must be a whole number from 1 to {MAX_COUNT}, got '{s}'")),
    }
}

fn no_args(cmd: &str, rest: &[String]) -> Result<(), String> {
    match rest.first() {
        None => Ok(()),
        Some(extra) => Err(format!("'{cmd}' takes no arguments (got '{extra}')")),
    }
}

fn parse_play(rest: &[String]) -> Result<Command, String> {
    let (mut shuffle, mut background, mut n) = (false, false, None);
    let mut words: Vec<&str> = Vec::new();
    let mut it = rest.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "-s" | "--shuffle" => shuffle = true,
            "-b" | "--background" => background = true,
            "-n" | "--count" => {
                let v = it.next().ok_or_else(|| format!("{a} needs a number"))?;
                n = Some(count(v)?);
            }
            s if s.starts_with("--count=") => n = Some(count(&s["--count=".len()..])?),
            s if s.starts_with('-') && s.len() > 1 => return Err(format!("unknown option '{s}' for 'play'")),
            s => words.push(s),
        }
    }
    let Some((&first, name)) = words.split_first() else {
        if n.is_some() || shuffle {
            return Err("say what to play, e.g. 'play recent-added --shuffle'".into());
        }
        return Ok(Command::Play { source: None, count: None, shuffle: false, background });
    };
    let source = match first.to_ascii_lowercase().as_str() {
        "recent-added" | "recently-added" | "added" | "new" => Source::RecentAdded,
        "recent-played" | "recently-played" | "recent" | "history" => Source::RecentPlayed,
        "playlist" | "pl" => {
            if name.is_empty() {
                return Err("'play playlist' needs a playlist name".into());
            }
            return Ok(Command::Play { source: Some(Source::Playlist(name.join(" "))), count: n, shuffle, background });
        }
        other => {
            return Err(format!(
                "don't know what '{other}' is. Try: recent-added, recent-played, playlist NAME"
            ));
        }
    };
    if !name.is_empty() {
        return Err(format!("unexpected '{}'", name.join(" ")));
    }
    Ok(Command::Play { source: Some(source), count: n, shuffle, background })
}

/// Parse the arguments after the program name. `args` must not be empty.
pub fn parse(args: &[String]) -> Result<Command, String> {
    let (cmd, rest) = args.split_first().ok_or("no command")?;
    let c = cmd.to_ascii_lowercase();
    Ok(match c.as_str() {
        "-h" | "--help" | "help" => Command::Help,
        "-v" | "--version" | "version" => Command::Version,
        "play" => return parse_play(rest),
        "shuffle-recent" => {
            let background = rest.iter().any(|a| a == "-b" || a == "--background");
            let rest: Vec<&String> = rest.iter().filter(|a| *a != "-b" && *a != "--background").collect();
            let n = match rest.as_slice() {
                [] => None,
                [n] => Some(count(n)?),
                _ => return Err("usage: shuffle-recent [N] [-b]".into()),
            };
            Command::Play { source: Some(Source::RecentAdded), count: n, shuffle: true, background }
        }
        "pause" => no_args(&c, rest).map(|_| Command::Pause)?,
        "toggle" | "playpause" => no_args(&c, rest).map(|_| Command::Toggle)?,
        "stop" => no_args(&c, rest).map(|_| Command::Stop)?,
        "next" | "skip" => no_args(&c, rest).map(|_| Command::Next)?,
        "prev" | "previous" | "back" => no_args(&c, rest).map(|_| Command::Prev)?,
        "status" | "now" | "current" => match rest {
            [] => Command::Status { json: false },
            [f] if f == "--json" => Command::Status { json: true },
            [x, ..] => return Err(format!("unexpected '{x}' (only --json is accepted)")),
        },
        "queue" => no_args(&c, rest).map(|_| Command::Queue)?,
        "open" | "raise" | "show" => no_args(&c, rest).map(|_| Command::Open)?,
        "quit" | "exit" => no_args(&c, rest).map(|_| Command::Quit)?,
        "seek" => {
            let [v] = rest else { return Err("usage: seek SECONDS | +SECONDS | -SECONDS".into()) };
            let n = num(v, "seek")?;
            if v.starts_with('+') || v.starts_with('-') { Command::Seek(Seek::Rel(n)) } else { Command::Seek(Seek::Abs(n.max(0.0))) }
        }
        "volume" | "vol" => match rest {
            [] => Command::Volume(None),
            [v] => {
                let n = num(v, "volume")?;
                if n.fract() != 0.0 {
                    return Err(format!("volume: '{v}' must be a whole number"));
                }
                if v.starts_with('+') || v.starts_with('-') {
                    Command::Volume(Some(Level::Rel(n.clamp(-100.0, 100.0) as i32)))
                } else if (0.0..=100.0).contains(&n) {
                    Command::Volume(Some(Level::Abs(n as u32)))
                } else {
                    return Err(format!("volume: '{v}' is out of range 0-100"));
                }
            }
            _ => return Err("usage: volume [0-100 | +N | -N]".into()),
        },
        "shuffle" => match rest {
            [] => Command::Shuffle(None),
            [v] => Command::Shuffle(Some(match v.to_ascii_lowercase().as_str() {
                "on" | "true" | "1" => Switch::On,
                "off" | "false" | "0" => Switch::Off,
                "toggle" => Switch::Toggle,
                _ => return Err(format!("shuffle: expected on, off or toggle, got '{v}'")),
            })),
            _ => return Err("usage: shuffle [on|off|toggle]".into()),
        },
        "repeat" => match rest {
            [] => Command::Repeat(None),
            [v] => Command::Repeat(Some(match v.to_ascii_lowercase().as_str() {
                "off" | "none" => RepeatArg::Off,
                "one" | "track" | "song" => RepeatArg::One,
                "all" | "playlist" => RepeatArg::All,
                "toggle" => RepeatArg::Toggle,
                _ => return Err(format!("repeat: expected off, one, all or toggle, got '{v}'")),
            })),
            _ => return Err("usage: repeat [off|one|all|toggle]".into()),
        },
        other => return Err(format!("unknown command '{other}'")),
    })
}

/// Whether `args` (after the program name) ask for the CLI rather than the GUI. The GUI keeps
/// its own flags (`--mock`, GApplication's `--gapplication-*`).
pub fn is_cli(args: &[String]) -> bool {
    match args.first().map(String::as_str) {
        None | Some("--mock" | "--background") => false,
        Some(a) if a.starts_with("--gapplication") => false,
        Some(_) => true,
    }
}

/// `m:ss`, or `h:mm:ss` from an hour up.
pub fn fmt_time(secs: f64) -> String {
    let s = secs.max(0.0).round() as u64;
    let (h, m, s) = (s / 3600, s / 60 % 60, s % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

/// A snapshot of the player, read from MPRIS.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Status {
    /// `Playing`, `Paused` or `Stopped`.
    pub state: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub position_s: f64,
    pub length_s: f64,
    /// 0.0 – 1.0
    pub volume: f64,
    pub shuffle: bool,
    /// `None`, `Track` or `Playlist`.
    pub repeat: String,
}

impl Status {
    pub fn has_track(&self) -> bool {
        !self.title.is_empty()
    }

    pub fn to_json(&self) -> Value {
        json!({
            "state": self.state.to_lowercase(),
            "title": self.title,
            "artist": self.artist,
            "album": self.album,
            "position": self.position_s.round(),
            "length": self.length_s.round(),
            "volume": (self.volume * 100.0).round(),
            "shuffle": self.shuffle,
            "repeat": match self.repeat.as_str() { "Track" => "one", "Playlist" => "all", _ => "off" },
        })
    }

    pub fn render(&self) -> String {
        let mut out = String::new();
        if !self.has_track() {
            out.push_str("Nothing playing\n");
        } else {
            out.push_str(&format!("{}: {}\n", self.state, self.title));
            if !self.artist.is_empty() {
                out.push_str(&format!("  by {}\n", self.artist));
            }
            if !self.album.is_empty() {
                out.push_str(&format!("  on {}\n", self.album));
            }
            out.push_str(&format!("  {} / {}\n", fmt_time(self.position_s), fmt_time(self.length_s)));
        }
        let repeat = match self.repeat.as_str() { "Track" => "one", "Playlist" => "all", _ => "off" };
        out.push_str(&format!(
            "volume {}%, shuffle {}, repeat {}\n",
            (self.volume * 100.0).round(),
            if self.shuffle { "on" } else { "off" },
            repeat
        ));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> Result<Command, String> {
        let v: Vec<String> = s.split_whitespace().map(String::from).collect();
        parse(&v)
    }

    fn play(source: Option<Source>, count: Option<u32>, shuffle: bool) -> Command {
        Command::Play { source, count, shuffle, background: false }
    }

    #[test]
    fn version_and_help() {
        assert_eq!(p("--version"), Ok(Command::Version));
        assert_eq!(p("-V"), Ok(Command::Version));
        assert_eq!(p("version"), Ok(Command::Version));
        assert_eq!(p("--help"), Ok(Command::Help));
        assert_eq!(p("-h"), Ok(Command::Help));
    }

    #[test]
    fn plain_play_resumes() {
        assert_eq!(p("play"), Ok(play(None, None, false)));
        assert!(p("play --shuffle").is_err(), "shuffle needs a source");
    }

    #[test]
    fn play_recent_added() {
        assert_eq!(p("play recent-added"), Ok(play(Some(Source::RecentAdded), None, false)));
        assert_eq!(p("play recent-added -n 10 --shuffle"), Ok(play(Some(Source::RecentAdded), Some(10), true)));
        assert_eq!(p("play recent-added --count=5 -s"), Ok(play(Some(Source::RecentAdded), Some(5), true)));
        assert_eq!(p("play added"), Ok(play(Some(Source::RecentAdded), None, false)));
        assert_eq!(p("play recent-played -n 3"), Ok(play(Some(Source::RecentPlayed), Some(3), false)));
    }

    #[test]
    fn background_modifier() {
        let bg = |source, count, shuffle| Command::Play { source, count, shuffle, background: true };
        assert_eq!(p("play -b"), Ok(bg(None, None, false)));
        assert_eq!(p("play recent-added -s -b"), Ok(bg(Some(Source::RecentAdded), None, true)));
        assert_eq!(p("play --background recent-played -n 2"), Ok(bg(Some(Source::RecentPlayed), Some(2), false)));
        assert_eq!(p("shuffle-recent -b"), Ok(bg(Some(Source::RecentAdded), None, true)));
        assert_eq!(p("shuffle-recent 7 --background"), Ok(bg(Some(Source::RecentAdded), Some(7), true)));
        assert_eq!(p("play playlist Mix -b"), Ok(bg(Some(Source::Playlist("Mix".into())), None, false)));
        assert!(p("shuffle-recent -b 1 2").is_err());
    }

    #[test]
    fn shuffle_recent_is_shorthand() {
        assert_eq!(p("shuffle-recent"), Ok(play(Some(Source::RecentAdded), None, true)));
        assert_eq!(p("shuffle-recent 10"), Ok(play(Some(Source::RecentAdded), Some(10), true)));
        assert!(p("shuffle-recent 0").is_err());
        assert!(p("shuffle-recent 101").is_err());
        assert!(p("shuffle-recent ten").is_err());
        assert!(p("shuffle-recent 1 2").is_err());
    }

    #[test]
    fn play_playlist_takes_a_multi_word_name() {
        assert_eq!(
            p("play playlist Road Trip -s"),
            Ok(play(Some(Source::Playlist("Road Trip".into())), None, true))
        );
        assert!(p("play playlist").is_err());
    }

    #[test]
    fn play_rejects_junk() {
        assert!(p("play recent-added extra").is_err());
        assert!(p("play nonsense").is_err());
        assert!(p("play recent-added --bogus").is_err());
        assert!(p("play recent-added -n").is_err());
        assert!(p("play recent-added -n x").is_err());
    }

    #[test]
    fn transport_commands() {
        assert_eq!(p("pause"), Ok(Command::Pause));
        assert_eq!(p("toggle"), Ok(Command::Toggle));
        assert_eq!(p("next"), Ok(Command::Next));
        assert_eq!(p("skip"), Ok(Command::Next));
        assert_eq!(p("prev"), Ok(Command::Prev));
        assert_eq!(p("stop"), Ok(Command::Stop));
        assert!(p("next now").is_err());
    }

    #[test]
    fn seek_absolute_and_relative() {
        assert_eq!(p("seek 90"), Ok(Command::Seek(Seek::Abs(90.0))));
        assert_eq!(p("seek +15"), Ok(Command::Seek(Seek::Rel(15.0))));
        assert_eq!(p("seek -30"), Ok(Command::Seek(Seek::Rel(-30.0))));
        assert!(p("seek").is_err());
        assert!(p("seek abc").is_err());
        assert!(p("seek NaN").is_err());
    }

    #[test]
    fn volume() {
        assert_eq!(p("volume"), Ok(Command::Volume(None)));
        assert_eq!(p("volume 40"), Ok(Command::Volume(Some(Level::Abs(40)))));
        assert_eq!(p("volume +10"), Ok(Command::Volume(Some(Level::Rel(10)))));
        assert_eq!(p("volume -5"), Ok(Command::Volume(Some(Level::Rel(-5)))));
        assert!(p("volume 101").is_err());
        assert!(p("volume 1.5").is_err());
    }

    #[test]
    fn shuffle_and_repeat() {
        assert_eq!(p("shuffle"), Ok(Command::Shuffle(None)));
        assert_eq!(p("shuffle on"), Ok(Command::Shuffle(Some(Switch::On))));
        assert_eq!(p("shuffle off"), Ok(Command::Shuffle(Some(Switch::Off))));
        assert_eq!(p("shuffle toggle"), Ok(Command::Shuffle(Some(Switch::Toggle))));
        assert!(p("shuffle maybe").is_err());
        assert_eq!(p("repeat one"), Ok(Command::Repeat(Some(RepeatArg::One))));
        assert_eq!(p("repeat all"), Ok(Command::Repeat(Some(RepeatArg::All))));
        assert_eq!(p("repeat"), Ok(Command::Repeat(None)));
        assert!(p("repeat sometimes").is_err());
    }

    #[test]
    fn info_commands() {
        assert_eq!(p("status"), Ok(Command::Status { json: false }));
        assert_eq!(p("status --json"), Ok(Command::Status { json: true }));
        assert!(p("status --xml").is_err());
        assert_eq!(p("queue"), Ok(Command::Queue));
        assert_eq!(p("open"), Ok(Command::Open));
        assert_eq!(p("quit"), Ok(Command::Quit));
    }

    #[test]
    fn there_is_no_login_command() {
        for c in ["login", "signin", "sign-in", "auth", "logout"] {
            assert!(p(c).unwrap_err().contains("unknown command"), "{c}");
        }
    }

    #[test]
    fn unknown_command_errors() {
        assert!(p("frobnicate").unwrap_err().contains("frobnicate"));
    }

    #[test]
    fn commands_are_case_insensitive() {
        assert_eq!(p("PAUSE"), Ok(Command::Pause));
        assert_eq!(p("Play Recent-Added"), Ok(play(Some(Source::RecentAdded), None, false)));
    }

    #[test]
    fn gui_flags_are_not_cli() {
        let v = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert!(!is_cli(&v(&[])));
        assert!(!is_cli(&v(&["--mock"])));
        assert!(!is_cli(&v(&["--background"])));
        assert!(!is_cli(&v(&["--gapplication-service"])));
        assert!(is_cli(&v(&["play"])));
        assert!(is_cli(&v(&["--version"])));
        assert!(is_cli(&v(&["--help"])));
    }

    #[test]
    fn time_format() {
        assert_eq!(fmt_time(0.0), "0:00");
        assert_eq!(fmt_time(65.4), "1:05");
        assert_eq!(fmt_time(3600.0), "1:00:00");
        assert_eq!(fmt_time(-5.0), "0:00");
    }

    #[test]
    fn status_render_and_json() {
        let s = Status {
            state: "Playing".into(),
            title: "Time".into(),
            artist: "Pink Floyd".into(),
            album: "The Dark Side of the Moon".into(),
            position_s: 83.0,
            length_s: 413.0,
            volume: 0.8,
            shuffle: true,
            repeat: "Playlist".into(),
        };
        let r = s.render();
        assert!(r.starts_with("Playing: Time\n"));
        assert!(r.contains("by Pink Floyd") && r.contains("1:23 / 6:53"));
        assert!(r.contains("volume 80%, shuffle on, repeat all"));
        let j = s.to_json();
        assert_eq!(j["state"], "playing");
        assert_eq!(j["volume"], 80.0);
        assert_eq!(j["repeat"], "all");
        assert_eq!(Status::default().render(), "Nothing playing\nvolume 0%, shuffle off, repeat off\n");
    }

    #[test]
    fn version_matches_cargo() {
        assert_eq!(VERSION, env!("CARGO_PKG_VERSION"));
    }
}
