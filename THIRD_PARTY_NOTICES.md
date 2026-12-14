# Third-Party Notices & Provenance

**Swivox** is distributed under the [GNU Affero General Public License v3.0](LICENSE) (`AGPL-3.0-only`). This document records the upstream projects, adapted components, reference implementations, and third-party license notices associated with this repository.

---

## 1. Upstream Base Project — CodexPlusPlus

Swivox is a derivative work originally forked from **CodexPlusPlus**:

- **Repository**: <https://github.com/BigPizzaV3/CodexPlusPlus>
- **License**: GNU Affero General Public License v3.0 (`AGPL-3.0-only`)
- **Copyright**: Copyright (C) 2026 BigPizzaV3 and contributors
- **Derivative Modifications**: Copyright (C) 2026 aurorax-neo (<https://github.com/aurorax-neo/swivox>)

Summary of major architectural and product modifications in Swivox:
- Rebranded application package, bundle identifiers (`com.swivox.app`), extension namespace (`window.swivox`), isolated state directory (`~/.swivox`, including `plugins`, `user_scripts`, and `lamplighter`), and isolated loopback ports (`58318–58321`) to **Swivox** with zero configuration overlap against upstream `Codex++`.
- Migrated the entire management application from Tauri/React to a pure Rust + **GPUI** native GPU-accelerated application (`apps/swivox-gpui` + `crates/swivox-backend`).
- Decoupled provider integrations into an independent `--stdio-rpc` (JSON-RPC 2.0) **Plugin Center** (`swivox-plugin-api` v1) supporting independent releases, smoke-test auto-rollback, official standalone plugins (**Codex**, **Antigravity**, **Gemini**), and language-agnostic third-party plugins.
- Added **Lamplighter** multi-service quota monitoring & dynamic-model 5-hour window auto-ignition, multi-account official OAuth PKCE management, system credential store synchronization, per-account API provider binding, isolated multi-instance launch, and a unified global network proxy pool with no-TUN per-process routing.

In accordance with AGPL-3.0 Section 5 and Section 13, the complete corresponding source code of Swivox is publicly available at <https://github.com/aurorax-neo/swivox>.

---

## 2. Native Desktop UI Framework — GPUI & GPUI Kit

- **GPUI (`gpui-pre`)**: <https://github.com/zed-industries/zed> — Apache License 2.0 (`Apache-2.0`)
- **GPUI Kit (`gpui-kit`)**: <https://github.com/longbridge/gpui-kit> — Apache License 2.0 (`Apache-2.0`)

---

## 3. Design & Workflow Reference — cockpit-tools

The multi-account official OAuth management, token refresh lifecycle, quota display, and global proxy workflow in Swivox reference the design of **cockpit-tools**:

- **Repository**: <https://github.com/jlcodes99/cockpit-tools>
- **Author**: jlcodes (`jlcodes99`)
- **License**: Creative Commons Attribution-NonCommercial-ShareAlike 4.0 International (`CC-BY-NC-SA-4.0`, <https://creativecommons.org/licenses/by-nc-sa/4.0/>)
- **Notice**: Swivox is provided free of charge for personal learning, research, and non-commercial use. Respect the upstream author's attribution and non-commercial terms when referencing or reusing related designs.

---

## 4. Built-in Usage Widget — DeepSeek-Balance-Whale-Widget & Codex-Whale-Public

The optional usage widget and desktop pet engine in `assets/inject/upstream/whale-widget/` are adapted from:

- **Primary Upstream**: <https://github.com/MeteorNOX/DeepSeek-Balance-Whale-Widget>
- **Codex Desktop Adaptation Reference**: <https://github.com/Yang-huai406/Codex-Whale-Public>
- **Code License**: MIT License (see [`assets/inject/upstream/whale-widget/LICENSE`](assets/inject/upstream/whale-widget/LICENSE))
- **Media & Artwork Provenance**: Character images, animations, and audio files under `assets/inject/upstream/whale-widget/assets/` are governed by [`assets/inject/upstream/whale-widget/PROVENANCE.md`](assets/inject/upstream/whale-widget/PROVENANCE.md).

---

## 5. Antigravity Multi-Account & Enhancement References — Antigravity-Manager & EasyAntigravity

Swivox's **Antigravity** provider plugin (`crates/swivox-plugin-antigravity` & `crates/swivox-core/src/antigravity/`) references the multi-account OAuth/Protobuf credential workflows, quota inspection, and device fingerprint isolation designs of:

- **Antigravity-Manager**: <https://github.com/lbjlaq/Antigravity-Manager> — Copyright (c) lbjlaq and contributors (referenced for Google/Antigravity OAuth, Cloud Code Private 3-endpoint quota inspection, `state.vscdb` UnifiedState Topic/Row Protobuf credential sync, and per-account device fingerprint isolation).
- **EasyAntigravity / AG Pulse**: <https://github.com/DSDS-CMHL/EasyAntigravity> — MIT License, Copyright (c) DSDS-CMHL and contributors (referenced for no-TUN proxy launch flags and `language_server` hot-switch workflows).

---

## 6. Multi-Provider Quota Monitor & Auto-Ignition Reference — cpa-plugin-lamplighter

Swivox's built-in **Lamplighter（点灯人）** engine (`crates/swivox-core/src/lamplighter/`) is an independent native Rust + GPUI implementation inspired by:

- **Repository**: <https://github.com/PosvdM/cpa-plugin-lamplighter>
- **License**: MIT License — Copyright (c) PosvdM and contributors
- **Scope**: Multi-provider quota polling & passive response-header hooks, 5-hour window reset auto-ignition scheduling (`07:00–22:30` window, rolling-reset detection, 7d exhaustion guard, backoff circuit breaker), weighted usage history & depletion forecasting, Bark / generic Webhook alerts, and redacted local Streamable HTTP `/mcp` server.

---

## 7. Local Speech Recognition Runtime — Sherpa-ONNX

- **Repository**: <https://github.com/k2-fsa/sherpa-onnx>
- **License**: Apache License 2.0 (`Apache-2.0`)
- **Notice**: Local speech recognition models (such as SenseVoiceSmall) are downloaded on demand by the user and remain subject to their respective model licenses.

---

## 8. Cross-Platform Transparent Process Proxy — ProxyBridge & WinDivert

Swivox's **Gemini** provider plugin (`crates/swivox-plugin-gemini`) integrates with **ProxyBridge** to route per-process client traffic without requiring a system-wide TUN virtual adapter:

- **ProxyBridge**: <https://github.com/InterceptSuite/ProxyBridge>
  - **License**: MIT License — Copyright (c) 2025 Anof-cyber/InterceptSuite
  - **Distribution**: On Windows and Linux, the official `swivox-plugin-gemini` release archive bundles unmodified `ProxyBridge` runtime binaries under `runtime/proxybridge/` alongside `LICENSE-ProxyBridge-MIT.txt`. On macOS, Swivox interoperates with the user-installed, Apple-notarized `/Applications/ProxyBridge.app` (`NETransparentProxyProvider`) via CLI.
- **WinDivert** (`WinDivert.dll` / `WinDivert64.sys`, bundled inside the Windows `swivox-plugin-gemini` archive):
  - **Upstream Repository & Source Code**: <https://github.com/basil00/Divert> (<https://reqrypt.org/windivert.html>)
  - **License**: GNU Lesser General Public License v3.0 or later (`LGPL-3.0-or-later`) — Copyright (C) 2018 basil
  - **Notice**: Distributed unmodified alongside `LICENSE-WinDivert-LGPL-3.0.txt` in `runtime/proxybridge/`; `ProxyBridgeCore.dll` links dynamically to `WinDivert.dll`, allowing users to inspect or substitute compatible builds in accordance with LGPL-3.0.

---

## 9. Trademarks & Disclaimer

OpenAI, ChatGPT, and Codex are trademarks of OpenAI, L.L.C. Google, Gemini, and Antigravity are trademarks of Google LLC. Anthropic and Claude are trademarks of Anthropic, PBC. Swivox is an independent open-source project and is not affiliated with, sponsored by, or endorsed by OpenAI, Google, or Anthropic.
