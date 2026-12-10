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
    /// Test aids (click tour): with `record`, every command that isn't read-only is appended
    /// to `sent`. With `dry_run` (real-data tour) such commands (playback, queue, sign-in) are
    /// not sent at all and are answered with `{}`, so a test can't touch the user's stream.
    pub record: Cell<bool>,
    pub dry_run: Cell<bool>,
    pub sent: RefCell<Vec<Value>>,
}

/// Commands that never change playback or account state.
fn read_only(cmd: &Value) -> bool {
    match cmd["cmd"].as_str() {
        // Library / playlist / rating writes change the account.
        Some("api") => cmd["method"].as_str().is_none_or(|m| m.eq_ignore_ascii_case("GET")),
        Some("getQueue" | "quit") => true,
        _ => false,
    }
}

/// How long the engine gets to quit cleanly (it flushes localStorage/cookies) before it is killed.
const EXIT_GRACE: std::time::Duration = std::time::Duration::from_secs(5);

/// Wait for `child` to exit on its own for up to `grace`, then kill it.
fn reap(mut child: Child, grace: std::time::Duration) {
    let deadline = std::time::Instant::now() + grace;
    while std::time::Instant::now() < deadline {
        if matches!(child.try_wait(), Ok(Some(_))) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    eprintln!("[engine] did not quit within {grace:?}; killing it");
    let _ = child.kill();
    let _ = child.wait();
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
            record: Cell::new(false),
            dry_run: Cell::new(false),
            sent: RefCell::new(Vec::new()),
        });
        (e, events_rx)
    }

    /// (Re)start the engine process.
    /// (Re)start the engine. A running engine is asked to quit first and given time to
    /// flush its profile (login session) to disk before the new one opens the same profile.
    pub fn start(self: &Rc<Self>, python: &str, mock: bool) {
        let generation = self.generation.get() + 1;
        self.generation.set(generation);
        let old = self.detach_child();
        self.fail_pending("engine restarting");
        let (this, python) = (self.clone(), python.to_string());
        glib::spawn_future_local(async move {
            if let Some(child) = old {
                let _ = gtk::gio::spawn_blocking(move || reap(child, EXIT_GRACE)).await;
            }
            if this.generation.get() == generation {
                this.spawn_child(&python, mock, generation);
            }
        });
    }

    /// Take the running child, asking it to quit. Returns it so the caller can reap it.
    fn detach_child(&self) -> Option<Child> {
        if let Some(mut stdin) = self.stdin.borrow_mut().take() {
            let _ = writeln!(stdin, "{}", json!({"id": 0, "cmd": "quit"}));
            let _ = stdin.flush();
        }
        self.child.borrow_mut().take()
    }

    fn spawn_child(self: &Rc<Self>, python: &str, mock: bool, generation: u64) {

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

    /// Stop the engine, blocking until it has exited (used at app shutdown).
    pub fn stop(&self) {
        if let Some(child) = self.detach_child() {
            reap(child, EXIT_GRACE);
        }
        self.fail_pending("engine stopped");
    }

    /// Send a command and await its response.
    pub async fn request(&self, mut cmd: Value) -> Result<Value, String> {
        if (self.record.get() || self.dry_run.get()) && !read_only(&cmd) {
            self.sent.borrow_mut().push(cmd.clone());
            if self.dry_run.get() {
                eprintln!("[tour] dry-run, not sent: {cmd}");
                return Ok(json!({}));
            }
        }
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

    /// An API call with another method (POST / PUT / DELETE) and an optional JSON body.
    pub async fn api_with(&self, method: &str, path: &str, params: Value, body: Value) -> Result<Value, String> {
        let mut cmd = json!({"cmd": "api", "method": method, "path": path, "params": params});
        if !body.is_null() {
            cmd["body"] = body;
        }
        self.request(cmd).await
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.stop();
    }
}
