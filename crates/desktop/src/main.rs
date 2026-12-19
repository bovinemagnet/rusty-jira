//! Rusty Jira Desktop composition root (PRD Section 10 & ADR-001/ADR-006).

mod app_badge;

use gpui::{
    AppContext, Bounds, Pixels, QuitMode, TitlebarOptions, WindowBounds, WindowOptions, px, size,
};
use gpui_component::Root;
use gpui_kit_assets::Assets;
use rusty_jira_application::{
    CACHE_KEY_TIME_LIMIT, OpenedCache, Persistence, WorkspaceService, open_cache,
};
use rusty_jira_credentials::{CredentialStore, OsKeyringStore};
use rusty_jira_domain::{JiraError, ThemePreference};
use rusty_jira_ui::already_running::AlreadyRunningNotice;
use rusty_jira_ui::appearance::{apply_theme_preference, install_themes};
use rusty_jira_ui::{WorkspaceView, register_keybindings, set_app_menus};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tracing::{error, info, warn};

/// The cache database's path inside the platform's local data directory, or `None` when
/// that directory is unknown. The current directory is never used instead: it may be shared
/// or synced, and the cache holds issue data.
fn cache_db_path(data_local_dir: Option<PathBuf>) -> Option<PathBuf> {
    data_local_dir.map(|dir| dir.join("rusty-jira").join("cache.db"))
}

use rusty_jira_ui::APP_ID;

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

/// The exit status of a second copy that found its data directory held by another running
/// copy (ADR-010). Status 1 still means start-up failed.
const SECOND_COPY_EXIT_CODE: i32 = 2;

/// The exit status when the cache database cannot be opened: [`SECOND_COPY_EXIT_CODE`] when
/// another running copy holds the data directory, otherwise 1.
fn exit_code_for_storage_error(err: &JiraError) -> i32 {
    match err {
        JiraError::AlreadyRunning { .. } => SECOND_COPY_EXIT_CODE,
        _ => 1,
    }
}

/// The options of the second copy's notice: a small, fixed-size window with the app's title
/// and app id, so desktops group it with Rusty Jira.
fn notice_window_options(bounds: Bounds<Pixels>) -> WindowOptions {
    WindowOptions {
        is_resizable: false,
        ..window_options(bounds)
    }
}

/// Shows the notice that Rusty Jira is already running with `data_dir`, then ends the process
/// with `exit_code` once the notice is closed. Without a display, or if the notice cannot
/// open, it ends the process with `exit_code` at once. The cache, keyring and Jira are never
/// touched.
fn show_already_running_notice(data_dir: String, exit_code: i32) -> ! {
    let app = gpui_platform::application()
        .with_assets(Assets)
        .with_quit_mode(QuitMode::LastWindowClosed);
    app.run(move |cx| {
        gpui_component::init(cx);
        install_themes(cx);
        // There is no stored theme without the cache, so the notice follows the system's.
        apply_theme_preference(ThemePreference::System, None, cx);
        if !on_display(cx) {
            std::process::exit(exit_code);
        }
        // gpui's own quit ends with status 0 on macOS, so closing the notice, or quitting from
        // the Dock, ends the process here with the second copy's status instead.
        cx.on_window_closed(move |_, _| std::process::exit(exit_code))
            .detach();
        cx.on_app_quit(move |_| -> std::future::Ready<()> { std::process::exit(exit_code) })
            .detach();

        let bounds = Bounds::centered(None, size(px(480.0), px(200.0)), cx);
        let opened = cx.open_window(notice_window_options(bounds), move |window, cx| {
            let notice = cx.new(|cx| AlreadyRunningNotice::new(&data_dir, window, cx));
            cx.new(|cx| Root::new(notice, window, cx))
        });
        if let Err(e) = opened {
            error!(error = %e, "failed to open the already-running notice");
            std::process::exit(exit_code);
        }
        cx.activate(true);
    });
    std::process::exit(exit_code)
}

/// The exit code for a window that failed to open, or opened with no display server to show it
/// on (`on_display` false), after logging why; `None` once it is open on screen.
///
/// gpui drops a window that fails to open without its quit-when-the-last-window-closes check,
/// and on Linux with no display server it starts headless, where windows open but are never
/// drawn. Either way the process would keep running with nothing on screen. `main` exits at
/// once rather than calling `cx.quit()`: on macOS quitting terminates with status 0, and on
/// Linux the event loop has not started yet.
fn exit_code_if_window_failed<T, E: std::fmt::Display>(
    opened: Result<T, E>,
    on_display: bool,
) -> Option<i32> {
    match opened {
        // gpui's error names the platform failure; it carries no issue data or account details.
        Err(e) => error!(error = %e, "failed to open the Rusty Jira window; quitting"),
        Ok(_) if !on_display => error!(
            "no display server was found (on Linux, set WAYLAND_DISPLAY or DISPLAY); quitting"
        ),
        Ok(_) => return None,
    }
    Some(1)
}

