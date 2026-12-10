# ADR-010: Single Running Instance per Data Directory

- **Status:** Accepted
- **Date:** 2026-12-07

## Context

Nothing stops a second copy of Rusty Jira from starting ([#91](https://github.com/bovinemagnet/rusty-jira/issues/91)). Both copies open `<data_local_dir>/rusty-jira/cache.db` through `SqliteStorage::open_file`, run the start-up migration and purges, and then write to it: sync, recent issues, drafts and preferences. Their transactions are deferred, so one that starts by reading and then writes can fail with `SQLITE_BUSY` while the other copy writes, even with `busy_timeout` at 5,000 ms. A sign-out scrub can also fail, because `checkpoint_and_truncate_wal` reports an error when another connection keeps the WAL busy. The copies also disagree: after a sign-out in one, the other keeps showing the purged site and can cache it again, and sync checkpoints can move under a running sync.

Two designs were considered:

1. **One instance.** A lock held for the life of the process. A second launch does not open the database.
2. **Several instances.** Every write transaction becomes `BEGIN IMMEDIATE`, and purges, sign-outs and site changes are announced to the other copies, which then leave the site and drop what they show.

## Decision

Adopt option 1. A desktop client gains nothing from two windows on one cache, and option 2 needs a cross-process notice channel that does not exist, plus rules for sessions, checkpoints and keyring writes that change under a running copy.

- **Lock file.** `instance.lock` in the cache database's directory, created with the same owner-only permissions as the database (`create_private_file`, 0600 on Unix). It is a separate file because SQLite takes its own locks on `cache.db` and its companions. The file is never deleted, and its contents are not used.
- **Mechanism.** `std::fs::File::try_lock`, stable since Rust 1.89. It uses `flock` on Linux and macOS and `LockFileEx` on Windows, and returns `TryLockError::WouldBlock` when another handle holds the lock, in this process or another. The pinned toolchain is 1.100.0, so no new crate is needed. [ADR-001](ADR-001-gpui-native-desktop-framework.md) mentions a declared Rust 1.88 minimum, but no manifest sets `rust-version`; this lock makes the minimum 1.89.
- **Scope.** The lock is per data directory. Copies with different data directories, for example different `XDG_DATA_HOME` values, do not affect each other.
- **Owner.** `SqliteStorage::open_file` takes the lock before it opens the connection and keeps the file handle for the storage's lifetime, so every caller that opens the cache file honours it. A lock held elsewhere is reported as its own `JiraError` variant, so the desktop can tell it apart from a storage failure without matching message text.
- **Stale locks.** The operating system releases the lock when the process exits, including after a crash or a kill. Nothing checks whether the file exists or which process wrote it, so there is nothing to clean up. The standard library opens files close-on-exec on Unix and with non-inheritable handles on Windows, so a child process, such as the browser opened for a link, cannot keep the lock alive once it is running its own program. Between its creation and that point a Unix child still shares the locked file, and closing the file on one side alone leaves it locked. The storage therefore unlocks the file explicitly when it closes ([#154](https://github.com/bovinemagnet/rusty-jira/issues/154)). A copy that has stopped responding still holds the lock, and the second launch says so.
- **Locking unavailable.** Any error other than `WouldBlock` stops start-up with status 1 and a message that names the directory. Rusty Jira does not then open the database unlocked.
- **Network shares.** A data directory on a network share is unsupported. SQLite's WAL mode needs shared memory on one host, and lock behaviour on network file systems depends on the file system and how it is mounted. `data_local_dir` is local by design (on Windows, `%LOCALAPPDATA%` rather than the roaming profile). Rusty Jira does not detect network file systems. A lock the file system refuses stops start-up as above. A lock the file system grants but does not enforce across hosts cannot be detected, so two hosts could both start; this is why the configuration is unsupported.
- **Second launch.** The second copy logs that Rusty Jira is already running and names the data directory. It never opens the database, runs migrations, bootstraps the service or reads the keyring. If a display is available it opens a small notice window that says another Rusty Jira window is open and how to find it, then exits with status 2 when the notice is closed. With no display it exits with status 2 at once. Status 1 still means start-up failed (`exit_code_if_window_failed`).
- **Focusing the first window.** This is not part of this decision. gpui-pre 0.3.11 has no way to pass a request between processes. `App::on_reopen` is called only by the macOS platform: Linux and Windows store the callback but never call it. `Window::activate_window` acts only inside its own process, and on Wayland the compositor grants focus only with a recent input serial or an activation token. Handing off would need a local socket or pipe and the launcher's activation token. On macOS, opening the app bundle again normally reactivates the running copy without starting a new process.

## Consequences

- Two copies can no longer write to one cache, so later designs, including the storage writer for [#90](https://github.com/bovinemagnet/rusty-jira/issues/90), may assume one process per database file.
- A user who launches the app again sees a notice, not a second workspace.
- Start-up gains one file open and one non-blocking lock call before the database opens.

## Acceptance tests

Write these first. They need no display. The lock tests live in the `storage` crate and use temporary directories, and the exit-status choice is a pure function in `desktop`, tested as `exit_code_if_window_failed` is.

- A second `SqliteStorage::open_file` on the same data directory, while the first storage is alive, fails with the held-lock error and leaves the database untouched. A second copy started against the same data directory exits with status 2 and does not open the database.
- A lock left by a crashed process does not block the next launch. The test re-runs its own test binary as a child process that takes the lock and reports that it holds it. The parent checks that the lock is held, kills the child with `Child::kill` (`SIGKILL` on Unix, `TerminateProcess` on Windows), waits for it to exit, and then opens the storage.
- After the first storage is dropped, the next open succeeds, even while something else still shares the lock file, as a child process does before it starts its own program.
- The third test in #91, for several instances, does not apply.
