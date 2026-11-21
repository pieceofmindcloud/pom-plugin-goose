# Goose

A POM plugin (`plugin_code: goose`) that serves [Goose](https://github.com/aaif-goose/goose),
the open source agent, to the POM Chat. It downloads the pinned Goose CLI
release (checked against the SHA-256 digest GitHub publishes), wires it to the
models this node serves through a `pom` provider, runs `goose serve` on
loopback and announces it as an ACP agent (`host.services` kind `acp_agent`).
The Chat lists it beside the model picker and talks to it over the Agent
Client Protocol through the POM plugin proxy. The plugin is on demand and has
no menu entry: the Chat opens it, and **Settings > Background services**
closes it. User guide: `docs/getting-started.md`; agent notes: `AGENTS.md`.

This repository holds no Goose code. Goose's own web UI was removed upstream
(`goose web` is gone since v1.30.0); the POM Chat is the interface.

## How it works

```text
POM Chat ──WebSocket (operator session)──▶ POM node /api/ui/plugins/goose/proxy/acp
                                                 │ adds x-pom-plugin-token
                                                 ▼
                                      bridge 127.0.0.1:<port>   (src/bridge.rs)
                                                 │ checks the token, strips cookies,
                                                 │ Origin and forwarding headers,
                                                 │ adds X-Secret-Key
                                                 ▼
                                      goose serve 127.0.0.1:<port>  ──▶ node /v1 (provider "pom")
```

## Layout

| Path | What it is |
|---|---|
| `src/abi.rs` | C ABI v1 boundary (`create`, `ingest`, `query`, `free_buffer`, `shutdown`) |
| `src/lib.rs` | entry `pom_goose_plugin_v1`; `host.configure`, `host.services` (the `acp_agent`), `ui.upstream`, `rpc.status`, `rpc.retry` |
| `src/context.rs` | `host.configure`: gateway, workspace root, host API, preferences |
| `src/installer.rs` | pinned Goose version and per-platform assets with their SHA-256, download, unpack |
| `src/provider.rs` | the `pom` declarative provider file and the child environment |
| `src/supervisor.rs` | install, provider, `goose serve`, health, restart on exit, generations on reconfigure |
| `src/bridge.rs` | authenticated loopback bridge (HTTP and WebSocket) in front of `goose serve` |
| `ui/manifest.json` | `pom-plugin-ui/v1`: on demand, no menu, a `/status` route and screen, i18n, docs |
| `ui/src/screens/Status.tsx` | the status screen (state, version, workspace, Try again) |
| `release/manifest.json` | release contract: ABI, `feature_set`, preferences schema |
| `tests/contract.rs` | static contract checks of both manifests |

## Build and verify

```bash
scripts/build-ui.sh
POM_UI_REQUIRE_DIST=1 cargo test --locked
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
tests/test_ci_plan.sh
scripts/package.sh --platform linux-x86_64 --version 0.1.0
```

`scripts/package.sh` writes `dist-release/pom-plugin-goose-<platform>.<ext>`, its
metadata and `pom-plugin-<platform>.json`, the manifest a GitHub release
attaches so the POM can install it from **Plugins > Add from GitHub**.

## Updating Goose

Change `GOOSE_VERSION` and every `sha256` in `src/installer.rs` together, from
`gh release view vX.Y.Z -R aaif-goose/goose --json assets` (the `digest`
field). Pin a stable release at least two weeks old, and check that `goose
serve` still speaks ACP at `/acp` with `X-Secret-Key`.

## Release

Run the **Publish plugin release** workflow with the platforms and a
`vX.Y.Z` tag per platform. A prerelease stays on GitHub; a stable release is
also uploaded to the license server (`POM_RELEASE_TOKEN`, `POM_RELEASE_API`
secrets), the POM's fallback when GitHub refuses or rate-limits.

## Local development in a POM node

With `POM_DEV_MODE=1` and this repository mounted next to the POM (under
`/opt/pom/dev-plugins`), **Plugins** offers a rebuild that runs the
`development.rebuild` steps of `ui/manifest.json`, then `cargo build`, and
installs the result without a license.
