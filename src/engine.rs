//! Client for the headless playback engine (engine/engine.py).
//! Speaks the newline-delimited JSON protocol from docs/ARCHITECTURE.md.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::rc::Rc;

use gtk::glib;
use serde_json::{json, Value};

type Reply = async_channel::Sender<Result<Value, String>>;

/// Messages produced by the reader thread.
enum Incoming {
    Line(Value),
    Exited,
}

pub struct Engine {
    child: RefCell<Option<Child>>,
    stdin: RefCell<Option<ChildStdin>>,
    next_id: Cell<u64>,
    pending: RefCell<HashMap<u64, Reply>>,
    events_tx: async_channel::Sender<Value>,
    generation: Cell<u64>,
    /// Extra args for the mock engine (used by the screenshot tour).
    pub mock_args: RefCell<Vec<String>>,
}

pub fn engine_script() -> PathBuf {
    if let Ok(p) = std::env::var("AMLITE_ENGINE") {
        return PathBuf::from(p);
    }
    let candidates = [
        std::env::current_exe()
            .ok()
            .and_then(|e| e.parent().map(|d| d.join("../share/amlite/engine/engine.py"))),
        Some(PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/engine/engine.py"))),
        Some(PathBuf::from("/usr/share/amlite/engine/engine.py")),
    ];
    candidates
        .into_iter()
        .flatten()
        .find(|p| p.exists())
        .unwrap_or_else(|| PathBuf::from("engine/engine.py"))
}

impl Engine {
    /// Create the engine client. Unsolicited events arrive on the returned receiver.
    pub fn new() -> (Rc<Self>, async_channel::Receiver<Value>) {
        let (events_tx, events_rx) = async_channel::unbounded();
        let e = Rc::new(Engine {
            child: RefCell::new(None),
            stdin: RefCell::new(None),
            next_id: Cell::new(1),
            pending: RefCell::new(HashMap::new()),
            events_tx,
            generation: Cell::new(0),
            mock_args: RefCell::new(Vec::new()),
        });
        (e, events_rx)
    }

    /// (Re)start the engine process.
    pub fn start(self: &Rc<Self>, python: &str, mock: bool) {
        self.stop();
        let generation = self.generation.get() + 1;
        self.generation.set(generation);

        let mut cmd = Command::new(python);
        cmd.arg("-I").arg(engine_script());
        if mock {
            cmd.arg("--mock").args(self.mock_args.borrow().iter());
        }
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit());
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                let _ = self.events_tx.send_blocking(json!({
                    "event": "error", "fatal": true,
                    "message": format!("could not start engine ({python}): {e}")
                }));
                return;
            }
        };
        let stdout = child.stdout.take().unwrap();
        *self.stdin.borrow_mut() = child.stdin.take();
        *self.child.borrow_mut() = Some(child);

        let (tx, rx) = async_channel::unbounded::<Incoming>();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if line.trim().is_empty() {
                    continue;
                }
                match serde_json::from_str::<Value>(&line) {
                    Ok(v) => {
                        if tx.send_blocking(Incoming::Line(v)).is_err() {
                            return;
                        }
                    }
                    Err(_) => eprintln!("[engine] non-JSON stdout: {line}"),
                }
            }
            let _ = tx.send_blocking(Incoming::Exited);
        });

        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            while let Ok(msg) = rx.recv().await {
                let Some(this) = this.upgrade() else { return };
                if this.generation.get() != generation {
                    return; // superseded by a restart
                }
                match msg {
                    Incoming::Line(v) => this.dispatch(v),
                    Incoming::Exited => {
                        this.fail_pending("engine exited");
                        *this.stdin.borrow_mut() = None;
                        let _ = this.events_tx.send(json!({"event": "exited"})).await;
                        return;
                    }
                }
            }
        });
    }

    fn dispatch(&self, v: Value) {
        if let Some(id) = v.get("id").and_then(Value::as_u64) {
            if let Some(reply) = self.pending.borrow_mut().remove(&id) {
                let res = if v.get("ok").and_then(Value::as_bool).unwrap_or(false) {
                    Ok(v.get("data").cloned().unwrap_or(Value::Null))
                } else {
                    Err(v.get("error").and_then(Value::as_str).unwrap_or("unknown error").to_string())
                };
                let _ = reply.try_send(res);
            }
        } else if v.get("event").is_some() {
            let _ = self.events_tx.try_send(v);
        }
    }

    fn fail_pending(&self, why: &str) {
        for (_, r) in self.pending.borrow_mut().drain() {
            let _ = r.try_send(Err(why.to_string()));
        }
    }

    pub fn stop(&self) {
        if let Some(mut stdin) = self.stdin.borrow_mut().take() {
            let _ = writeln!(stdin, "{}", json!({"id": 0, "cmd": "quit"}));
        }
        if let Some(mut child) = self.child.borrow_mut().take() {
            // Give it a moment to exit cleanly, then kill.
            for _ in 0..20 {
                if matches!(child.try_wait(), Ok(Some(_))) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            let _ = child.kill();
            let _ = child.wait();
        }
        self.fail_pending("engine stopped");
    }

    /// Send a command and await its response.
    pub async fn request(&self, mut cmd: Value) -> Result<Value, String> {
        let id = self.next_id.get();
        self.next_id.set(id + 1);
        cmd["id"] = json!(id);
        let (tx, rx) = async_channel::bounded(1);
        {
            let mut stdin = self.stdin.borrow_mut();
            let Some(stdin) = stdin.as_mut() else {
                return Err("engine not running".into());
            };
            self.pending.borrow_mut().insert(id, tx);
            if let Err(e) = writeln!(stdin, "{cmd}").and_then(|_| stdin.flush()) {
                self.pending.borrow_mut().remove(&id);
                return Err(format!("engine write failed: {e}"));
            }
        }
        rx.recv().await.unwrap_or_else(|_| Err("engine closed".into()))
    }

    /// Fire-and-forget command; errors are reported as error events.
    pub fn send(self: &Rc<Self>, cmd: Value) {
        let this = self.clone();
        glib::spawn_future_local(async move {
            if let Err(e) = this.request(cmd.clone()).await {
                let _ = this
                    .events_tx
                    .send(json!({"event": "error", "fatal": false,
                                 "message": format!("{}: {e}", cmd["cmd"].as_str().unwrap_or("?"))}))
                    .await;
            }
        });
    }

    pub async fn api(&self, path: &str, params: Value) -> Result<Value, String> {
        self.request(json!({"cmd": "api", "path": path, "params": params})).await
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.stop();
    }
}
