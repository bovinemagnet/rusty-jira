# ADR-001: GPUI Native Desktop Framework

- **Status:** Accepted
- **Date:** 2026-12-04

## Context
Rusty Jira targets a fast, keyboard-first desktop experience capable of virtualising thousands of issues at 60 FPS without Electron or WebView overhead.

## Decision
Use Zed's GPUI (`gpui-pre = "=0.3.11"`, `gpui-pre-platform = "=0.3.11"` with features `["font-kit", "x11", "wayland", "runtime_shaders"]`) paired with Longbridge's `gpui-component = "=0.9.0"` and `gpui-kit-assets = "=0.9.0"`, matching the verified Linux/cross-platform pins from `AdocFoundry`. Pin exact GPUI versions, commit `Cargo.lock`, and isolate GPUI widgets in `crates/ui` behind domain/application view models so upstream pre-1.0 churn remains localized.

## Consequences

- GPUI provides native GPU-accelerated layout and virtual scrolling. Measure frame times and memory use with representative issue lists.
- Start the Rusty Jira spike on Linux. Test native Wayland and the X11 backend, then verify the macOS and Windows builds separately. Verify the resolved desktop dependencies against Rusty Jira's declared Rust minimum before claiming support.

## AdocFoundry reference

AdocFoundry v0.17.1 uses the same GPUI, platform, component and asset versions. Its CI defines Linux, macOS and Windows builds and lists the Linux system packages. It pins Rust `1.99.1`, so Rusty Jira's declared `1.88` minimum remains a separate build check. [Dependency pins](https://github.com/bovinemagnet/AdocFoundry/blob/e1b068e200ef687fb7f5ee36c84a807d21f37f4e/Cargo.toml#L74-L105) · [Build matrix](https://github.com/bovinemagnet/AdocFoundry/blob/e1b068e200ef687fb7f5ee36c84a807d21f37f4e/.github/workflows/ci.yml#L74-L110) · [Toolchain](https://github.com/bovinemagnet/AdocFoundry/blob/e1b068e200ef687fb7f5ee36c84a807d21f37f4e/rust-toolchain.toml#L1-L7)

Use its app startup and `uniform_list` implementation as references for the first native issue list. Its earlier spike recorded manual checks on KDE Wayland and XWayland with GPUI `0.3.9` and gpui-component `0.8.0`. Run Rusty Jira's own keyboard, focus, accessibility, IME and scrolling checks on the selected stack. [App startup](https://github.com/bovinemagnet/AdocFoundry/blob/e1b068e200ef687fb7f5ee36c84a807d21f37f4e/crates/adocfoundry/src/main.rs#L62-L74) · [Virtual list](https://github.com/bovinemagnet/AdocFoundry/blob/e1b068e200ef687fb7f5ee36c84a807d21f37f4e/crates/adocfoundry/src/search_view.rs#L378-L400) · [Spike record](https://github.com/bovinemagnet/AdocFoundry/blob/e1b068e200ef687fb7f5ee36c84a807d21f37f4e/docs/qa/spike-gpui.md#L5-L9)
