//! End-to-end MPRIS test on a private `dbus-daemon` (skipped if there is none), so it
//! never touches the user's real session bus. Checks properties, the order of
//! signals on a track change (`Metadata` then `Seeked(0)`), jump detection,
//! `xesam:asText` = full lyrics, Shuffle/LoopStatus both ways, and name release.

mod common;

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use amlite::model::TrackInfo;
use amlite::mpris::{LinkKind, Mpris, MprisCmd, PlaylistEntry, TrackStats};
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
    sh(gdbus_call(&name, "org.mpris.MediaPlayer2.Quit", &[])).await;
    assert_eq!(expect_cmd(&rx).await, MprisCmd::Quit);
    assert!(rx.is_empty());

    // OpenUri: Apple Music links play; anything else is refused.
    sh(gdbus_call(&name, "org.mpris.MediaPlayer2.Player.OpenUri", &["https://music.apple.com/us/album/x/1?i=42"])).await;
    assert_eq!(expect_cmd(&rx).await, MprisCmd::Open { kind: LinkKind::Song, id: "42".into() });
    let bad = sh(gdbus_call(&name, "org.mpris.MediaPlayer2.Player.OpenUri", &["file:///x.mp3"])).await;
    assert!(rx.is_empty(), "{bad}");

    // Extra metadata and stats of the current track.
    let mut t3 = track("555", "Detailed", 100_000);
    t3.track_number = 3;
    t3.disc_number = 1;
    t3.composer = "Some Writer".into();
    t3.release_date = "2021-07-09".into();
    t3.explicit = true;
    t3.audio_traits = vec!["lossless".into()];
    mpris.set_track(&t3);
    mpris.set_stats(TrackStats { rating: Some(1), play_count: 12, last_played: Some(86_400) });
    settle(300).await;
    let md = get(&name, "Metadata").await;
    for needle in [
        "'xesam:trackNumber': <3>",
        "'xesam:discNumber': <1>",
        "'xesam:composer': <['Some Writer']>",
        "'xesam:contentCreated': <'2021-07-09T00:00:00Z'>",
        "'xesam:userRating': <1.0>",
        "'xesam:useCount': <12>",
        "'xesam:lastUsed': <'1970-01-02T00:00:00Z'>",
        "'amlite:explicit': <true>",
        "'amlite:audioTraits': <['lossless']>",
    ] {
        assert!(md.contains(needle), "missing {needle} in {md}");
    }

    // TrackList: the queue, with a song queued twice; the current entry is the 2nd copy.
    let root = sh(gdbus_call(&name, "org.freedesktop.DBus.Properties.GetAll", &["org.mpris.MediaPlayer2"])).await;
    assert!(root.contains("'HasTrackList': <true>"), "{root}");
    signals.borrow_mut().clear();
    let q = vec![track("1", "One", 1000), track("555", "Detailed", 100_000), track("2", "Two", 1000), track("555", "Detailed", 100_000)];
    let mut q = q;
    q[1] = t3.clone();
    q[3] = t3.clone();
    mpris.set_queue(q, 3);
    wait_until("TrackListReplaced", 5, seen("TrackListReplaced")).await;
    let tl = |prop: &'static str| {
        let name = name.clone();
        async move {
            sh(gdbus_call(&name, "org.freedesktop.DBus.Properties.Get", &["org.mpris.MediaPlayer2.TrackList", prop])).await
        }
    };
    let tracks = tl("Tracks").await;
    assert!(
        tracks.contains("[objectpath '/org/amlite/track/1', '/org/amlite/track/555', '/org/amlite/track/2', '/org/amlite/track/555_2']"),
        "{tracks}"
    );
    assert!(tl("CanEditTracks").await.contains("true"));
    // Metadata follows the queue entry's id, so SetPosition with it works.
    assert!(get(&name, "Metadata").await.contains("'/org/amlite/track/555_2'"));
    let md = sh(gdbus_call(&name, "org.mpris.MediaPlayer2.TrackList.GetTracksMetadata",
        &["['/org/amlite/track/2', '/org/amlite/track/555_2', '/org/amlite/track/nope']"])).await;
    assert!(md.contains("'xesam:title': <'Two'>") && md.contains("'xesam:useCount': <12>"), "{md}");
    assert_eq!(md.matches("mpris:trackid").count(), 2, "{md}");
    sh(gdbus_call(&name, "org.mpris.MediaPlayer2.TrackList.GoTo", &["/org/amlite/track/2"])).await;
    assert_eq!(expect_cmd(&rx).await, MprisCmd::GoTo(2));
    sh(gdbus_call(&name, "org.mpris.MediaPlayer2.TrackList.RemoveTrack", &["/org/amlite/track/1"])).await;
    assert_eq!(expect_cmd(&rx).await, MprisCmd::Remove(0));
    // The current track can't be removed.
    sh(gdbus_call(&name, "org.mpris.MediaPlayer2.TrackList.RemoveTrack", &["/org/amlite/track/555_2"])).await;
    sh(gdbus_call(&name, "org.mpris.MediaPlayer2.TrackList.AddTrack",
        &["https://music.apple.com/us/song/x/77", "/org/amlite/track/555_2", "false"])).await;
    assert_eq!(expect_cmd(&rx).await, MprisCmd::AddSong { id: "77".into(), next: true, play: false });
    sh(gdbus_call(&name, "org.mpris.MediaPlayer2.TrackList.AddTrack",
        &["https://music.apple.com/us/song/x/78", "/org/mpris/MediaPlayer2/TrackList/NoTrack", "true"])).await;
    assert_eq!(expect_cmd(&rx).await, MprisCmd::AddSong { id: "78".into(), next: true, play: true });
    assert!(rx.is_empty());

    // Playlists.
    mpris.set_playlists(vec![
        PlaylistEntry { id: "p.Zed".into(), name: "zed".into(), art_url: String::new() },
        PlaylistEntry { id: "p.Abc".into(), name: "Abc".into(), art_url: "https://x/a.jpg".into() },
    ]);
    mpris.set_active_playlist(Some(PlaylistEntry { id: "p.Abc".into(), name: "Abc".into(), art_url: String::new() }));
    settle(300).await;
    let pl = |prop: &'static str| {
        let name = name.clone();
        async move {
            sh(gdbus_call(&name, "org.freedesktop.DBus.Properties.Get", &["org.mpris.MediaPlayer2.Playlists", prop])).await
        }
    };
    assert!(pl("PlaylistCount").await.contains("uint32 2"));
    let active = pl("ActivePlaylist").await;
    assert!(active.contains("true") && active.contains("/org/amlite/playlist/p_Abc"), "{active}");
    let list = sh(gdbus_call(&name, "org.mpris.MediaPlayer2.Playlists.GetPlaylists", &["0", "10", "Alphabetical", "false"])).await;
    let (a, z) = (list.find("'Abc'").unwrap(), list.find("'zed'").unwrap());
    assert!(a < z, "{list}");
    sh(gdbus_call(&name, "org.mpris.MediaPlayer2.Playlists.ActivatePlaylist", &["/org/amlite/playlist/p_Zed"])).await;
    assert_eq!(expect_cmd(&rx).await, MprisCmd::ActivatePlaylist("p.Zed".into()));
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
