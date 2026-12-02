//! Runs `goose serve` for the POM Chat and keeps it running.
//!
//! On `host.configure` (and again whenever the gateway, key or workspace
//! change) the supervisor starts a new generation on its own thread: install
//! the pinned Goose if needed, write the `pom` provider from the node's
//! `/v1/models`, start `goose serve` on a free loopback port with a fresh
//! secret, put the bridge in front of it and report `ready`. If the child
//! exits it reports `error` and starts it again after a short pause. `query`
//! never waits for any of this: it only reads the status.
use crate::bridge::{self, Bridge};
use crate::context::Context;
use crate::installer;
use crate::provider::{self, Model};
use serde_json::{json, Value};
use std::{
    fs,
    net::TcpListener,
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, PoisonError,
    },
    thread,
    time::{Duration, Instant},
};

/// What `goose serve` needs from the outside world; the real one downloads
/// Goose and talks to the node, the tests swap it for a fake.
pub trait Launcher: Send + Sync {
    /// The Goose binary, installed if needed (progress 0-100).
    fn binary(&self, progress: &dyn Fn(u8)) -> Result<PathBuf, String>;
    /// Goose's private root (`GOOSE_PATH_ROOT`).
    fn root(&self) -> Result<PathBuf, String>;
    /// The node's models (`/v1/models`).
    fn models(&self, context: &Context) -> Vec<Model>;
    /// `goose serve` answers on `port`.
    fn healthy(&self, port: u16) -> bool;
}

#[derive(Debug, Clone, PartialEq)]
pub struct Status {
    pub state: &'static str,
    pub progress: Option<u8>,
    pub error: Option<String>,
}

struct Running {
    child: Child,
    _bridge: Bridge,
}

struct Inner {
    launcher: Box<dyn Launcher>,
    status: Mutex<Status>,
    context: Mutex<Option<Context>>,
    generation: AtomicU64,
    running: Mutex<Option<Running>>,
    upstream: Mutex<Option<(u16, String)>>,
    restart_pause: Duration,
}

