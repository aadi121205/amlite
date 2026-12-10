//! End-to-end MPRIS test on a private `dbus-daemon` (skipped if there is none), so it
//! never touches the user's real session bus. Checks properties, the order of
//! signals on a track change (`Metadata` then `Seeked(0)`), jump detection,
//! `xesam:asText` = full lyrics, Shuffle/LoopStatus both ways, and name release.

mod common;

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use amlite::model::TrackInfo;
use amlite::mpris::{Mpris, MprisCmd};
use common::{PrivateBus, settle, sh, wait_until};
use gtk::{gio, glib};

fn gdbus_call(dest: &str, method: &str, extra: &[&str]) -> Vec<String> {
    let mut v: Vec<String> = ["gdbus", "call", "--session", "--dest", dest, "--object-path", "/org/mpris/MediaPlayer2", "--method", method]
        .iter()
        .map(|s| s.to_string())
        .collect();
    v.extend(extra.iter().map(|s| s.to_string()));
    v
}

async fn get(name: &str, prop: &str) -> String {
    sh(gdbus_call(name, "org.freedesktop.DBus.Properties.Get", &["org.mpris.MediaPlayer2.Player", prop])).await
}

async fn set(name: &str, prop: &str, value: &str) -> String {
    sh(gdbus_call(name, "org.freedesktop.DBus.Properties.Set", &["org.mpris.MediaPlayer2.Player", prop, value])).await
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
fn mpris_on_private_bus() {
    let Some(_bus) = PrivateBus::start() else {
        eprintln!("no dbus-daemon / gdbus; skipping");
        return;
    };
    let ctx = glib::MainContext::new();
    ctx.with_thread_default(|| ctx.block_on(run())).unwrap();
}

fn track(id: &str, name: &str, ms: u64) -> TrackInfo {
    TrackInfo {
        id: id.into(),
        name: name.into(),
        artist: "Test Artist".into(),
        album: "Test Album".into(),
        artwork_url: "https://example.invalid/{w}x{h}bb.jpg".into(),
        duration_ms: ms,
        ..Default::default()
    }
}

async fn run() {
    let suffix = "amlite.test";
    let name = format!("org.mpris.MediaPlayer2.{suffix}");
    let (tx, rx) = async_channel::unbounded();
    let mpris = Mpris::start_with_suffix(suffix, tx).await.expect("start mpris");

    // Record every signal on the MPRIS object path, in arrival order.
    let watcher = gio::bus_get_future(gio::BusType::Session).await.expect("bus");
    let signals: Rc<RefCell<Vec<String>>> = Rc::default();
    let s = signals.clone();
    #[allow(deprecated)]
    let _sub = watcher.signal_subscribe(
        None,
        None,
        None,
        Some("/org/mpris/MediaPlayer2"),
        None,
        gio::DBusSignalFlags::NONE,
        move |_, _, _, _, member, params| s.borrow_mut().push(format!("{member} {}", params.print(true))),
    );
    let seen = |needle: &'static str| {
        let s = signals.clone();
        move || s.borrow().iter().any(|x| x.contains(needle))
    };

    let t = track("1440818588", "Test & Song", 200_000);
    mpris.set_track(&t);
    mpris.set_playing(true);
    mpris.set_position_us(30_000_000);
    mpris.set_volume(0.25);
    mpris.set_can_go_prev(false);
    settle(300).await;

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
        "'mpris:trackid': <objectpath '/org/amlite/track/1440818588'>",
        "'mpris:length': <int64 200000000>",
        "'mpris:artUrl': <'https://example.invalid/600x600bb.jpg'>",
        "'xesam:url': <'https://music.apple.com/song/1440818588'>",
        "'Position': <int64 30000000>",
        "'Volume': <0.25>",
        "'CanGoPrevious': <false>",
        "'CanGoNext': <true>",
        "'CanSeek': <true>",
        "'Shuffle': <false>",
        "'LoopStatus': <'None'>",
    ] {
        assert!(props.contains(needle), "missing {needle} in {props}");
    }
    // No lyrics yet: the key is absent (not an empty string).
    assert!(!props.contains("xesam:asText"), "{props}");

    // Full plain lyrics go into xesam:asText.
    mpris.set_lyrics_text(Some("First line\nSecond line\n\nThird line"));
    settle(200).await;
    let md = get(&name, "Metadata").await;
    assert!(md.contains("'xesam:asText': <'First line\\nSecond line\\n\\nThird line'>"), "{md}");
    mpris.set_lyrics_text(Some("   "));
    settle(200).await;
    assert!(!get(&name, "Metadata").await.contains("xesam:asText"));
    mpris.set_lyrics_text(Some("First line"));

    // Regular progress is silent; a jump > 2 s emits Seeked with the new position.
    settle(200).await;
    signals.borrow_mut().clear();
    mpris.set_position_us(30_250_000);
    mpris.set_position_us(31_500_000);
    settle(300).await;
    assert!(!signals.borrow().iter().any(|s| s.starts_with("Seeked")), "{:?}", signals.borrow());
    mpris.set_position_us(95_000_000);
    wait_until("Seeked(95 s)", 5, seen("Seeked (int64 95000000,)")).await;
    assert!(get(&name, "Position").await.contains("int64 95000000"));

    // Track change: Metadata (new trackid/title/length, old lyrics dropped) then
    // Seeked(0), and Position reads 0 immediately.
    signals.borrow_mut().clear();
    let t2 = track("999", "Second Song", 123_000);
    mpris.set_track(&t2);
    assert!(get(&name, "Position").await.contains("<int64 0>"));
    wait_until("Seeked(0) after track change", 5, seen("Seeked (int64 0,)")).await;
    {
        let sig = signals.borrow();
        let md_idx = sig
            .iter()
            .position(|s| s.starts_with("PropertiesChanged") && s.contains("/org/amlite/track/999"))
            .unwrap_or_else(|| panic!("no Metadata PropertiesChanged in {sig:?}"));
        let seek_idx = sig.iter().position(|s| s.starts_with("Seeked")).unwrap();
        assert!(md_idx < seek_idx, "Metadata must precede Seeked: {sig:?}");
        let md = &sig[md_idx];
        assert!(md.contains("'xesam:title': <'Second Song'>"), "{md}");
        assert!(md.contains("'mpris:length': <int64 123000000>"), "{md}");
        assert!(!md.contains("xesam:asText"), "stale lyrics leaked into new track: {md}");
    }
    eprintln!("track-change signals: {:#?}", signals.borrow());
    // Re-setting the same track does not reset the position or emit Seeked.
    mpris.set_position_us(10_000_000);
    settle(200).await;
    signals.borrow_mut().clear();
    mpris.set_track(&t2);
    settle(300).await;
    assert!(signals.borrow().is_empty(), "{:?}", signals.borrow());
    assert!(get(&name, "Position").await.contains("int64 10000000"));

    // Shuffle / LoopStatus: app → MPRIS (PropertiesChanged) ...
    signals.borrow_mut().clear();
    mpris.set_shuffle(true);
    mpris.set_repeat(2);
    wait_until("Shuffle changed", 5, seen("'Shuffle': <true>")).await;
    wait_until("LoopStatus changed", 5, seen("'LoopStatus': <'Playlist'>")).await;
    mpris.set_repeat(1);
    wait_until("LoopStatus Track", 5, seen("'LoopStatus': <'Track'>")).await;
    // ... and MPRIS → app.
    set(&name, "Shuffle", "<false>").await;
    assert_eq!(expect_cmd(&rx).await, MprisCmd::SetShuffle(false));
    set(&name, "LoopStatus", "<'Playlist'>").await;
    assert_eq!(expect_cmd(&rx).await, MprisCmd::SetRepeat(2));
    set(&name, "LoopStatus", "<'None'>").await;
    assert_eq!(expect_cmd(&rx).await, MprisCmd::SetRepeat(0));

    // Methods are forwarded as MprisCmd.
    sh(gdbus_call(&name, "org.mpris.MediaPlayer2.Player.PlayPause", &[])).await;
    assert_eq!(expect_cmd(&rx).await, MprisCmd::PlayPause);
    sh(gdbus_call(&name, "org.mpris.MediaPlayer2.Player.Next", &[])).await;
    assert_eq!(expect_cmd(&rx).await, MprisCmd::Next);
    sh(gdbus_call(&name, "org.mpris.MediaPlayer2.Player.Previous", &[])).await;
    assert_eq!(expect_cmd(&rx).await, MprisCmd::Previous);
    sh(gdbus_call(&name, "org.mpris.MediaPlayer2.Player.Seek", &["--", "-5000000"])).await;
    assert_eq!(expect_cmd(&rx).await, MprisCmd::Seek(-5_000_000));
    // SetPosition with a stale track id is ignored; the matching one is forwarded.
    sh(gdbus_call(&name, "org.mpris.MediaPlayer2.Player.SetPosition", &["/org/amlite/track/1440818588", "1000000"])).await;
    sh(gdbus_call(&name, "org.mpris.MediaPlayer2.Player.SetPosition", &["/org/amlite/track/999", "42000000"])).await;
    assert_eq!(expect_cmd(&rx).await, MprisCmd::SetPosition(42_000_000));
    set(&name, "Volume", "<0.5>").await;
    assert_eq!(expect_cmd(&rx).await, MprisCmd::Volume(0.5));
    sh(gdbus_call(&name, "org.mpris.MediaPlayer2.Raise", &[])).await;
    assert_eq!(expect_cmd(&rx).await, MprisCmd::Raise);
    assert!(rx.is_empty());

    // Nothing playing: Stopped, empty metadata, position 0.
    signals.borrow_mut().clear();
    mpris.clear();
    wait_until("Stopped", 5, seen("'PlaybackStatus': <'Stopped'>")).await;
    let md = get(&name, "Metadata").await;
    assert!(!md.contains("xesam:title") && !md.contains("mpris:trackid"), "{md}");
    assert!(get(&name, "Position").await.contains("<int64 0>"));
    let status = get(&name, "PlaybackStatus").await;
    assert!(status.contains("'Stopped'"), "{status}");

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
