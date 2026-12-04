//! Rusty Jira Desktop composition root (PRD Section 10 & ADR-001/ADR-006).

use gpui::{AppContext, Bounds, WindowBounds, WindowOptions, px, size};
use gpui_component::{Root, Theme, ThemeMode};
use gpui_kit_assets::Assets;
use rusty_jira_application::WorkspaceService;
use rusty_jira_credentials::{CredentialStore, OsKeyringStore};
use rusty_jira_storage::SqliteStorage;
use rusty_jira_ui::{WorkspaceView, register_keybindings};
use std::path::PathBuf;
use std::sync::Arc;
use tracing::{error, info};

fn default_db_path() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("rusty-jira")
        .join("cache.db")
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info,gpui=warn")),
        )
        .init();

    // Multi-threaded Tokio runtime for network & background sync (ADR-006)
    let tokio_rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("rusty-jira-worker")
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            error!(error = %e, "failed to create Tokio runtime");
            std::process::exit(1);
        }
    };
    let tokio_handle = tokio_rt.handle().clone();

    let db_path = default_db_path();
    info!(path = %db_path.display(), "opening SQLite FTS5 cache database");
    let storage = match SqliteStorage::open_file(&db_path) {
        Ok(s) => s,
        Err(e) => {
            error!(error = %e, "failed to initialize SQLite storage");
            std::process::exit(1);
        }
    };

    let credentials: Arc<dyn CredentialStore> = Arc::new(OsKeyringStore::new());

    let service = match tokio_rt.block_on(WorkspaceService::bootstrap(storage, credentials)) {
        Ok(svc) => Arc::new(svc),
        Err(e) => {
            error!(error = %e, "failed to bootstrap WorkspaceService");
            std::process::exit(1);
        }
    };

    let app = gpui_platform::application().with_assets(Assets);
    app.run(move |cx| {
        gpui_component::init(cx);
        register_keybindings(cx);
        Theme::change(ThemeMode::Dark, None, cx);

        let window_bounds = Bounds::centered(None, size(px(1440.0), px(900.0)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(window_bounds)),
            ..Default::default()
        };

        let svc = service.clone();
        let handle = tokio_handle.clone();
        if let Err(e) = cx.open_window(options, move |window, cx| {
            let workspace = cx.new(|cx| WorkspaceView::new(svc, handle, window, cx));
            cx.new(|cx| Root::new(workspace, window, cx))
        }) {
            error!(error = %e, "failed to open Rusty Jira desktop window");
        }
        cx.activate(true);
    });
}