#[derive(Clone)]
pub struct Supervisor {
    inner: Arc<Inner>,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Supervisor {
    pub fn new(launcher: Box<dyn Launcher>) -> Self {
        Self::with_pause(launcher, Duration::from_secs(3))
    }

    fn with_pause(launcher: Box<dyn Launcher>, restart_pause: Duration) -> Self {
        Self {
            inner: Arc::new(Inner {
                launcher,
                status: Mutex::new(Status {
                    state: "waiting",
                    progress: None,
                    error: None,
                }),
                context: Mutex::new(None),
                generation: AtomicU64::new(0),
                running: Mutex::new(None),
                upstream: Mutex::new(None),
                restart_pause,
            }),
        }
    }

    pub fn status(&self) -> Status {
        lock(&self.inner.status).clone()
    }

    /// `ui.upstream`: the bridge's port and token once `goose serve` is up.
    pub fn upstream(&self) -> Value {
        match &*lock(&self.inner.upstream) {
            Some((port, token)) => json!({"status": "ready", "port": port, "token": token}),
            None if self.status().state == "error" => {
                json!({"status": "error", "error": self.status().error})
            }
            None => json!({"status": "starting"}),
        }
    }

    /// Keeps the node's context; a change that matters to Goose (gateway,
    /// key, workspace) starts a new generation.
    pub fn configure(&self, context: Context) {
        {
            let mut current = lock(&self.inner.context);
            let same = current.as_ref().is_some_and(|old| {
                old.gateway == context.gateway
                    && old.mcp == context.mcp
                    && old.workspace_root == context.workspace_root
            });
            *current = Some(context);
            if same && self.status().state != "error" {
                return;
            }
        }
        self.restart();
    }

    /// Stops the running generation and starts another (also `rpc.retry`).
    pub fn restart(&self) {
        let generation = self.inner.generation.fetch_add(1, Ordering::SeqCst) + 1;
        self.stop_child();
        let inner = Arc::clone(&self.inner);
        thread::spawn(move || run(&inner, generation));
    }

    pub fn stop(&self) {
        self.inner.generation.fetch_add(1, Ordering::SeqCst);
        self.stop_child();
    }

    fn stop_child(&self) {
        *lock(&self.inner.upstream) = None;
        if let Some(running) = lock(&self.inner.running).take() {
            // `end` waits up to 3 s for the child: never on the caller's
            // thread, which may be the host's `query`.
            thread::spawn(move || end(running.child));
        }
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        if let Some(running) = self.running.get_mut().ok().and_then(Option::take) {
            end(running.child);
        }
    }
}

fn set(
    inner: &Inner,
    generation: u64,
    state: &'static str,
    progress: Option<u8>,
    error: Option<String>,
) {
    if inner.generation.load(Ordering::SeqCst) == generation {
        *lock(&inner.status) = Status {
            state,
            progress,
            error,
        };
    }
}

fn current(inner: &Inner, generation: u64) -> bool {
    inner.generation.load(Ordering::SeqCst) == generation
}

/// One generation: start, watch, restart after an exit, until superseded.
fn run(inner: &Arc<Inner>, generation: u64) {
    while current(inner, generation) {
        match start(inner, generation) {
            Ok(()) => {
                // Watch the child until it exits or the generation ends.
                loop {
                    thread::sleep(Duration::from_millis(200));
                    if !current(inner, generation) {
                        return;
                    }
                    let exited = lock(&inner.running)
                        .as_mut()
                        .map(|running| matches!(running.child.try_wait(), Ok(Some(_))))
                        .unwrap_or(true);
                    if exited {
                        *lock(&inner.upstream) = None;
                        if let Some(running) = lock(&inner.running).take() {
                            end(running.child);
                        }
                        set(
                            inner,
                            generation,
                            "error",
                            None,
                            Some("goose serve exited; restarting".into()),
                        );
                        break;
                    }
                }
            }
            Err(error) => set(inner, generation, "error", None, Some(error)),
        }
        thread::sleep(inner.restart_pause);
    }
}

fn start(inner: &Arc<Inner>, generation: u64) -> Result<(), String> {
    let context = lock(&inner.context).clone();
    let Some(context) = context.filter(|context| context.gateway.is_some()) else {
        set(inner, generation, "waiting", None, None);
        return Err("the POM has not handed over its model gateway yet".into());
    };
    let gateway = context.gateway.clone().unwrap_or_default();
    set(inner, generation, "installing", Some(0), None);
    let progress = |percent: u8| set(inner, generation, "installing", Some(percent), None);
    let binary = inner.launcher.binary(&progress)?;
    if !current(inner, generation) {
        return Ok(());
    }
    set(inner, generation, "starting", None, None);
    let root = inner.launcher.root()?;
    fs::create_dir_all(&root).map_err(|e| e.to_string())?;
    let models = inner.launcher.models(&context);
    let file = provider::provider_path(&root);
    fs::create_dir_all(file.parent().unwrap_or(&root)).map_err(|e| e.to_string())?;
    let text =
        serde_json::to_string_pretty(&provider::provider_json(&gateway.openai_base_url, &models))
            .map_err(|e| e.to_string())?;
    fs::write(&file, text).map_err(|e| e.to_string())?;
    // The node's plugin tools, when the node handed this plugin an MCP key.
    let extensions = provider::extensions_path(&root);
    match &context.mcp {
        Some(mcp) => {
            let text = serde_json::to_string_pretty(&provider::extensions_json(&mcp.url))
                .map_err(|e| e.to_string())?;
            fs::write(&extensions, text).map_err(|e| e.to_string())?;
        }
        None => {
            let _ = fs::remove_file(&extensions);
        }
    }

    let port = free_port()?;
    let secret = format!("pom-{}", bridge::random_token().map_err(|e| e.to_string())?);
    let workspace = context
        .workspace_root
        .clone()
        .unwrap_or_else(|| root.join("workspace"));
    fs::create_dir_all(&workspace).map_err(|e| e.to_string())?;
    let mut command = Command::new(&binary);
    command
        .args(["serve", "--host", "127.0.0.1", "--port", &port.to_string()])
        .current_dir(&workspace)
        .env_clear()
        // TMPDIR survives the clear: under the POM sandbox `/tmp` is out of
        // reach and the host points TMPDIR at the plugin's own folder.
        .envs(std::env::var_os("TMPDIR").map(|dir| ("TMPDIR", dir)))
        .envs(provider::child_env(
            &root,
            &gateway.api_key,
            models.first().map(|model| model.id.as_str()),
            &secret,
            context.mcp.as_ref().map(|mcp| mcp.api_key.as_str()),
        ))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log_file(&root));
    // HOME too: under the POM sandbox the host points it at the plugin's
    // own folder, and without it git, npm and cargo in Goose's shell have no
    // config nor cache.
    for name in [
        "PATH",
        "HOME",
        "USERPROFILE",
        "LANG",
        "LC_ALL",
        "SYSTEMROOT",
        "TEMP",
        "TMP",
        "TMPDIR",
    ] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    own_process_group(&mut command);
    let child = command
        .spawn()
        .map_err(|e| format!("cannot start goose: {e}"))?;
    let bridge = bridge::start(port, secret).map_err(|e| e.to_string())?;
    let token = bridge.token.clone();
    let bridge_port = bridge.port;
    {
        // A newer generation may have started while this one spawned: then
        // this child is not the one to keep.
        let mut running = lock(&inner.running);
        if !current(inner, generation) {
            drop(running);
            end(child);
            return Ok(());
        }
        *running = Some(Running {
            child,
            _bridge: bridge,
        });
    }

