//! Goose: a POM plugin.
//!
//! `pom-plugin-host` loads this library through the C ABI in `abi.rs` and
//! sends every node request to `Plugin::query` as `{"operation": ..}`. The
//! operation families are the POM contract (`docs/subsystems/plugins-ui.md`
//! in the POM repository):
//!
//! - `host.*` - the node configures and informs this plugin;
//! - `ui.*` - the manifest and the embedded assets of the screens;
//! - `rpc.*` - the plugin's own API for its screens, with the caller's `profile`;
//! - `peer.*` - calls from this plugin on other machines (none yet).
//!
//! `query` must answer at once: the node waits 3 s and one slow call blocks
//! every other. Slow work belongs to a thread this plugin owns.

mod abi;
mod bridge;
mod context;
mod installer;
mod provider;
mod supervisor;

use context::Context;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{PoisonError, RwLock};
use supervisor::{GooseLauncher, Launcher, Supervisor};

pub const PLUGIN_CODE: &str = "goose";
const UI_MANIFEST: &str = include_str!("../ui/manifest.json");
/// Protocol of the events the POM delivers through `host.event`.
const EVENTS_PROTOCOL: &str = "pom-plugin-events/v1";
/// Where `goose serve` speaks ACP behind the bridge (the `acp_agent` path).
const ACP_PATH: &str = "/acp";

include!(concat!(env!("OUT_DIR"), "/ui_assets.rs"));

/// The symbol `pom-plugin-host` resolves from the manifest's `plugin_code`.
///
/// # Safety
///
/// Returns a pointer to a static; the host only reads it.
#[no_mangle]
pub unsafe extern "C" fn pom_goose_plugin_v1() -> *const abi::PluginApiV1 {
    &abi::API
}

pub struct Plugin {
    context: RwLock<Context>,
    supervisor: Supervisor,
}

impl Drop for Plugin {
    fn drop(&mut self) {
        self.supervisor.stop();
    }
}

impl Plugin {
    /// `config` is the host's creation JSON; it may be null.
    pub fn new(_config: &Value) -> Result<Self, String> {
        Ok(Self::with_launcher(Box::new(GooseLauncher)))
    }

    fn with_launcher(launcher: Box<dyn Launcher>) -> Self {
        Self {
            context: RwLock::new(Context::default()),
            supervisor: Supervisor::new(launcher),
        }
    }

    fn context(&self) -> Context {
        self.context
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// No node event concerns Goose; accepted so the node does not retry.
    pub fn ingest(&self, event: &Value) -> Result<(), String> {
        event["type"].as_str().ok_or("event has no type")?;
        Ok(())
    }

    pub fn query(&self, request: &Value) -> Result<Value, String> {
        match request["operation"].as_str().unwrap_or_default() {
            "host.configure" => {
                let context = Context::from_configure(request)?;
                *self.context.write().unwrap_or_else(PoisonError::into_inner) = context.clone();
                self.supervisor.configure(context);
                Ok(json!({"status": "ok"}))
            }
            "host.event" => {
                let event = request.get("event").ok_or("host.event has no event")?;
                if event["protocol"] != EVENTS_PROTOCOL {
                    return Err("unsupported events protocol".into());
                }
                Ok(json!({"status": "ok"}))
            }
            "host.services" => Ok(self.services()),
            "ui.upstream" => Ok(self.supervisor.upstream()),
            "ui.manifest" => ui_manifest(),
            "ui.asset" => {
                let path = request["path"].as_str().ok_or("asset path is missing")?;
                let (_, content_type, bytes) = ui_asset(path).ok_or("unknown asset")?;
                Ok(json!({"content_type": content_type, "base64": encode_base64(bytes)}))
            }
            "rpc.status" => Ok(self.status()),
            // The status screen's "Try again" after an error.
            "rpc.retry" => {
                self.supervisor.restart();
                Ok(json!({"status": "ok"}))
            }
            _ => Err("unknown operation".into()),
        }
    }

    /// The Goose agent for the Chat (`acp_agent`, `plugins-ui.md`).
    fn services(&self) -> Value {
        let status = self.supervisor.status();
        json!({"services": [{
            "id": "goose",
            "kind": "acp_agent",
            "name": "Goose",
            "status": status.state,
            "version": installer::GOOSE_VERSION,
            "detail": status.error,
            "acp": {"path": ACP_PATH, "protocol_version": 1},
        }]})
    }

    /// The status screen: no key, token or secret.
    fn status(&self) -> Value {
        let status = self.supervisor.status();
        json!({
            "state": status.state,
            "goose_version": installer::GOOSE_VERSION,
            "progress": status.progress,
            "error": status.error,
            "workspace_root": self.context().workspace_root,
        })
    }
}

/// `<directory of POM_PLUGIN_DB>/<plugin_code>`: fixed files of this plugin
/// (downloaded runtimes, logs, databases). Dynamic user data goes to the
/// workspace (`.goose` under `workspace_root`) - Goose itself works there.
pub fn plugin_directory() -> Result<PathBuf, String> {
    let parent = std::env::var_os("POM_PLUGIN_DB")
        .map(PathBuf::from)
        .and_then(|database| database.parent().map(Path::to_path_buf))
        .filter(|parent| !parent.as_os_str().is_empty());
    let parent = match parent {
        Some(parent) => parent,
        None => std::env::current_dir().map_err(|error| error.to_string())?,
    };
    Ok(parent.join(PLUGIN_CODE))
}

fn ui_asset(path: &str) -> Option<&'static (&'static str, &'static str, &'static [u8])> {
    UI_ASSETS.iter().find(|(name, _, _)| *name == path)
}

