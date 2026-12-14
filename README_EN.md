<p align="center">
  <img src="docs/images/readme-preview/hero-en.svg" alt="Swivox — Modular Native Rust + GPUI AI Client & Quota Hub" width="100%">
</p>

<p align="center">
  <a href="README.md">中文</a> | English
</p>

<p align="center">
  <a href="https://github.com/aurorax-neo/swivox/releases"><img alt="Release" src="https://img.shields.io/github/v/release/aurorax-neo/swivox?style=flat-square&amp;color=6366f1&amp;label=release"></a>
  <a href="https://github.com/aurorax-neo/swivox/stargazers"><img alt="Stars" src="https://img.shields.io/github/stars/aurorax-neo/swivox?style=flat-square&amp;color=e8b86d"></a>
  <a href="LICENSE"><img alt="License" src="https://img.shields.io/badge/license-AGPL--3.0-838da8?style=flat-square"></a>
  <img alt="Plugin API" src="https://img.shields.io/badge/plugin%20api-v1%20stdio--rpc-10b981?style=flat-square">
  <img alt="Stack" src="https://img.shields.io/badge/built%20with-Rust%20%2B%20GPUI-4cc9f0?style=flat-square">
</p>

**Swivox** is a GPU-accelerated native AI client control center built end-to-end with **Rust + GPUI** (~50 MB resident memory, zero WebView overhead). Starting in `v0.3.0`, Swivox runs as a clean, lightweight host shell providing the **Plugin Center**, **Lamplighter** multi-service quota monitoring & 5-hour window reset auto-ignition, a unified **Network Proxy Pool**, and an **AI Agent Cache Cleaner**—while provider integrations (**Codex**, **Antigravity**, **Gemini**, and community third-party plugins) install, update, and roll back independently on demand without modifying official client installation files. All Swivox state (`~/.swivox`) and loopback ports (`58318–58321`) are cleanly isolated.

---

## Core Highlights

| Area | Capabilities |
| --- | --- |
| **Modular Plugin Center** | Independent SemVer lifecycle for the host and every provider plugin; install, enable/disable, check updates, and roll back to previous versions in one click with automatic pre-upgrade backup and `--stdio-rpc` smoke-ping verification |
| **Lamplighter (Quota & Auto-Ignition)** | Dynamically aggregates live 5h / 7d quotas across all enabled plugins and external providers; **5-hour window reset auto-ignition** with dynamic low-latency model discovery, active hours, 7d exhaustion guard, backoff circuit breaker, weighted depletion forecasting, Bark / Webhook alerts, and an opt-in redacted `127.0.0.1:58318/mcp` server |
| **Global Proxy Pool & No-TUN Routing** | Unified proxy node pool with concurrent latency testing; isolated proxy slots for the host, each client target, OAuth flows, and background quota/ignition polling, plus per-account proxy overrides and no-TUN per-process transparent routing |
| **Open Plugin API v1 (`--stdio-rpc`)** | Language-agnostic newline-delimited JSON-RPC 2.0 over `stdin`/`stdout`; third-party plugins automatically inherit native GPUI workspace views, proxy slots, cache cleaning, and Lamplighter monitoring |

---

## Official Provider Plugins & Standalone Docs

Each official provider plugin is versioned and installed independently from the **Plugin Center**:

| Plugin | ID | Capabilities Summary | Documentation |
| --- | --- | --- | --- |
| **Codex** | `codex` | Multi-account OAuth & live quota, per-account API binding, 25+ API / Failover / Model Aggregation presets & protocol conversion proxy, per-model context windows (`deepseek-v4-pro[1M]`), isolated multi-instance launch, sessions / MCP / Skills management, client enhancements & `window.swivox` user scripts, 5h auto-ignition | **[Codex Plugin Docs →](docs/plugins/codex.md)** |
| **Antigravity** | `antigravity` | Personal & Workspace dual-channel OAuth accounts, 3-endpoint 5h / 7d grouped quota & tier detection, seamless Desktop hot-switch & IDE switch, per-account Machine ID isolation & baseline restore, no-TUN isolated proxy launch, 5h grouped auto-ignition | **[Antigravity Plugin Docs →](docs/plugins/antigravity.md)** |
| **Gemini** | `gemini` | Native Gemini client & built-in Code Mode multi-account OAuth, independent 5h / 7d quota & AI Credits monitoring, direct encrypted credential hot-switching & `~/.gemini/` sync, ProxyBridge no-TUN per-process transparent proxy with DNS anti-pollution, bundled official MCP presets & Skills manager | **[Gemini Plugin Docs →](docs/plugins/gemini.md)** |

---

## Open Plugin Ecosystem — Third-Party Plugins Welcome

We warmly welcome community developers to build and share third-party provider plugins for Swivox!