    let deadline = Instant::now() + Duration::from_secs(60);
    while !inner.launcher.healthy(port) {
        if !current(inner, generation) {
            return Ok(());
        }
        let exited = lock(&inner.running)
            .as_mut()
            .is_some_and(|running| matches!(running.child.try_wait(), Ok(Some(_))));
        if exited || Instant::now() > deadline {
            if let Some(running) = lock(&inner.running).take() {
                end(running.child);
            }
            return Err("goose serve did not come up (see goose.log)".into());
        }
        thread::sleep(Duration::from_millis(250));
    }
    *lock(&inner.upstream) = Some((bridge_port, token));
    set(inner, generation, "ready", None, None);
    Ok(())
}

fn log_file(root: &std::path::Path) -> Stdio {
    fs::File::create(root.join("goose.log"))
        .map(Stdio::from)
        .unwrap_or_else(|_| Stdio::null())
}

fn free_port() -> Result<u16, String> {
    TcpListener::bind(("127.0.0.1", 0))
        .and_then(|listener| listener.local_addr())
        .map(|address| address.port())
        .map_err(|_| "no free loopback port".into())
}

fn own_process_group(command: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
        #[cfg(target_os = "linux")]
        unsafe {
            command.pre_exec(|| {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    #[cfg(not(unix))]
    let _ = command;
}

/// SIGTERM to the group, SIGKILL after a grace time (Windows: `taskkill /T`).
fn end(mut child: Child) {
    #[cfg(unix)]
    unsafe {
        libc::killpg(child.id() as i32, libc::SIGTERM);
        let mut reaped = false;
        for _ in 0..30 {
            if matches!(child.try_wait(), Ok(Some(_))) {
                reaped = true;
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
        // Once reaped, the group id may already belong to someone else.
        if !reaped {
            libc::killpg(child.id() as i32, libc::SIGKILL);
        }
    }
    #[cfg(windows)]
    {
        let _ = Command::new("taskkill")
            .args(["/F", "/T", "/PID", &child.id().to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// The real launcher: the pinned Goose under the plugin directory, the
/// node's `/v1/models`, Goose's `/status` route.
pub struct GooseLauncher;

impl Launcher for GooseLauncher {
    fn binary(&self, progress: &dyn Fn(u8)) -> Result<PathBuf, String> {
        installer::install(&crate::plugin_directory()?.join("goose"), progress)
    }

    fn root(&self) -> Result<PathBuf, String> {
        Ok(crate::plugin_directory()?.join("home"))
    }

    fn models(&self, context: &Context) -> Vec<Model> {
        let Some(gateway) = &context.gateway else {
            return Vec::new();
        };
        let url = format!("{}/models", gateway.openai_base_url.trim_end_matches('/'));
        ureq::get(&url)
            .set("authorization", &format!("Bearer {}", gateway.api_key))
            .timeout(Duration::from_secs(5))
            .call()
            .ok()
            .and_then(|response| response.into_json::<Value>().ok())
            .map(|body| provider::models_from(&body))
            .unwrap_or_default()
    }

    fn healthy(&self, port: u16) -> bool {
        ureq::get(&format!("http://127.0.0.1:{port}/status"))
            .timeout(Duration::from_secs(1))
            .call()
            .is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::Gateway;
    use std::sync::atomic::AtomicUsize;

    /// A launcher whose "Goose" is a shell script: `sleep` keeps it alive,
    /// `exit` makes it die at once.
    struct Fake {
        dir: PathBuf,
        script: String,
        starts: Arc<AtomicUsize>,
    }

    impl Launcher for Fake {
        fn binary(&self, progress: &dyn Fn(u8)) -> Result<PathBuf, String> {
            progress(50);
            thread::sleep(Duration::from_millis(100));
            let path = self.dir.join("goose");
            fs::write(&path, format!("#!/bin/sh\n{}\n", self.script)).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            }
            self.starts.fetch_add(1, Ordering::SeqCst);
            Ok(path)
        }
        fn root(&self) -> Result<PathBuf, String> {
            Ok(self.dir.join("home"))
        }
        fn models(&self, _: &Context) -> Vec<Model> {
            vec![Model {
                id: "qwen3".into(),
                context_length: Some(4096),
            }]
        }
        fn healthy(&self, _: u16) -> bool {
            true
        }
    }

    fn fake(name: &str, script: &str) -> (Supervisor, Arc<AtomicUsize>, PathBuf) {
        let dir = std::env::temp_dir().join(format!("goose-sup-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let starts = Arc::new(AtomicUsize::new(0));
        let launcher = Fake {
            dir: dir.clone(),
            script: script.into(),
            starts: Arc::clone(&starts),
        };
        (
            Supervisor::with_pause(Box::new(launcher), Duration::from_millis(100)),
            starts,
            dir,
        )
    }

    fn context(key: &str, dir: &std::path::Path) -> Context {
        Context {
            gateway: Some(Gateway {
                openai_base_url: "http://127.0.0.1:8080/v1".into(),
                api_key: key.into(),
            }),
            workspace_root: Some(dir.join("ws")),
            ..Context::default()
        }
    }

    fn wait_for(sup: &Supervisor, state: &str) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while sup.status().state != state {
            assert!(
                Instant::now() < deadline,
                "never reached {state}: {:?}",
                sup.status()
            );
            thread::sleep(Duration::from_millis(20));
        }
    }

    // The fake Goose is a shell script, which Windows cannot run.
    #[cfg(unix)]
    #[test]
    fn services_report_installing_then_ready() {
        let (sup, _, dir) = fake("ready", "sleep 30");
        assert_eq!(sup.status().state, "waiting");
        assert_eq!(sup.upstream()["status"], "starting");
        let begun = Instant::now();
        sup.configure(context("k1", &dir));
        assert!(
            begun.elapsed() < Duration::from_millis(500),
            "configure must not block"
        );
        wait_for(&sup, "installing");
        wait_for(&sup, "ready");
        assert_eq!(sup.upstream()["status"], "ready");
        let provider = fs::read_to_string(provider::provider_path(&dir.join("home"))).unwrap();
        assert!(provider.contains("qwen3") && !provider.contains("k1"));
        sup.stop();
    }

    #[test]
    fn query_returns_within_3s_during_install() {
        let (sup, _, dir) = fake("quick", "sleep 30");
        sup.configure(context("k", &dir));
        let begun = Instant::now();
        let _ = sup.status();
        let _ = sup.upstream();
        assert!(begun.elapsed() < Duration::from_millis(50));
        sup.stop();
    }

    // The fake Goose is a shell script, which Windows cannot run.
    #[cfg(unix)]
    #[test]
    fn supervisor_restarts_after_child_exit() {
        let (sup, starts, dir) = fake("exit", "exit 1");
        sup.configure(context("k", &dir));
        let deadline = Instant::now() + Duration::from_secs(10);
        while starts.load(Ordering::SeqCst) < 3 {
            assert!(
                Instant::now() < deadline,
                "restarted {} times",
                starts.load(Ordering::SeqCst)
            );
            thread::sleep(Duration::from_millis(20));
        }
        sup.stop();
    }

    // The fake Goose is a shell script, which Windows cannot run.
    #[cfg(unix)]
    #[test]
    fn reconfigure_rewrites_provider_and_restarts() {
        let (sup, starts, dir) = fake("reconf", "sleep 30");
        sup.configure(context("k1", &dir));
        wait_for(&sup, "ready");
        let first = sup.upstream()["port"].clone();
        // The same context changes nothing.
        sup.configure(context("k1", &dir));
        thread::sleep(Duration::from_millis(300));
        assert_eq!(starts.load(Ordering::SeqCst), 1);
        // A rotated key starts a new generation.
        sup.configure(context("k2", &dir));
        let deadline = Instant::now() + Duration::from_secs(10);
        while starts.load(Ordering::SeqCst) < 2 || sup.status().state != "ready" {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(20));
        }
        assert_ne!(sup.upstream()["port"], first);
        sup.stop();
    }

    // The fake Goose is a shell script, which Windows cannot run.
    #[cfg(unix)]
    #[test]
    fn restart_never_blocks_on_a_goose_that_ignores_sigterm() {
        let (sup, _, dir) = fake("stubborn", "trap '' TERM\nsleep 30");
        sup.configure(context("k1", &dir));
        wait_for(&sup, "ready");
        let begun = Instant::now();
        sup.configure(context("k2", &dir));
        assert!(
            begun.elapsed() < Duration::from_millis(500),
            "configure blocked for {:?}",
            begun.elapsed()
        );
        sup.stop();
    }
}
