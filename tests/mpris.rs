//! End-to-end MPRIS test on the real session bus (skipped if there is none).
//! Uses a unique bus name (`org.mpris.MediaPlayer2.amlite.test<pid>`) so it doesn't
//! clash with a running amlite, and checks the name is released at the end.

use std::process::Command;
use std::time::Duration;

use amlite::model::TrackInfo;
use amlite::mpris::{Mpris, MprisCmd};
use gtk::glib;

async fn sh(args: Vec<String>) -> String {
    let (tx, rx) = async_channel::bounded(1);
    std::thread::spawn(move || {
        let out = Command::new(&args[0]).args(&args[1..]).output();
        let s = match out {
            Ok(o) => format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)),
            Err(e) => format!("spawn error: {e}"),
        };
        let _ = tx.send_blocking(s);
    });
    rx.recv().await.unwrap()
}

fn gdbus_call(dest: &str, method: &str, extra: &[&str]) -> Vec<String> {
    let mut v: Vec<String> = ["gdbus", "call", "--session", "--dest", dest, "--object-path", "/org/mpris/MediaPlayer2", "--method", method]
        .iter()
        .map(|s| s.to_string())
        .collect();
    v.extend(extra.iter().map(|s| s.to_string()));
    v
}

async fn expect_cmd(rx: &async_channel::Receiver<MprisCmd>) -> MprisCmd {
    glib::future_with_timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("timed out waiting for MprisCmd")
        .unwrap()
}

async fn name_has_owner(name: &str) -> bool {
    let out = sh(vec![
        "gdbus".into(),
        "call".into(),
        "--session".into(),
        "--dest".into(),
        "org.freedesktop.DBus".into(),
        "--object-path".into(),
        "/org/freedesktop/DBus".into(),
        "--method".into(),
        "org.freedesktop.DBus.NameHasOwner".into(),
        name.into(),
    ])
    .await;
    out.contains("true")
}

#[test]
fn mpris_on_session_bus() {
    if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none() || Command::new("gdbus").arg("help").output().is_err() {
        eprintln!("no session bus / gdbus; skipping");
        return;
    }
    let ctx = glib::MainContext::new();
    ctx.with_thread_default(|| ctx.block_on(run())).unwrap();
}

async fn run() {
    let suffix = format!("amlite.test{}", std::process::id());
    let name = format!("org.mpris.MediaPlayer2.{suffix}");
    let (tx, rx) = async_channel::unbounded();
    let mpris = Mpris::start_with_suffix(&suffix, tx).await.expect("start mpris");

    let t = TrackInfo {
        id: "1440818588".into(),
        name: "Test & Song".into(),
        artist: "Test Artist".into(),
        album: "Test Album".into(),
        artwork_url: "https://example.invalid/{w}x{h}bb.jpg".into(),
        duration_ms: 200_000,
        ..Default::default()
    };
    mpris.set_track(&t, Some("current lyric line"));
    mpris.set_playing(true);
    mpris.set_position_us(30_000_000);
    mpris.set_volume(0.25);
    mpris.set_can_go_prev(false);

    // Introspection shows the player interface.
    let intro = sh(["gdbus", "introspect", "--session", "--dest", &name, "--object-path", "/org/mpris/MediaPlayer2"]
        .iter()
        .map(|s| s.to_string())
        .collect())
    .await;
    assert!(intro.contains("interface org.mpris.MediaPlayer2.Player"), "{intro}");
    assert!(intro.contains("PlayPause"), "{intro}");

    let root = sh(gdbus_call(&name, "org.freedesktop.DBus.Properties.GetAll", &["org.mpris.MediaPlayer2"])).await;
    assert!(root.contains("'Identity': <'amlite'>"), "{root}");
    assert!(root.contains("'DesktopEntry': <'amlite'>"), "{root}");

    let props = sh(gdbus_call(&name, "org.freedesktop.DBus.Properties.GetAll", &["org.mpris.MediaPlayer2.Player"])).await;
    for needle in [
        "'PlaybackStatus': <'Playing'>",
        "'xesam:title': <'Test & Song'>",
        "'xesam:artist': <['Test Artist']>",
        "'xesam:album': <'Test Album'>",
        "'xesam:asText': <'current lyric line'>",
        "'mpris:trackid': <objectpath '/org/amlite/track/1440818588'>",
        "'mpris:length': <int64 200000000>",
        "'mpris:artUrl': <'https://example.invalid/600x600bb.jpg'>",
        "'xesam:url': <'https://music.apple.com/song/1440818588'>",
        "'Position': <int64 30000000>",
        "'Volume': <0.25>",
        "'CanGoPrevious': <false>",
        "'CanGoNext': <true>",
        "'CanSeek': <true>",
    ] {
        assert!(props.contains(needle), "missing {needle} in {props}");
    }

    // Lyric line updates go through.
    mpris.set_lyric_line(Some("next line"));
    let md = sh(gdbus_call(&name, "org.freedesktop.DBus.Properties.Get", &["org.mpris.MediaPlayer2.Player", "Metadata"])).await;
    assert!(md.contains("'xesam:asText': <'next line'>"), "{md}");

    // Methods are forwarded as MprisCmd.
    sh(gdbus_call(&name, "org.mpris.MediaPlayer2.Player.PlayPause", &[])).await;
    assert_eq!(expect_cmd(&rx).await, MprisCmd::PlayPause);
    sh(gdbus_call(&name, "org.mpris.MediaPlayer2.Player.Next", &[])).await;
    assert_eq!(expect_cmd(&rx).await, MprisCmd::Next);
    sh(gdbus_call(&name, "org.mpris.MediaPlayer2.Player.Seek", &["--", "-5000000"])).await;
    assert_eq!(expect_cmd(&rx).await, MprisCmd::Seek(-5_000_000));
    // SetPosition with a stale track id is ignored; the matching one is forwarded.
    sh(gdbus_call(&name, "org.mpris.MediaPlayer2.Player.SetPosition", &["/org/amlite/track/999", "1000000"])).await;
    sh(gdbus_call(&name, "org.mpris.MediaPlayer2.Player.SetPosition", &["/org/amlite/track/1440818588", "42000000"])).await;
    assert_eq!(expect_cmd(&rx).await, MprisCmd::SetPosition(42_000_000));
    sh(gdbus_call(&name, "org.freedesktop.DBus.Properties.Set", &["org.mpris.MediaPlayer2.Player", "Volume", "<0.5>"])).await;
    assert_eq!(expect_cmd(&rx).await, MprisCmd::Volume(0.5));
    sh(gdbus_call(&name, "org.mpris.MediaPlayer2.Raise", &[])).await;
    assert_eq!(expect_cmd(&rx).await, MprisCmd::Raise);
    assert!(rx.is_empty());

    // Release the bus name.
    assert!(name_has_owner(&name).await);
    mpris.shutdown();
    let mut released = false;
    for _ in 0..50 {
        if !name_has_owner(&name).await {
            released = true;
            break;
        }
        glib::timeout_future(Duration::from_millis(100)).await;
    }
    assert!(released, "bus name {name} still owned after shutdown");
}