- **Write in Any Language**: Any executable or script that speaks newline-delimited JSON-RPC 2.0 over `stdin`/`stdout` (Rust, Go, Node.js / TypeScript, Python, etc.) works out of the box.
- **Zero Frontend Boilerplate**: Declare your capabilities in `plugin.json` (`"uiMode": "standard"`) and Swivox automatically renders native GPUI account cards, quota progress bars, custom interactive wizard cards, MCP / Skills editors, and Lamplighter integration.
- **Flexible Distribution**: Test locally from an unpacked directory or `.zip`, distribute via HTTPS `.zip` URLs with SHA-256 verification, or host your own `index.json` plugin feed for in-app discovery, updates, and compatibility fallback.

👉 **Read the full specification, 50-line runnable starter, and custom repository guide: [Third-Party Plugin Development Guide (Plugin API v1)](docs/plugins/plugin-development.md)**. Feel free to share your plugins or feedback via [GitHub Issues](https://github.com/aurorax-neo/swivox/issues)!

---

## Quick Start

1. Download and launch the latest **Swivox** release from [GitHub Releases](https://github.com/aurorax-neo/swivox/releases).
2. Open **Plugin Center** (top-left navigation) to install **Codex**, **Antigravity**, **Gemini**, or import a third-party plugin / custom plugin feed. *(Upgrading from `v0.2.5` or earlier preserves 100% of your existing local accounts, proxy pool, relay profiles, and Lamplighter history automatically.)*
3. Add or import accounts, assign proxy nodes if needed, and launch or switch your client in one click.

---

## Data Locations & Isolation

- **Swivox state root**: `~/.swivox/` (overridable via `SWIVOX_STATE_DIR`; stores `settings.json`, `network-proxies.json`, `ui-preferences.json`, `swivox.log`)
- **Plugins & isolated plugin data**: `~/.swivox/plugins/installed/<id>/`, `~/.swivox/plugins/rollback/<id>/`, `~/.swivox/plugins/data/<id>/`, `~/.swivox/plugins/registry.json`
- **Lamplighter state & history**: `~/.swivox/lamplighter/` (`config.json`, `clients/<id>/state.json`, `clients/<id>/history/YYYY-MM-DD.jsonl`)
- **Default loopback ports**: Lamplighter MCP `58318` (opt-in), Manager guard `58319`, Launcher guard `58320`, Protocol proxy `58321` (overridable via `SWIVOX_PROTOCOL_PROXY_PORT`)

---

## Development

```bash
# Verify decoupled host & plugin versions and run packaging tests
node scripts/plugin-version.mjs list
node scripts/plugin-version.mjs verify
node --test scripts/tests/plugin-tooling.test.mjs

# Run workspace lints and test suites
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked

# Build release host & standalone official plugin binaries
cargo build --release --locked \
  -p swivox-gpui --bin swivox \
  -p swivox-plugin-codex \
  -p swivox-plugin-antigravity \
  -p swivox-plugin-gemini

# Package standalone plugin archives into dist/plugins/
node scripts/package-plugins.mjs --plugin all --bin-dir target/release
```

If you edit shards under `assets/inject/renderer-inject/`, run `node scripts/assemble-renderer-inject.mjs` to reassemble `assets/inject/renderer-inject.js`.

---

## Credits & License

- **[BigPizzaV3/CodexPlusPlus](https://github.com/BigPizzaV3/CodexPlusPlus)** (`AGPL-3.0-only`), **[longbridge/gpui-kit](https://github.com/longbridge/gpui-kit)** & **[zed-industries/zed](https://github.com/zed-industries/zed)** (`Apache-2.0`), **[jlcodes99/cockpit-tools](https://github.com/jlcodes99/cockpit-tools)** (`CC-BY-NC-SA-4.0`), **[lbjlaq/Antigravity-Manager](https://github.com/lbjlaq/Antigravity-Manager)** & **[DSDS-CMHL/EasyAntigravity](https://github.com/DSDS-CMHL/EasyAntigravity)** (`MIT`), **[InterceptSuite/ProxyBridge](https://github.com/InterceptSuite/ProxyBridge)** (`MIT`), **[PosvdM/cpa-plugin-lamplighter](https://github.com/PosvdM/cpa-plugin-lamplighter)** (`MIT`), and **[MeteorNOX/DeepSeek-Balance-Whale-Widget](https://github.com/MeteorNOX/DeepSeek-Balance-Whale-Widget)** (`MIT`).
- **License**: [GNU Affero General Public License v3.0](LICENSE) (`AGPL-3.0-only`). See [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) for complete third-party notices.
- **Disclaimer**: OpenAI, ChatGPT, Codex, Google, Gemini, and Antigravity are trademarks of their respective owners. Swivox is an independent open-source project and is not affiliated with or endorsed by them.

---

<p align="center">
  <img src="docs/images/swivox.png" alt="Swivox" width="52"><br>
  <strong>Swivox</strong><br>
  <sub><a href="https://github.com/aurorax-neo/swivox">github.com/aurorax-neo/swivox</a> · <a href="LICENSE">AGPL-3.0-only</a> · <a href="THIRD_PARTY_NOTICES.md">Third-Party Notices</a></sub>
</p>
