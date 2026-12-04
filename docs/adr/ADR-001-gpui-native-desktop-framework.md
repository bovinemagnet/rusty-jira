# ADR-001: GPUI Native Desktop Framework

- **Status:** Accepted
- **Date:** 2026-12-04

## Context
Rusty Jira targets a fast, keyboard-first desktop experience capable of virtualising thousands of issues at 60 FPS without Electron or WebView overhead.

## Decision
Use Zed's GPUI (`gpui-pre = "=0.3.11"`, `gpui-pre-platform = "=0.3.11"`) paired with Longbridge's `gpui-component = "0.9.0"` and `gpui-kit-assets = "0.9.0"`. Pin exact GPUI versions, commit `Cargo.lock`, and isolate GPUI widgets in `crates/ui` behind domain/application view models so upstream pre-1.0 churn remains localized.

## Consequences
- Native GPU-accelerated layout, virtual scrolling, and low memory footprint.
- Requires verifying platform graphics dependencies (Wayland/X11/Vulkan on Linux, Metal on macOS, DirectX on Windows) and pinning compatible `gpui-pre` / `gpui-component` revisions.
