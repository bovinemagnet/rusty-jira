//! Rusty Jira Desktop composition root (PRD Section 10 & ADR-001/ADR-006).

use gpui::{
    AppContext, Bounds, Pixels, QuitMode, TitlebarOptions, WindowBounds, WindowOptions, px, size,
};
use gpui_component::Root;
use gpui_kit_assets::Assets;
use rusty_jira_application::WorkspaceService;
use rusty_jira_credentials::{CredentialStore, OsKeyringStore};
use rusty_jira_storage::SqliteStorage;
use rusty_jira_ui::appearance::{apply_theme_preference, install_themes};
use rusty_jira_ui::{WorkspaceView, register_keybindings, set_app_menus};
use std::path::PathBuf;
use std::sync::Arc;
use tracing::{error, info};

fn default_db_path() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("rusty-jira")
        .join("cache.db")
}

/// The Wayland app id and X11 `WM_CLASS` of the window, which desktops use to group it and find
/// its desktop entry.
const APP_ID: &str = "io.github.bovinemagnet.RustyJira";

/// The options the workspace window opens with. It keeps the platform's title bar and window
/// controls (server-side decorations on Linux), titled with the app's name; the workspace draws
/// its toolbar row below it.
fn window_options(bounds: Bounds<Pixels>) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(TitlebarOptions {
            title: Some("Rusty Jira".into()),
            ..Default::default()
        }),
        app_id: Some(APP_ID.to_owned()),
        ..Default::default()
    }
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

    // Read before the window opens so the stored theme shows from the first frame.
    let theme_preference = match tokio_rt.block_on(service.load_preferences()) {
        Ok(prefs) => prefs.theme,
        Err(e) => {
            error!(error = %e, "failed to load workspace preferences; using the default theme");
            Default::default()
        }
    };

    // Closing the only window quits on every platform, macOS included, so the app never keeps
    // running without one.
    let app = gpui_platform::application()
        .with_assets(Assets)
        .with_quit_mode(QuitMode::LastWindowClosed);
    app.run(move |cx| {
        gpui_component::init(cx);
        register_keybindings(cx);
        set_app_menus(cx);
        install_themes(cx);
        apply_theme_preference(theme_preference, None, cx);

        let window_bounds = Bounds::centered(None, size(px(1440.0), px(900.0)), cx);
        let options = window_options(window_bounds);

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

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{TitlebarOptions, point};

    fn options() -> WindowOptions {
        window_options(Bounds::new(
            point(px(0.0), px(0.0)),
            size(px(1440.0), px(900.0)),
        ))
    }

    /// The Wayland app id and X11 WM_CLASS name the app, so desktops group its window under
    /// one entry.
    #[test]
    fn window_has_the_app_id() {
        assert_eq!(
            options().app_id.as_deref(),
            Some("io.github.bovinemagnet.RustyJira")
        );
    }

    /// The window keeps the platform's own title bar and window controls, titled with the app's
    /// name; the workspace's top row is a toolbar drawn below it, not a replacement for it.
    #[test]
    fn window_keeps_the_native_title_bar_with_the_app_name() {
        let options = options();
        let Some(TitlebarOptions {
            title,
            appears_transparent,
            ..
        }) = options.titlebar
        else {
            panic!("the window should have a title bar");
        };
        assert_eq!(title.as_deref(), Some("Rusty Jira"));
        assert!(!appears_transparent, "the native title bar should be drawn");
        assert_eq!(
            options.window_decorations, None,
            "decorations should be the platform default (server-side on Linux)"
        );
    }
}
