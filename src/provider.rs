//! The `pom` provider: Goose's declarative OpenAI-compatible provider file
//! pointed at this node's gateway, and the environment of `goose serve`.
//!
//! Goose runs with `GOOSE_PATH_ROOT=<root>`, so its config, data and state
//! live under the plugin directory on every platform; the file is
//! `<root>/config/custom_providers/pom.json`. It names the key's
//! environment variable (`POM_API_KEY`), never the key: the key reaches Goose
//! only through the child's environment.
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub const PROVIDER_NAME: &str = "pom";
pub const KEY_ENV: &str = "POM_API_KEY";
/// The key of the node's `/mcp`, read by Goose into the extension's header.
pub const MCP_KEY_ENV: &str = "POM_MCP_KEY";
/// The extension that gives Goose the node's plugin tools.
pub const MCP_EXTENSION: &str = "pom";

/// One model of the node's `/v1/models`, with the context Goose compacts for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Model {
    pub id: String,
    pub context_length: Option<u64>,
}

/// Models from a `/v1/models` body (`data[].id`, `context_length`).
pub fn models_from(body: &Value) -> Vec<Model> {
    body["data"]
        .as_array()
        .map(|list| {
            list.iter()
                .filter_map(|entry| {
                    Some(Model {
                        id: entry["id"].as_str()?.to_owned(),
                        context_length: entry["context_length"].as_u64(),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The provider file's JSON.
pub fn provider_json(openai_base_url: &str, models: &[Model]) -> Value {
    let base = openai_base_url.trim_end_matches('/');
    json!({
        "name": PROVIDER_NAME,
        "engine": "openai",
        "display_name": "POM",
        "description": "The models this POM node serves",
        "api_key_env": KEY_ENV,
        "base_url": format!("{base}/chat/completions"),
        "models": models.iter().map(|model| {
            let mut entry = json!({ "name": model.id });
            if let Some(context) = model.context_length {
                entry["context_limit"] = json!(context);
            }
            entry
        }).collect::<Vec<_>>(),
        "supports_streaming": true,
    })
}

pub fn provider_path(root: &Path) -> PathBuf {
    root.join("config/custom_providers")
        .join(format!("{PROVIDER_NAME}.json"))
}

/// Goose's extra config file holding the `pom` extension, merged over its
/// own `config.yaml` (`GOOSE_ADDITIONAL_CONFIG_FILES`), so the operator's
/// settings and extensions stay as Goose wrote them.
pub fn extensions_path(root: &Path) -> PathBuf {
    root.join("config/pom-extensions.yaml")
}

/// The extensions file (JSON is YAML): the node's `/mcp` over streamable
/// HTTP. It names the key's variable, never the key.
pub fn extensions_json(mcp_url: &str) -> Value {
    json!({
        "extensions": {
            MCP_EXTENSION: {
                "enabled": true,
                "type": "streamable_http",
                "name": MCP_EXTENSION,
                "description": "The tools of this POM node's plugins: list them with pom.plugins, open one with pom.open_plugin",
                "uri": mcp_url,
                "env_keys": [MCP_KEY_ENV],
                "headers": { "Authorization": format!("Bearer ${{{MCP_KEY_ENV}}}") },
                "timeout": 300,
            }
        }
    })
}

/// Environment of the Goose child: its private root, the provider and
/// default model, the key and the server secret.
pub fn child_env(
    root: &Path,
    api_key: &str,
    model: Option<&str>,
    secret: &str,
    mcp_key: Option<&str>,
) -> Vec<(String, String)> {
    let mut env = vec![
        ("GOOSE_PATH_ROOT".into(), root.display().to_string()),
        ("GOOSE_PROVIDER".into(), PROVIDER_NAME.into()),
        (KEY_ENV.into(), api_key.into()),
        ("GOOSE_SERVER__SECRET_KEY".into(), secret.into()),
        ("GOOSE_DISABLE_KEYRING".into(), "1".into()),
    ];
    if let Some(model) = model {
        env.push(("GOOSE_MODEL".into(), model.into()));
    }
    if let Some(key) = mcp_key {
        env.push((MCP_KEY_ENV.into(), key.into()));
        env.push((
            "GOOSE_ADDITIONAL_CONFIG_FILES".into(),
            extensions_path(root).display().to_string(),
        ));
    }
    env
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_file_points_at_the_gateway_and_holds_no_key() {
        let models = models_from(&json!({"data": [
            {"id": "qwen3", "context_length": 32768},
            {"id": "bare"},
            {"nope": 1}
        ]}));
        assert_eq!(models.len(), 2);
        let file = provider_json("http://127.0.0.1:8080/v1/", &models);
        assert_eq!(
            file["base_url"],
            "http://127.0.0.1:8080/v1/chat/completions"
        );
        assert_eq!(file["engine"], "openai");
        assert_eq!(file["api_key_env"], KEY_ENV);
        assert_eq!(
            file["models"][0],
            json!({"name": "qwen3", "context_limit": 32768})
        );
        assert_eq!(file["models"][1], json!({"name": "bare"}));
        assert!(!file.to_string().contains("pom-secret-key"));
    }

    #[test]
    fn child_env_carries_the_key_only_in_the_environment() {
        let env = child_env(
            Path::new("/h"),
            "pom-secret-key",
            Some("qwen3"),
            "s3cret",
            None,
        );
        let get = |k: &str| env.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
        assert_eq!(get(KEY_ENV), Some("pom-secret-key"));
        assert_eq!(get("GOOSE_PROVIDER"), Some("pom"));
        assert_eq!(get("GOOSE_MODEL"), Some("qwen3"));
        assert_eq!(get("GOOSE_SERVER__SECRET_KEY"), Some("s3cret"));
        assert_eq!(get("GOOSE_PATH_ROOT"), Some("/h"));
        assert_eq!(
            provider_path(Path::new("/h")),
            PathBuf::from("/h/config/custom_providers/pom.json")
        );
    }

    #[test]
    fn the_mcp_extension_names_the_key_variable_not_the_key() {
        let file = extensions_json("http://127.0.0.1:8080/mcp");
        let pom = &file["extensions"][MCP_EXTENSION];
        assert_eq!(pom["type"], "streamable_http");
        assert_eq!(pom["uri"], "http://127.0.0.1:8080/mcp");
        assert_eq!(pom["env_keys"][0], MCP_KEY_ENV);
        assert_eq!(pom["headers"]["Authorization"], "Bearer ${POM_MCP_KEY}");
        let env = child_env(Path::new("/h"), "k", None, "s", Some("mcp-secret"));
        assert!(env.contains(&(MCP_KEY_ENV.into(), "mcp-secret".into())));
        assert!(env
            .iter()
            .any(|(name, value)| name == "GOOSE_ADDITIONAL_CONFIG_FILES"
                && value.ends_with("pom-extensions.yaml")));
        let without = child_env(Path::new("/h"), "k", None, "s", None);
        assert!(!without
            .iter()
            .any(|(name, _)| name == MCP_KEY_ENV || name == "GOOSE_ADDITIONAL_CONFIG_FILES"));
    }
}
