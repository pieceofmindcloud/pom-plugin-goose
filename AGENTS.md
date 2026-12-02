# Project agent memory

- POM plugin `goose` (`pom-plugin-goose`): serves Goose to the POM Chat as an ACP agent. Design: POM repository `docs/superpowers/specs/2026-11-21-goose-acp-chat-design.md`; contract: `docs/subsystems/plugins-ui.md` (`acp_agent`, on-demand plugins).
- `query` must answer at once (3 s shared IPC timeout): `src/supervisor.rs` does the download, provider and process work on its own thread per generation; `query` only reads its status.
- Goose 1.57.0 facts the code relies on (re-check when bumping): ACP at `/acp` over HTTP and WebSocket; auth `X-Secret-Key` (or `?token=`) equal to `GOOSE_SERVER__SECRET_KEY`; a WebSocket `Origin` must be loopback, so the bridge strips it; `GOOSE_PATH_ROOT=<root>` puts config/data/state under `<root>` and the declarative provider file at `<root>/config/custom_providers/pom.json` (`engine: "openai"`, `api_key_env`, `base_url` ending `/chat/completions`, `models[{name, context_limit}]`); `GOOSE_PROVIDER`/`GOOSE_MODEL` pick the default; `GET /status` is the health route; `session/new` exposes the model as a `configOptions` entry of category `model`; `loadSession` and `session/list` are supported.
- Secrets: the node key reaches Goose only in the child env (`POM_API_KEY`), the server secret is random per start and only the bridge adds it; nothing secret in `rpc.*`, `host.services`, `ui.upstream` beyond the bridge token the node requires.
- Plugin tools: the node hands this plugin its own `/mcp` key in `host.configure` `mcp` (`MCP_AGENT_PLUGIN_CODES` in the POM node). `src/provider.rs` writes `<root>/config/pom-extensions.yaml` (a `streamable_http` extension `pom`, header `Bearer ${POM_MCP_KEY}`) and passes it in `GOOSE_ADDITIONAL_CONFIG_FILES`, merged over Goose's own `config.yaml`; the key travels only in the child env.
- Children: `Stdio::null()` stdin/stdout, `goose.log` for stderr, own process group with `PR_SET_PDEATHSIG` on Linux; `end` kills the group.
- The node keeps a plugin that serves an ACP agent off the demonstration user surface; the plugin itself does not see who is calling (the node strips credentials).
- Verify with `scripts/build-ui.sh && POM_UI_REQUIRE_DIST=1 cargo test --locked && cargo fmt --check && cargo clippy --locked --all-targets -- -D warnings && tests/test_ci_plan.sh`.

## Maintaining this file

Keep this file for knowledge useful to almost every future agent session in this project. Do not repeat what the codebase already shows; point to the authoritative file or command instead. Prefer rewriting or pruning existing entries over appending new ones. When updating this file, preserve this bar for all agents and keep entries concise.