/// Whether gpui is connected to a display server. On Linux it starts headless when the
/// environment names none, and `graphical_environment` is `None` only while headless. Other
/// platforms always have a display (there it is always `None` on Windows, so it is not used).
fn on_display(cx: &gpui::App) -> bool {
    if cfg!(any(target_os = "linux", target_os = "freebsd")) {
        cx.graphical_environment().is_some()
    } else {
        true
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

    let Some(db_path) = cache_db_path(dirs::data_local_dir()) else {
        error!(
            "no local data directory was found (on Linux, set HOME or XDG_DATA_HOME); \
             Rusty Jira will not keep its cache anywhere else"
        );
        std::process::exit(1);
    };
    info!(path = %db_path.display(), "opening SQLite FTS5 cache database");
    let credentials: Arc<dyn CredentialStore> = Arc::new(OsKeyringStore::new());
    // Reads the cache key before the window opens. It locks the data directory first, so a
    // second copy stops here (ADR-010).
    let opened = tokio_rt.block_on(open_cache(
        &db_path,
        Arc::clone(&credentials),
        CACHE_KEY_TIME_LIMIT,
    ));
    let OpenedCache {
        storage,
        persistence,
    } = match opened {
        Ok(opened) => opened,
        Err(e) => {
            let code = exit_code_for_storage_error(&e);
            match e {
                JiraError::AlreadyRunning { data_dir } => {
                    warn!(
                        data_dir = %data_dir,
                        "Rusty Jira is already running with this data directory; \
                         this copy will not open the cache"
                    );
                    show_already_running_notice(data_dir, code);
                }
                e => {
                    error!(error = %e, "failed to initialize SQLite storage");
                    std::process::exit(code);
                }
            }
        }
    };
    match &persistence {
        Persistence::Encrypted => info!("the cache is encrypted on disk"),
        Persistence::NotSaving(reason) => {
            warn!(reason = reason.describe(), "the cache is not saved to disk");
        }
    }

    // Local work only (the demo and the cache); the saved Jira site is restored once the
    // window is showing.
    let service = match tokio_rt.block_on(WorkspaceService::bootstrap(storage, credentials)) {
        Ok(svc) => Arc::new(svc.with_persistence(persistence)),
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
        rusty_jira_ui::set_app_identity(cx);
        register_keybindings(cx);
        set_app_menus(cx);
        install_themes(cx);
        apply_theme_preference(theme_preference, None, cx);

        let window_bounds = Bounds::centered(None, size(px(1440.0), px(900.0)), cx);
        let options = window_options(window_bounds);

        let svc = service.clone();
        let handle = tokio_handle.clone();
        // The workspace opens on the demo and restores the saved site in the background, so
        // the window never waits on Jira (#23).
        let opened = cx.open_window(options, move |window, cx| {
            let workspace = cx.new(|cx| {
                WorkspaceView::new(svc, handle, window, cx)
                    .with_app_badge(app_badge::platform_badge())
            });
            cx.new(|cx| Root::new(workspace, window, cx))
        });
        if let Some(code) = exit_code_if_window_failed(opened, on_display(cx)) {
            std::process::exit(code);
        }
        cx.activate(true);
    });

    // A keyring call abandoned at its time limit may still be running, and dropping the
    // runtime would wait for it; give it a few seconds, then leave it behind.
    tokio_rt.shutdown_timeout(Duration::from_secs(3));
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

    /// Without its window the app cannot be used, so a failure to open it ends the process
    /// with a failure code rather than leaving it running with nothing on screen.
    #[test]
    fn a_window_that_fails_to_open_ends_the_process_with_a_failure_code() {
        assert_eq!(
            exit_code_if_window_failed::<(), _>(Err("no display server"), true),
            Some(1)
        );
    }

    /// With no display server gpui starts headless on Linux, and the window opens without
    /// being shown anywhere.
    #[test]
    fn a_window_opened_without_a_display_server_ends_the_process_with_a_failure_code() {
        assert_eq!(
            exit_code_if_window_failed::<_, &str>(Ok(()), false),
            Some(1)
        );
    }

    /// A second copy started while another holds the data directory exits with its own
    /// status, 2, so scripts can tell it from a failed start-up (ADR-010).
    #[test]
    fn a_data_directory_held_by_another_copy_exits_with_status_2() {
        let held = JiraError::AlreadyRunning {
            data_dir: "/data/rusty-jira".into(),
        };
        assert_eq!(exit_code_for_storage_error(&held), SECOND_COPY_EXIT_CODE);
        assert_eq!(SECOND_COPY_EXIT_CODE, 2);
    }

    /// Any other failure to open the cache, including a lock the file system refuses, is a
    /// failed start-up.
    #[test]
    fn any_other_storage_failure_exits_with_status_1() {
        for err in [
            JiraError::Storage("lock the data directory /data/rusty-jira: denied".into()),
            JiraError::Storage("open sqlite db: unable to open".into()),
        ] {
            assert_eq!(exit_code_for_storage_error(&err), 1, "{err:?}");
        }
    }

    /// The second copy's notice is a small window with the app's title and app id, so
    /// desktops group it with Rusty Jira.
    #[test]
    fn the_notice_window_is_small_and_names_the_app() {
        let options = notice_window_options(Bounds::new(
            point(px(0.0), px(0.0)),
            size(px(480.0), px(200.0)),
        ));
        assert_eq!(options.app_id.as_deref(), Some(APP_ID));
        assert_eq!(
            options.titlebar.and_then(|t| t.title).as_deref(),
            Some("Rusty Jira")
        );
        assert!(!options.is_resizable);
    }

    #[test]
    fn an_open_window_keeps_the_process_running() {
        assert_eq!(exit_code_if_window_failed::<_, &str>(Ok(()), true), None);
    }

    /// The cache lives in the app's folder in the local data directory.
    #[test]
    fn the_cache_is_kept_in_the_local_data_directory() {
        assert_eq!(
            cache_db_path(Some(PathBuf::from("/home/user/.local/share"))),
            Some(PathBuf::from("/home/user/.local/share/rusty-jira/cache.db"))
        );
    }

    /// Without a local data directory there is nowhere private to keep the cache, so there is
    /// no path: the current directory is never used instead.
    #[test]
    fn without_a_local_data_directory_there_is_no_cache_path() {
        assert_eq!(cache_db_path(None), None);
    }

    /// The packaging directory at the repository root.
    fn packaging() -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging")
    }

    /// Linux desktops match the window's app id to the desktop entry of the same name, and take
    /// the window's icon from that entry.
    #[test]
    fn desktop_entry_is_found_by_the_app_id() {
        let entry = packaging().join("linux").join(format!("{APP_ID}.desktop"));
        let text =
            std::fs::read_to_string(&entry).expect("the desktop entry is named for the app id");
        assert!(
            text.lines()
                .any(|line| line == format!("StartupWMClass={APP_ID}"))
        );
        assert!(text.lines().any(|line| line == format!("Icon={APP_ID}")));
    }

    /// Software centres show the AppStream metadata's newest release, which comes first in
    /// `<releases>`; it must match the version being built.
    #[test]
    fn metainfo_latest_release_is_the_crate_version() {
        let metainfo = packaging()
            .join("linux")
            .join(format!("{APP_ID}.metainfo.xml"));
        let text =
            std::fs::read_to_string(&metainfo).expect("the metainfo is named for the app id");
        let releases = text
            .split_once("<releases>")
            .expect("the metainfo lists releases")
            .1;
        let latest = releases
            .split_once("<release ")
            .expect("at least one release")
            .1;
        let version = latest
            .split_once("version=\"")
            .and_then(|(_, rest)| rest.split_once('"'))
            .expect("the release has a version")
            .0;
        assert_eq!(version, env!("CARGO_PKG_VERSION"));
    }

    /// The width, height, bit depth and colour type from a PNG's IHDR chunk.
    fn png_header(bytes: &[u8]) -> (u32, u32, u8, u8) {
        assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n", "PNG signature");
        assert_eq!(&bytes[12..16], b"IHDR", "the first chunk is IHDR");
        let be = |at: usize| {
            u32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
        };
        (be(16), be(20), bytes[24], bytes[25])
    }

    /// The PNG icons are square at their nominal size, with an alpha channel so the rounded
    /// corners are transparent.
    #[test]
    fn png_icons_are_square_with_an_alpha_channel() {
        for (file, size) in [("rusty-jira.png", 1024), ("rusty-jira-256.png", 256)] {
            let bytes = std::fs::read(packaging().join("icons").join(file)).expect(file);
            let (width, height, depth, colour) = png_header(&bytes);
            assert_eq!((width, height), (size, size), "{file} dimensions");
            assert_eq!(depth, 8, "{file} bit depth");
            assert_eq!(colour, 6, "{file} should be RGBA (colour type 6)");
        }
    }

    /// The Windows icon carries every size Windows asks for, up to 256, all 32-bit.
    #[test]
    fn windows_icon_lists_every_size_up_to_256() {
        let bytes =
            std::fs::read(packaging().join("icons/rusty-jira.ico")).expect("rusty-jira.ico");
        let le = |at: usize| u16::from_le_bytes([bytes[at], bytes[at + 1]]);
        assert_eq!((le(0), le(2)), (0, 1), "ICONDIR reserved and type");
        let mut sizes: Vec<u32> = (0..usize::from(le(4)))
            .map(|index| {
                let entry = 6 + 16 * index;
                assert_eq!(le(entry + 6), 32, "entry {index} should be 32-bit");
                // A width byte of 0 means 256.
                match bytes[entry] {
                    0 => 256,
                    width => u32::from(width),
                }
            })
            .collect();
        sizes.sort_unstable();
        assert_eq!(sizes, [16, 24, 32, 48, 64, 256]);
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