fn ui_manifest() -> Result<Value, String> {
    let manifest: Value = serde_json::from_str(UI_MANIFEST).map_err(|error| error.to_string())?;
    let assets = manifest["assets"]
        .as_array()
        .ok_or("manifest has no assets")?;
    for asset in assets.iter().filter_map(Value::as_str) {
        if ui_asset(asset).is_none() {
            return Err(format!("asset is not embedded: {asset}"));
        }
    }
    Ok(manifest)
}

fn encode_base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut output = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let value = (u32::from(chunk[0]) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        for index in 0..4 {
            if index <= chunk.len() {
                output.push(TABLE[((value >> (18 - 6 * index)) & 63) as usize] as char);
            } else {
                output.push('=');
            }
        }
    }
    output
}

/// A Unix-style absolute path made absolute on this platform too: Windows
/// needs a drive before the root.
#[cfg(test)]
pub(crate) fn test_abs(path: &str) -> String {
    if cfg!(windows) {
        format!("C:{path}")
    } else {
        path.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use provider::Model;

    /// A launcher that never installs anything: the tests only read what the
    /// plugin reports.
    struct NoGoose;
    impl Launcher for NoGoose {
        fn binary(&self, _: &dyn Fn(u8)) -> Result<PathBuf, String> {
            Err("no goose in tests".into())
        }
        fn root(&self) -> Result<PathBuf, String> {
            Ok(std::env::temp_dir())
        }
        fn models(&self, _: &Context) -> Vec<Model> {
            Vec::new()
        }
        fn healthy(&self, _: u16) -> bool {
            false
        }
    }

    fn plugin() -> Plugin {
        Plugin::with_launcher(Box::new(NoGoose))
    }

    #[test]
    fn entry_point_is_named_after_the_plugin_code() {
        let api = unsafe { &*pom_goose_plugin_v1() };
        assert_eq!(api.abi_version, abi::ABI_VERSION);
    }

    #[test]
    fn base64_uses_standard_padding() {
        assert_eq!(encode_base64(b"f"), "Zg==");
        assert_eq!(encode_base64(b"fo"), "Zm8=");
        assert_eq!(encode_base64(b"foo"), "Zm9v");
    }

    #[test]
    fn manifest_resolves_every_embedded_asset() {
        if ui_asset("ui/screens.js").is_some() {
            assert!(ui_manifest().is_ok());
        } else {
            assert!(ui_manifest().is_err());
        }
    }

    #[test]
    fn services_announce_the_goose_acp_agent() {
        let services = plugin()
            .query(&json!({"operation": "host.services"}))
            .unwrap();
        let agent = &services["services"][0];
        assert_eq!(agent["kind"], "acp_agent");
        assert_eq!(agent["acp"], json!({"path": "/acp", "protocol_version": 1}));
        assert_eq!(agent["status"], "waiting");
        assert_eq!(agent["version"], installer::GOOSE_VERSION);
    }

    #[test]
    fn configure_then_status_never_exposes_secrets() {
        let plugin = plugin();
        plugin
            .query(&json!({
                "operation": "host.configure",
                "gateway": {"openai_base_url": "http://127.0.0.1:8080/v1", "api_key": "sk-secret"},
                "workspace_root": test_abs("/data/workspace")
            }))
            .unwrap();
        for op in ["rpc.status", "host.services", "ui.upstream"] {
            let reply = plugin.query(&json!({"operation": op})).unwrap();
            assert!(!reply.to_string().contains("sk-secret"), "{op}: {reply}");
        }
        let status = plugin.query(&json!({"operation": "rpc.status"})).unwrap();
        assert_eq!(status["workspace_root"], test_abs("/data/workspace"));
    }

    #[test]
    fn upstream_waits_until_goose_is_up() {
        let reply = plugin()
            .query(&json!({"operation": "ui.upstream"}))
            .unwrap();
        assert_eq!(reply["status"], "starting");
    }

    #[test]
    fn ingest_requires_a_typed_event() {
        let plugin = plugin();
        assert!(plugin.ingest(&json!({"type": "begin"})).is_ok());
        assert!(plugin.ingest(&json!({})).is_err());
    }

    #[test]
    fn unknown_operations_fail() {
        assert!(plugin().query(&json!({"operation": "nope"})).is_err());
    }
}
