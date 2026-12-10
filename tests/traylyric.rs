//! `org.gnome.Shell.TrayLyric` client against a fake Dynamic Music Pill service on a
//! private `dbus-daemon` (skipped if there is none): what is sent when, sender,
//! word timings + throttled `positionMs`, clears, and resend after the service
//! disappears and comes back (extension reload).

mod common;

use std::cell::RefCell;
use std::rc::Rc;

use amlite::lyrics::{Line, Lyrics, Word};
use amlite::traylyric::{self, TrayLyric};
use common::{PrivateBus, settle, wait_until};
use gtk::{gio, glib};
use serde_json::Value;

const XML: &str = r#"<node><interface name="org.gnome.Shell.TrayLyric">
  <method name="LikeThisTrack"><arg type="b" name="liked"/></method>
  <method name="UpdateLyric"><arg type="s" name="current_lyric"/></method>
</interface></node>"#;

#[test]
fn traylyric_on_private_bus() {
    let Some(bus) = PrivateBus::start() else {
        eprintln!("no dbus-daemon / gdbus; skipping");
        return;
    };
    let ctx = glib::MainContext::new();
    ctx.with_thread_default(|| ctx.block_on(run(bus.address.clone()))).unwrap();
}

/// The fake extension: its own connection, owning the name, recording calls.
struct FakePill {
    conn: gio::DBusConnection,
    owner: Option<gio::OwnerId>,
    calls: Rc<RefCell<Vec<Value>>>,
}

impl FakePill {
    async fn new(address: &str) -> FakePill {
        let conn = gio::DBusConnection::for_address_future(
            address,
            gio::DBusConnectionFlags::AUTHENTICATION_CLIENT | gio::DBusConnectionFlags::MESSAGE_BUS_CONNECTION,
            None,
        )
        .await
        .expect("connect");
        let info = gio::DBusNodeInfo::for_xml(XML).unwrap().lookup_interface("org.gnome.Shell.TrayLyric").unwrap();
        let calls: Rc<RefCell<Vec<Value>>> = Rc::default();
        let c = calls.clone();
        conn.register_object(traylyric::OBJECT_PATH, &info)
            .method_call(move |_, _, _, _, method, params, inv| {
                if method == "UpdateLyric" {
                    let (s,) = params.get::<(String,)>().unwrap();
                    c.borrow_mut().push(serde_json::from_str(&s).expect("valid JSON"));
                }
                inv.return_value(None);
            })
            .build()
            .unwrap();
        let mut f = FakePill { conn, owner: None, calls };
        f.own();
        f
    }

    fn own(&mut self) {
        self.owner = Some(gio::bus_own_name_on_connection(
            &self.conn,
            traylyric::BUS_NAME,
            gio::BusNameOwnerFlags::NONE,
            |_, _| {},
            |_, _| {},
        ));
    }

    fn release(&mut self) {
        if let Some(o) = self.owner.take() {
            gio::bus_unown_name(o);
        }
    }

    fn contents(&self) -> Vec<String> {
        self.calls.borrow().iter().map(|v| v["content"].as_str().unwrap().to_string()).collect()
    }
}

fn lyrics() -> Lyrics {
    let line = |s, e, t: &str| Line { start_ms: s, end_ms: e, text: t.into(), ..Default::default() };
    let mut l = Lyrics {
        synced: true,
        lines: vec![line(1000, 3000, "one"), line(3000, 5000, "two words"), line(20000, 22000, "three")],
    };
    l.lines[1].words = vec![
        Word { start_ms: 3000, end_ms: 3500, text: "two ".into() },
        Word { start_ms: 3500, end_ms: 4000, text: "words".into() },
    ];
    l
}

async fn run(address: String) {
    // Absent service: nothing happens, no errors.
    let tray = TrayLyric::new();
    let l = lyrics();
    settle(300).await;
    assert!(!tray.present());
    tray.update(Some(&l), 1500, true);
    tray.clear();

    let mut pill = FakePill::new(&address).await;
    wait_until("TrayLyric name seen", 5, || tray.present()).await;
    let n = |pill: &FakePill| pill.calls.borrow().len();

    // Before the first line: nothing to send.
    tray.update(Some(&l), 500, true);
    settle(200).await;
    assert_eq!(n(&pill), 0);

    // Line changes are sent once.
    tray.update(Some(&l), 1500, true);
    tray.update(Some(&l), 1750, true);
    tray.update(Some(&l), 2000, true);
    wait_until("line one", 5, || n(&pill) == 1).await;
    settle(200).await;
    assert_eq!(n(&pill), 1, "{:?}", pill.calls.borrow());
    assert_eq!(pill.calls.borrow()[0], serde_json::json!({"content": "one", "time": 1000, "sender": "amlite"}));

    // Word-timed line: words + positionMs, refreshed at most every 200 ms.
    tray.update(Some(&l), 3100, true);
    tray.update(Some(&l), 3150, true); // too soon: dropped
    wait_until("line two", 5, || n(&pill) == 2).await;
    settle(250).await;
    tray.update(Some(&l), 3600, true); // due: position refresh
    wait_until("position refresh", 5, || n(&pill) == 3).await;
    {
        let c = pill.calls.borrow();
        assert_eq!(c[1]["content"], "two words");
        assert_eq!(c[1]["positionMs"], 3100);
        assert_eq!(
            c[1]["words"],
            serde_json::json!([{"text": "two", "time": 3000, "hasSpace": true}, {"text": "words", "time": 3500, "hasSpace": false}])
        );
        assert_eq!(c[2]["content"], "two words");
        assert_eq!(c[2]["positionMs"], 3600);
    }
    // Paused: nothing is sent.
    settle(250).await;
    tray.update(Some(&l), 3800, false);
    settle(200).await;
    assert_eq!(n(&pill), 3);

    // Instrumental gap, then the track changes: "" clears it (only once).
    tray.update(Some(&l), 9000, true);
    tray.clear();
    tray.clear();
    wait_until("gap + clear", 5, || n(&pill) == 5).await;
    settle(200).await;
    assert_eq!(pill.contents()[3..], ["♪", ""]);

    // New track, no lyrics: nothing to send (already clear).
    tray.update(None, 1500, true);
    settle(200).await;
    assert_eq!(n(&pill), 5);

    // Extension reloaded: name vanishes (nothing sent meanwhile) and comes back,
    // then the current line is sent again.
    tray.update(Some(&l), 1500, true);
    wait_until("line one again", 5, || n(&pill) == 6).await;
    pill.release();
    wait_until("name vanished", 5, || !tray.present()).await;
    tray.update(Some(&l), 21000, true);
    settle(200).await;
    assert_eq!(n(&pill), 6);
    pill.own();
    wait_until("name back", 5, || tray.present()).await;
    tray.update(Some(&l), 21100, true);
    wait_until("resend after reappear", 5, || n(&pill) == 7).await;
    assert_eq!(pill.contents()[6], "three");

    // Lyrics end: "".
    tray.update(Some(&l), 60000, true);
    wait_until("end clear", 5, || n(&pill) == 8).await;
    assert_eq!(pill.contents()[7], "");
    assert!(pill.calls.borrow().iter().all(|v| v["sender"] == "amlite"));

    // Dropping the client while showing a line clears it.
    tray.update(Some(&l), 1500, true);
    wait_until("line one (3)", 5, || n(&pill) == 9).await;
    drop(tray);
    wait_until("clear on drop", 5, || n(&pill) == 10).await;
    assert_eq!(pill.contents()[9], "");
    eprintln!("UpdateLyric calls: {:#?}", pill.calls.borrow());
}
