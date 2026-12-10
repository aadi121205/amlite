//! Background worker that owns Discord RPC and Last.fm so network/IPC never blocks the UI.

use std::sync::mpsc;

use amlite::config::Config;
use amlite::discord::Discord;
use amlite::lastfm::LastFm;
use amlite::model::TrackInfo;

pub enum IntegMsg {
    Track(TrackInfo),
    State { track: TrackInfo, position: f64, playing: bool },
    Scrobble(TrackInfo, u64),
    Clear,
    /// New config, plus a Last.fm password to exchange for a session key (never stored).
    Reconfigure(Config, Option<String>),
}

pub struct Integrations {
    tx: mpsc::Sender<IntegMsg>,
}

impl Integrations {
    pub fn spawn(cfg: &Config) -> Self {
        let (tx, rx) = mpsc::channel::<IntegMsg>();
        let cfg = cfg.clone();
        std::thread::Builder::new()
            .name("amlite-integrations".into())
            .spawn(move || worker(cfg, rx))
            .expect("spawn integrations thread");
        Integrations { tx }
    }

    pub fn send(&self, m: IntegMsg) {
        let _ = self.tx.send(m);
    }
}

fn make(cfg: &Config) -> (Option<Discord>, Option<LastFm>) {
    let d = (cfg.discord.enabled && !cfg.discord.client_id.is_empty()).then(|| Discord::new(&cfg.discord.client_id));
    let l = (cfg.lastfm.enabled && !cfg.lastfm.api_key.is_empty()).then(|| LastFm::new(&cfg.lastfm));
    (d, l)
}

fn worker(cfg: Config, rx: mpsc::Receiver<IntegMsg>) {
    let (mut discord, mut lastfm) = make(&cfg);
    while let Ok(msg) = rx.recv() {
        match msg {
            IntegMsg::Track(t) => {
                if let Some(d) = discord.as_mut() {
                    d.set(&t, 0.0, true);
                }
                if let Some(l) = lastfm.as_mut() {
                    if let Err(e) = l.now_playing(&t) {
                        eprintln!("[lastfm] now playing: {e}");
                    }
                }
            }
            IntegMsg::State { track, position, playing } => {
                if let Some(d) = discord.as_mut() {
                    d.set(&track, position, playing);
                }
            }
            IntegMsg::Scrobble(t, started) => {
                if let Some(l) = lastfm.as_mut() {
                    if let Err(e) = l.scrobble(&t, started) {
                        eprintln!("[lastfm] scrobble: {e}");
                    }
                }
            }
            IntegMsg::Clear => {
                if let Some(d) = discord.as_mut() {
                    d.clear();
                }
            }
            IntegMsg::Reconfigure(cfg, password) => {
                if let Some(d) = discord.as_mut() {
                    d.clear();
                }
                (discord, lastfm) = make(&cfg);
                if let (Some(l), Some(pw)) = (lastfm.as_mut(), password) {
                    match l.authenticate(&pw) {
                        Ok(_) => eprintln!("[lastfm] authenticated"),
                        Err(e) => eprintln!("[lastfm] auth failed: {e}"),
                    }
                }
            }
        }
    }
}
