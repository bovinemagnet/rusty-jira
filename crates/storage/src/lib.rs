//! SQLite + FTS5 local persistence layer (PRD Section 9 & 12, ADR-004).
//!
//! Enforces:
//! - Partitioning by `(account_id, site_id)` on every query and mutation.
//! - Transactional FTS5 synchronization with `search_documents`.
//! - Policy-controlled caching (`Disabled`, `MetadataOnly`, `FullSelectedProjects`).
//! - Full tenant purge on sign-out/cache reset.

use chrono::{DateTime, Utc};
use rusqlite::functions::FunctionFlags;
use rusqlite::{
    Connection, InterruptHandle, OptionalExtension, Transaction, TransactionBehavior, params,
};
use rusty_jira_adf::AdfDocument;
use rusty_jira_domain::*;
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use tokio::sync::{Semaphore, mpsc, oneshot};
use tracing::warn;

const MIGRATION_0001: &str = include_str!("../../../migrations/0001_initial.sql");

/// The file, beside the cache database, whose lock one running copy of Rusty Jira holds for as
/// long as its storage lives (ADR-010). It is never deleted, and its contents are not used.
const INSTANCE_LOCK_FILE: &str = "instance.lock";

/// Raw hit returned from SQLite FTS5 or literal search before ranking/grouping.
#[derive(Debug, Clone)]
pub struct RawSearchMatch {
    pub issue_id: IssueId,
    pub issue_key: IssueKey,
    pub project_key: ProjectKey,
    pub summary: String,
    pub status_name: String,
    pub status_category: StatusCategory,
    pub issue_updated_at: DateTime<Utc>,
    pub source_type: SearchFieldKind,
    pub source_id: String,
    pub author: Option<String>,
    pub doc_updated_at: DateTime<Utc>,
    pub snippet: String,
    pub raw_rank: f64,
    /// Relevance after the field boost, higher first. Only [`SqliteStorage::search_page`]
    /// ranks documents; the unranked `search_fts` and `search_literal` leave it at `0.0`.
    pub score: f64,
}

/// How a local search selects documents.
#[derive(Debug, Clone)]
pub enum TextMatch {
    /// An FTS5 `MATCH` expression, ranked by BM25.
    Fts(String),
    /// A substring of the document text, matched ignoring case (see [`fold_case`]).
    Literal(String),
}

/// A page of local search documents and the number of issues that matched in all.
#[derive(Debug, Clone)]
pub struct SearchPage {
    pub matches: Vec<RawSearchMatch>,
    pub total_issues: usize,
}

/// Folds `text` for case-insensitive literal matching, character by character with
/// Unicode lower-casing (so `ÉCLAIR` matches `éclair`, unlike SQLite's ASCII-only
/// `lower()`). The same folding locates the match for excerpts.
pub fn fold_case(text: &str) -> String {
    text.chars().flat_map(char::to_lowercase).collect()
}

/// Most matching documents [`SqliteStorage::search_page`] returns for one issue, best
/// first. Ten excerpts show why an issue matched; more would let one issue with hundreds
/// of matching comments flood the page and the excerpt work done under the lock.
pub const MAX_EXCERPTS_PER_ISSUE: usize = 10;

/// Stands in for a stored site or saved-view creation time that cannot be read, so one
/// damaged row neither stops start-up nor passes for a real time. It is never written back:
/// updating a site or view keeps the stored creation time.
pub const UNKNOWN_TIME: DateTime<Utc> = DateTime::<Utc>::UNIX_EPOCH;

/// Columns 0 to 10 of a [`RawSearchMatch`] row.
const MATCH_COLUMNS: &str = "d.issue_id, d.issue_key, d.project_key, i.summary, i.status_name,
    i.status_category, i.updated_at, d.source_type, d.source_id, d.author, d.updated_at";

/// The boosted score of one document, higher first: its base relevance times the weight
/// of the field it came from. An exact key outweighs any other key, then summaries,
/// descriptions and comments. `?{key_param}` is the issue key the query names, if any.
fn score_sql(relevance: &str, key_param: usize) -> String {
    format!(
        "({relevance}) * CASE d.source_type
            WHEN 'key' THEN CASE WHEN upper(d.issue_key) = upper(?{key_param}) THEN 100.0 ELSE 20.0 END
            WHEN 'summary' THEN 8.0
            WHEN 'comment' THEN 1.5
            ELSE 2.5
         END"
    )
}

/// The `FROM ... WHERE ...` of a tenant-scoped, filtered local search, with its bound
/// values (`?1` to `?n`) and the SQL for each document's excerpt, raw rank and relevance.
struct MatchSql {
    from_where: String,
    values: Vec<rusqlite::types::Value>,
    excerpt: &'static str,
    rank: &'static str,
    relevance: &'static str,
}

impl MatchSql {
    fn new(
        text: &TextMatch,
        tenant: &TenantKey,
        filter: &SearchFilter,
        include_content: bool,
    ) -> Self {
        let join_issues = "JOIN issues i ON i.account_id = d.account_id AND i.site_id = d.site_id AND i.issue_id = d.issue_id";
        let (mut from_where, first, excerpt, rank, relevance) = match text {
            TextMatch::Fts(expr) => (
                format!(
                    "FROM search_fts
                     JOIN search_documents d ON d.doc_id = search_fts.rowid
                     {join_issues}
                     WHERE search_fts MATCH ?1"
                ),
                expr.clone(),
                "snippet(search_fts, 0, '«', '»', '…', 20)",
                "search_fts.rank",
                // BM25 is negative, more negative being better.
                "max(-search_fts.rank, 0.1)",
            ),
            TextMatch::Literal(needle) => (
                format!(
                    "FROM search_documents d
                     {join_issues}
                     WHERE instr(rj_casefold(d.extracted_text), ?1) > 0"
                ),
                fold_case(needle),
                "d.extracted_text",
                "0.0",
                "0.1",
            ),
        };
        from_where.push_str(" AND d.account_id = ?2 AND d.site_id = ?3");
        let mut values: Vec<rusqlite::types::Value> = vec![
            first.into(),
            tenant.account_id.as_str().to_owned().into(),
            tenant.site_id.as_str().to_owned().into(),
        ];
        append_search_filters(&mut from_where, &mut values, filter);
        if !include_content {
            from_where.push_str(" AND d.source_type IN ('key', 'summary')");
        }
        Self {
            from_where,
            values,
            excerpt,
            rank,
            relevance,
        }
    }
}

/// Where a storage's database lives, so that more than one connection can open it with the
/// same settings (ADR-011).
#[derive(Debug, Clone)]
enum DatabaseLocation {
    /// A database file, kept in WAL mode.
    File(PathBuf),
    /// An in-memory database, named by its `file:/…?vfs=memdb` URI. The memdb VFS shares it
    /// between every connection in this process that opens the same URI and frees it when the
    /// last one closes. It cannot use WAL, so a commit waits for active readers.
    Memory(String),
}

impl DatabaseLocation {
    /// A memory database no other storage in this process uses.
    fn new_memory() -> Self {
        static NEXT_MEMORY_DATABASE: AtomicU64 = AtomicU64::new(0);
        let number = NEXT_MEMORY_DATABASE.fetch_add(1, Ordering::Relaxed);
        Self::Memory(format!(
            "file:/rusty-jira-{}-{number}?vfs=memdb",
            std::process::id()
        ))
    }

    /// Whether the database lives in a file, whose WAL and free pages a purge scrubs.
    fn is_file(&self) -> bool {
        matches!(self, Self::File(_))
    }

    /// Opens a new connection to the database with the settings every connection to it uses:
    /// foreign keys, a busy timeout, `secure_delete`, in-memory temporary storage and the
    /// `rj_casefold` function, plus WAL and `synchronous = NORMAL` for a file. It does not
    /// create the file, tighten its permissions or run the migrations: those are done once per
    /// database, by the storage that opens it.
    fn open_connection(&self) -> Result<Connection, JiraError> {
        let conn = match self {
            Self::File(path) => Connection::open(path)
                .map_err(|e| JiraError::Storage(format!("open sqlite db: {e}")))?,
            Self::Memory(uri) => Connection::open(uri)
                .map_err(|e| JiraError::Storage(format!("open in-memory sqlite: {e}")))?,
        };
        conn.pragma_update(None, "foreign_keys", "ON")
            .map_err(|e| JiraError::Storage(format!("enable foreign_keys: {e}")))?;
        conn.pragma_update(None, "busy_timeout", 5000_i64)
            .map_err(|e| JiraError::Storage(format!("set busy_timeout: {e}")))?;
        // Deleted content is overwritten with zeros rather than left in free space, and
        // temporary tables and indexes stay in memory rather than in temporary files.
        conn.pragma_update(None, "secure_delete", "ON")
            .map_err(|e| JiraError::Storage(format!("enable secure_delete: {e}")))?;
        conn.pragma_update(None, "temp_store", "MEMORY")
            .map_err(|e| JiraError::Storage(format!("set temp_store: {e}")))?;
        conn.create_scalar_function(
            "rj_casefold",
            1,
            FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
            |ctx| Ok(fold_case(ctx.get_raw(0).as_str().unwrap_or_default())),
        )
        .map_err(|e| JiraError::Storage(format!("register rj_casefold: {e}")))?;
        if self.is_file() {
            let _ = conn.pragma_update(None, "journal_mode", "WAL");
            let _ = conn.pragma_update(None, "synchronous", "NORMAL");
        }
        Ok(conn)
    }

    /// Opens a connection for reads only: the settings of [`Self::open_connection`] plus
    /// `query_only`, so any statement that would change the database fails.
    fn open_reader(&self) -> Result<Connection, JiraError> {
        let conn = self.open_connection()?;
        conn.pragma_update(None, "query_only", "ON")
            .map_err(|e| JiraError::Storage(format!("enable query_only: {e}")))?;
        Ok(conn)
    }
}

/// How many read-only connections a storage keeps for its reads (ADR-011).
const READERS: usize = 4;

/// The read-only connections that reads run on (ADR-011), so a long read does not hold up
/// the others, and at most [`READERS`] reads run at once. A read checks a connection out,
/// waiting while every one is in use, and the connection goes back when the read ends.
struct ReadPool {
    state: Mutex<ReadPoolState>,
    /// Signalled whenever the state changes: a connection goes back, a read starts waiting, or
    /// a scrub starts or stops draining the pool.
    changed: Condvar,
    /// One permit per reader, taken by each async read before it takes a thread.
    permits: Arc<Semaphore>,
}

struct ReadPoolState {
    /// The connections no read is using.
    idle: Vec<Connection>,
    /// Set while a scrub of purged content needs every reader idle. New reads wait until it
    /// ends, so they cannot keep it waiting.
    draining: bool,
    /// How many reads are waiting for a connection.
    waiting: usize,
}

impl ReadPool {
    /// Opens the pool's connections. The database must already be migrated.
    fn open(location: &DatabaseLocation) -> Result<Self, JiraError> {
        let idle = (0..READERS)
            .map(|_| location.open_reader())
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            state: Mutex::new(ReadPoolState {
                idle,
                draining: false,
                waiting: 0,
            }),
            changed: Condvar::new(),
            permits: Arc::new(Semaphore::new(READERS)),
        })
    }

    /// Runs `read` for an async read whose caller may go away (see [`ReadCancel`]), in one
    /// read transaction on a pooled connection, waiting on this thread while none is free.
    ///
    /// If the caller has already gone, no statement of `read` runs. Otherwise the slot holds
    /// the connection's interrupt handle while `read` runs and is disarmed, under the lock
    /// that [`InterruptOnDrop`] takes, as soon as `read` returns, before the transaction ends
    /// and the connection goes back. An interrupt therefore never reaches the next read on
    /// the connection. A read whose caller has gone reports [`JiraError::Cancelled`], whatever
    /// its interrupted statement returned.
    fn run_cancellable<T>(
        &self,
        slot: &Mutex<ReadCancel>,
        read: impl FnOnce(&Connection) -> Result<T, JiraError>,
    ) -> Result<T, JiraError> {
        let mut reader = self.checkout();
        let tx = reader
            .connection()?
            .transaction_with_behavior(TransactionBehavior::Deferred)
            .map_err(read_err)?;
        // Declared after the transaction, so that if `read` panics the slot is disarmed
        // before the transaction rolls back and the connection goes back.
        let armed = Armed::arm(slot, &tx)?;
        let out = read(&tx);
        let cancelled = armed.disarm();
        // On an error the transaction is dropped, which rolls it back.
        let out = out.and_then(|out| tx.commit().map(|()| out).map_err(read_err));
        if cancelled {
            return Err(JiraError::Cancelled);
        }
        out
    }

    /// The pool's state. Reads never run while holding its lock, so a panic cannot leave it
    /// half-changed, and a poisoned lock is still safe to use.
    fn lock(&self) -> MutexGuard<'_, ReadPoolState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes a free connection, waiting on this thread while none is free or a scrub is
    /// draining the pool.
    fn checkout(&self) -> PooledReader<'_> {
        let mut state = self.lock();
        let mut counted = false;
        loop {
            if !state.draining
                && let Some(conn) = state.idle.pop()
            {
                if counted {
                    state.waiting -= 1;
                }
                return PooledReader {
                    pool: self,
                    conn: Some(conn),
                };
            }
            if !counted {
                counted = true;
                state.waiting += 1;
                self.changed.notify_all();
            }
            state = self
                .changed
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Waits on this thread until no read is running, and keeps new reads waiting until the
    /// returned guard is dropped. Running reads finish rather than being interrupted.
    fn hold_all(&self) -> AllReaders<'_> {
        let mut state = self.lock();
        while state.draining {
            state = self
                .changed
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
        state.draining = true;
        self.changed.notify_all();
        while state.idle.len() < READERS {
            state = self
                .changed
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
        AllReaders { pool: self }
    }
}

/// Every reader of a [`ReadPool`] held idle, from [`ReadPool::hold_all`]. Dropping it lets
/// reads run again.
struct AllReaders<'a> {
    pool: &'a ReadPool,
}

impl Drop for AllReaders<'_> {
    fn drop(&mut self) {
        self.pool.lock().draining = false;
        self.pool.changed.notify_all();
    }
}

/// How an async read learns that its caller has gone, and how the caller stops its running
/// statement (ADR-011).
#[derive(Default)]
struct ReadCancel {
    /// Set once the caller has gone.
    cancelled: bool,
    /// The read's connection's interrupt handle while its statements may run.
    armed: Option<InterruptHandle>,
}

/// Locks a [`ReadCancel`]. Nothing panics while holding it, and its state is valid whatever
/// happens, so a poisoned lock is still safe to use.
fn lock_cancel(slot: &Mutex<ReadCancel>) -> MutexGuard<'_, ReadCancel> {
    slot.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Held by an async read's caller. Dropping it marks the read cancelled and, while the read's
/// statements may be running, interrupts them.
struct InterruptOnDrop(Arc<Mutex<ReadCancel>>);

impl Drop for InterruptOnDrop {
    fn drop(&mut self) {
        let mut cancel = lock_cancel(&self.0);
        cancel.cancelled = true;
        if let Some(handle) = &cancel.armed {
            handle.interrupt();
        }
    }
}

/// A [`ReadCancel`] armed with a running read's interrupt handle. It is disarmed when dropped,
/// so a read that panics cannot leave it armed.
struct Armed<'a>(&'a Mutex<ReadCancel>);

impl<'a> Armed<'a> {
    /// Arms `slot` with `conn`'s interrupt handle, unless the read's caller has already gone.
    fn arm(slot: &'a Mutex<ReadCancel>, conn: &Connection) -> Result<Self, JiraError> {
        let mut cancel = lock_cancel(slot);
        if cancel.cancelled {
            return Err(JiraError::Cancelled);
        }
        cancel.armed = Some(conn.get_interrupt_handle());
        Ok(Self(slot))
    }

    /// Disarms the slot and returns whether the read's caller has gone.
    fn disarm(self) -> bool {
        let mut cancel = lock_cancel(self.0);
        cancel.armed = None;
        cancel.cancelled
    }
}

impl Drop for Armed<'_> {
    fn drop(&mut self) {
        lock_cancel(self.0).armed = None;
    }
}

/// How many writes may wait for the writer thread before a caller waits to queue one.
const WRITE_QUEUE: usize = 64;

/// Work for the writer thread, run with the writer connection.
type WriteJob = Box<dyn FnOnce(&mut Connection) + Send>;

/// The dedicated thread, `rusty-jira-db-writer`, that runs async writes (ADR-011), one at a
/// time in the order they were queued.
///
/// It runs each job with the writer connection, which it shares with the synchronous write
/// methods through its mutex until those move to [`SqliteStorage::write`]. Either way one
/// connection does every write, so writes never interleave or meet `SQLITE_BUSY` from each
/// other. A job that panics stops the thread; later writes then fail.
struct Writer {
    /// The queue's only sender. Dropping it lets the thread finish the queued jobs and stop.
    jobs: Option<mpsc::Sender<WriteJob>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Writer {
    fn start(conn: Arc<Mutex<Connection>>) -> Result<Self, JiraError> {
        let (jobs, mut queue) = mpsc::channel::<WriteJob>(WRITE_QUEUE);
        let thread = std::thread::Builder::new()
            .name("rusty-jira-db-writer".to_owned())
            .spawn(move || {
                while let Some(job) = queue.blocking_recv() {
                    // A poisoned connection stops the writer, as it stops synchronous writes.
                    let Ok(mut conn) = conn.lock() else {
                        break;
                    };
                    job(&mut conn);
                }
            })
            .map_err(|e| JiraError::Storage(format!("start the database writer: {e}")))?;
        Ok(Self {
            jobs: Some(jobs),
            thread: Some(thread),
        })
    }

    /// Queues `job`, waiting without a thread while the queue is full.
    async fn queue(&self, job: WriteJob) -> Result<(), JiraError> {
        let jobs = self.jobs.as_ref().ok_or_else(writer_stopped)?;
        jobs.send(job).await.map_err(|_| writer_stopped())
    }
}

impl Drop for Writer {
    /// Closes the queue and waits for the thread to finish the queued jobs and stop, so the
    /// writer connection is no longer in use when the storage closes it. A job that drops the
    /// last handle runs on the thread itself, which then stops once that job ends.
    fn drop(&mut self) {
        self.jobs.take();
        if let Some(thread) = self.thread.take()
            && thread.thread().id() != std::thread::current().id()
        {
            // A thread that panicked has stopped all the same.
            let _ = thread.join();
        }
    }
}

fn writer_stopped() -> JiraError {
    JiraError::Storage("the database writer has stopped".to_owned())
}

/// A connection checked out of a [`ReadPool`]. It goes back to the pool when dropped, even
/// if the read panicked.
struct PooledReader<'a> {
    pool: &'a ReadPool,
    /// Always `Some` until the reader is dropped.
    conn: Option<Connection>,
}

impl PooledReader<'_> {
    fn connection(&mut self) -> Result<&mut Connection, JiraError> {
        self.conn
            .as_mut()
            .ok_or_else(|| JiraError::Storage("the reader was already returned".to_owned()))
    }
}

impl Drop for PooledReader<'_> {
    fn drop(&mut self) {
        if let Some(conn) = self.conn.take() {
            self.pool.lock().idle.push(conn);
            self.pool.changed.notify_all();
        }
    }
}

/// The local cache database. Clones share one database, its connections and, for a file
/// database, its instance lock. Dropping the last clone finishes the queued writes, joins
/// the writer thread and closes the connections, then releases the lock. An async read that
/// was dropped but is still stopping holds a clone of its own, so the storage then closes
/// when that read ends (ADR-011).
#[derive(Clone)]
pub struct SqliteStorage {
    inner: Arc<StorageInner>,
}

/// What every clone of a [`SqliteStorage`] shares.
struct StorageInner {
    /// The thread that runs async writes. Declared first, so that it is stopped and joined
    /// before the connections close and the instance lock is released.
    writer: Writer,
    /// The connection that writes, and reads that are part of a write.
    conn: Arc<Mutex<Connection>>,
    /// The read-only connections that reads use.
    readers: ReadPool,
    /// Where the database lives, so another connection to it can be opened.
    location: DatabaseLocation,
    /// The locked [`INSTANCE_LOCK_FILE`] of a file database, released when the storage is
    /// dropped. Declared after the connections, so they close before the lock is released.
    _instance_lock: Option<std::fs::File>,
}

impl SqliteStorage {
    /// Opens (creating if needed) the cache database at `path`. On Unix the directory that
    /// holds it is made readable only by the user (0700) and the database and its `-wal` and
    /// `-shm` files only by the user (0600), tightening them if they already exist.
    ///
    /// Only one storage at a time, in this process or another, may hold a data directory
    /// (ADR-010). Before it touches the database it locks [`INSTANCE_LOCK_FILE`] in the same
    /// directory, and fails with [`JiraError::AlreadyRunning`] if another holds that lock. The
    /// lock lasts until the last clone of the storage is dropped, or the process ends.
    pub fn open_file(path: impl AsRef<Path>) -> Result<Self, JiraError> {
        let path = path.as_ref();
        let data_dir = match path.parent().filter(|p| !p.as_os_str().is_empty()) {
            Some(parent) => {
                create_private_dir(parent)?;
                parent
            }
            None => Path::new("."),
        };
        let instance_lock = lock_data_dir(data_dir)?;
        // SQLite gives the `-wal` and `-shm` files it creates the database file's mode.
        create_private_file(path)?;
        let storage = Self::initialize(
            DatabaseLocation::File(path.to_path_buf()),
            Some(instance_lock),
        )?;
        for suffix in ["-wal", "-shm"] {
            let mut companion = path.as_os_str().to_owned();
            companion.push(suffix);
            restrict_existing_file(Path::new(&companion))?;
        }
        Ok(storage)
    }

    /// Opens a new, empty in-memory database of its own, named uniquely so that further
    /// connections to it can be opened (ADR-011). It is freed when its last connection closes.
    pub fn open_in_memory() -> Result<Self, JiraError> {
        Self::initialize(DatabaseLocation::new_memory(), None)
    }

    fn initialize(
        location: DatabaseLocation,
        instance_lock: Option<std::fs::File>,
    ) -> Result<Self, JiraError> {
        let mut conn = location.open_connection()?;
        migrate(&mut conn)?;
        let readers = ReadPool::open(&location)?;
        let conn = Arc::new(Mutex::new(conn));
        Ok(Self {
            inner: Arc::new(StorageInner {
                writer: Writer::start(Arc::clone(&conn))?,
                conn,
                readers,
                location,
                _instance_lock: instance_lock,
            }),
        })
    }

    fn lock_conn(&self) -> Result<std::sync::MutexGuard<'_, Connection>, JiraError> {
        self.inner
            .conn
            .lock()
            .map_err(|_| JiraError::Storage("sqlite mutex poisoned".to_owned()))
    }

    /// Runs `read` on a pooled read-only connection (ADR-011), waiting on this thread while
    /// every reader is in use, in one read transaction (see [`read_in_transaction`]).
    ///
    /// This is the synchronous path, until its callers move to [`Self::read`]. It shares the
    /// pool's connections with async reads but takes none of their permits, so a sync read
    /// never waits behind async reads queued for a permit; it waits only for a connection.
    fn with_reader<T>(
        &self,
        read: impl FnOnce(&Connection) -> Result<T, JiraError>,
    ) -> Result<T, JiraError> {
        let mut reader = self.inner.readers.checkout();
        read_in_transaction(reader.connection()?, read)
    }

    /// Runs `read` on a pooled read-only connection, in one read transaction, without
    /// holding an async worker (ADR-011).
    ///
    /// It first waits, in arrival order and without a thread, for one of the pool's
    /// [`READERS`] permits, then runs on Tokio's blocking pool. The permit moves into the
    /// blocking job and is released only once the connection is back in the pool.
    ///
    /// Dropping the returned future cancels the read. While it waits for a permit nothing has
    /// started. Once it is running, its statement is interrupted and the read ends with
    /// [`JiraError::Cancelled`], which no caller sees; its connection goes back unaffected.
    pub async fn read<T, F>(&self, read: F) -> Result<T, JiraError>
    where
        T: Send + 'static,
        F: FnOnce(&Connection) -> Result<T, JiraError> + Send + 'static,
    {
        let permit = Arc::clone(&self.inner.readers.permits)
            .acquire_owned()
            .await
            .map_err(|_| JiraError::Storage("the read pool is closed".to_owned()))?;
        let slot = Arc::new(Mutex::new(ReadCancel::default()));
        let _interrupt = InterruptOnDrop(Arc::clone(&slot));
        // The job holds a handle, so the storage cannot close while a read it has stopped
        // waiting for is still running.
        let storage = self.clone();
        tokio::task::spawn_blocking(move || {
            // Dropped after the job's connection is back in the pool.
            let _permit = permit;
            storage.inner.readers.run_cancellable(&slot, read)
        })
        .await
        // The join error is not shown: a panic message could carry anything.
        .unwrap_or_else(|_| {
            Err(JiraError::Storage(
                "the read stopped before it finished".to_owned(),
            ))
        })
    }

    /// Runs `write` on the writer thread, in one `BEGIN IMMEDIATE` transaction that commits
    /// if it succeeds and rolls back if it fails, without holding an async worker (ADR-011).
    ///
    /// Writes run one at a time, in the order they were queued. While the queue is full the
    /// caller waits, without a thread, to queue this one. Once queued, a write is never
    /// cancelled: if the returned future is dropped, the write still runs and its result is
    /// dropped. If the writer thread has stopped, the write fails with
    /// [`JiraError::Storage`].
    pub async fn write<T, F>(&self, write: F) -> Result<T, JiraError>
    where
        T: Send + 'static,
        F: FnOnce(&Transaction<'_>) -> Result<T, JiraError> + Send + 'static,
    {
        let (reply, answer) = oneshot::channel();
        self.inner
            .writer
            .queue(Box::new(move |conn: &mut Connection| {
                // A caller that has gone no longer wants the result.
                let _ = reply.send(write_in_transaction(conn, write));
            }))
            .await?;
        answer.await.map_err(|_| writer_stopped())?
    }

    /// Runs `write` as [`Self::write`] does, and when it reports that it removed content,
    /// scrubs that content from the database files (see [`Self::scrub_purged_content`]) in the
    /// same writer job, straight after the commit (ADR-008, ADR-011).
    ///
    /// The scrub therefore runs even if the caller has gone by then, as when the UI aborts a
    /// superseded load or a sync is dropped: like any queued write, the job is never
    /// cancelled. A failure whose caller has gone is logged, with the error only. The scrub
    /// waits for running reads, which never wait for the writer, so it cannot deadlock.
    async fn write_and_scrub<T, F>(&self, what: &'static str, write: F) -> Result<T, JiraError>
    where
        T: Send + 'static,
        F: FnOnce(&Transaction<'_>) -> Result<(T, bool), JiraError> + Send + 'static,
    {
        let (reply, answer) = oneshot::channel();
        let storage = self.clone();
        self.inner
            .writer
            .queue(Box::new(move |conn: &mut Connection| {
                let done = write_in_transaction(conn, write).and_then(|(out, removed)| {
                    if removed {
                        storage.scrub_purged_content(conn)?;
                    }
                    Ok(out)
                });
                if let Err(Err(e)) = reply.send(done) {
                    warn!(error = %e, "{what} failed after its caller had gone");
                }
            }))
            .await?;
        answer.await.map_err(|_| writer_stopped())?
    }

    // -------------------------------------------------------------------------
    // Accounts & Sites
    // -------------------------------------------------------------------------

    /// Stores `site`, or updates the stored one's details and cache settings, keeping when it
    /// was created and last used.
    pub async fn upsert_account_site(&self, site: AccountSite) -> Result<(), JiraError> {
        self.write(move |tx| write_account_site(tx, &site)).await
    }

    /// [`Self::upsert_account_site`], blocking the calling thread, for callers that have not
    /// moved to the async entry points yet (ADR-011).
    pub fn blocking_upsert_account_site(&self, site: &AccountSite) -> Result<(), JiraError> {
        write_account_site(&*self.lock_conn()?, site)
    }

    /// Records that the site `tenant` was signed in to at `at`, so startup restores the most
    /// recently used site ([`Self::sites_by_last_use`]).
    pub async fn mark_site_used(
        &self,
        tenant: TenantKey,
        at: DateTime<Utc>,
    ) -> Result<(), JiraError> {
        self.write(move |tx| write_site_used(tx, &tenant, at)).await
    }

    /// The stored sites, the most recently used first. A site never marked used (one stored
    /// before last use was recorded) counts from when it was created. A site whose stored
    /// times cannot be read comes after every other site, since when it was used is unknown.
    pub async fn sites_by_last_use(&self) -> Result<Vec<AccountSite>, JiraError> {
        self.read(read_sites_by_last_use).await
    }

    /// The stored sites, oldest created first.
    pub async fn list_account_sites(&self) -> Result<Vec<AccountSite>, JiraError> {
        self.read(read_sites_by_creation).await
    }

    /// [`Self::list_account_sites`], blocking the calling thread, for callers that have not
    /// moved to the async entry points yet (ADR-011).
    pub fn blocking_list_account_sites(&self) -> Result<Vec<AccountSite>, JiraError> {
        self.with_reader(read_sites_by_creation)
    }

    // -------------------------------------------------------------------------
    // Projects
    // -------------------------------------------------------------------------

    /// Caches the listed `projects`, keeping each one's favourite mark, in one transaction.
    /// Under `Disabled` nothing is stored.
    pub async fn upsert_projects(
        &self,
        tenant: TenantKey,
        policy: CachePolicy,
        projects: Vec<Project>,
    ) -> Result<(), JiraError> {
        if policy == CachePolicy::Disabled {
            return Ok(());
        }
        self.write(move |tx| write_projects(tx, &tenant, policy, &projects))
            .await
    }

    /// [`Self::upsert_projects`], blocking the calling thread, for callers that have not moved
    /// to the async entry points yet (ADR-011).
    pub fn blocking_upsert_projects(
        &self,
        tenant: &TenantKey,
        policy: CachePolicy,
        projects: &[Project],
    ) -> Result<(), JiraError> {
        if policy == CachePolicy::Disabled {
            return Ok(());
        }
        let mut conn = self.lock_conn()?;
        let tx = begin_write(&mut conn).map_err(|e| JiraError::Storage(e.to_string()))?;
        write_projects(&tx, tenant, policy, projects)?;
        tx.commit().map_err(|e| JiraError::Storage(e.to_string()))?;
        Ok(())
    }

    /// Marks the tenant's project `project_key` favourite, or not.
    pub async fn set_project_favourite(
        &self,
        tenant: TenantKey,
        project_key: ProjectKey,
        favourite: bool,
    ) -> Result<(), JiraError> {
        self.write(move |tx| write_project_favourite(tx, &tenant, &project_key, favourite))
            .await
    }

    /// [`Self::set_project_favourite`], blocking the calling thread, for callers that have not
    /// moved to the async entry points yet (ADR-011).
    pub fn blocking_set_project_favourite(
        &self,
        tenant: &TenantKey,
        project_key: &ProjectKey,
        favourite: bool,
    ) -> Result<(), JiraError> {
        write_project_favourite(&*self.lock_conn()?, tenant, project_key, favourite)
    }

    /// The tenant's cached projects, favourites first, then by name.
    pub async fn list_projects(&self, tenant: TenantKey) -> Result<Vec<Project>, JiraError> {
        self.read(move |conn| read_projects(conn, &tenant)).await
    }

    /// [`Self::list_projects`], blocking the calling thread, for callers that have not moved
    /// to the async entry points yet (ADR-011).
    pub fn blocking_list_projects(&self, tenant: &TenantKey) -> Result<Vec<Project>, JiraError> {
        self.with_reader(|conn| read_projects(conn, tenant))
    }

    // -------------------------------------------------------------------------
    // Issues + Transactional FTS5 Indexing
    // -------------------------------------------------------------------------

    /// Caches `issues` with their search entries, in one transaction (ADR-004). Under
    /// `Disabled` nothing is stored. When a cached issue held a key Jira has since given to
    /// another, it is dropped, and the removed content is then scrubbed from the database
    /// files, as after any eviction (ADR-008).
    ///
    /// The scrub runs in the same writer job, straight after the commit, so it happens even
    /// if the caller has gone by then, as when the UI aborts a superseded list load (see
    /// [`Self::write_and_scrub`]).
    pub async fn upsert_issues(
        &self,
        tenant: TenantKey,
        policy: CachePolicy,
        issues: Vec<Issue>,
    ) -> Result<(), JiraError> {
        if policy == CachePolicy::Disabled || issues.is_empty() {
            return Ok(());
        }
        self.write_and_scrub("caching issues", move |tx| {
            let dropped_stale = write_issues(tx, &tenant, policy, &issues)?;
            Ok(((), dropped_stale))
        })
        .await
    }

    /// [`Self::upsert_issues`], blocking the calling thread, for callers that have not moved
    /// to the async entry points yet (ADR-011).
    pub fn blocking_upsert_issues(
        &self,
        tenant: &TenantKey,
        policy: CachePolicy,
        issues: &[Issue],
    ) -> Result<(), JiraError> {
        if policy == CachePolicy::Disabled || issues.is_empty() {
            return Ok(());
        }
        let mut conn = self.lock_conn()?;
        let tx = begin_write(&mut conn).map_err(|e| JiraError::Storage(e.to_string()))?;
        let dropped_stale = write_issues(&tx, tenant, policy, issues)?;
        tx.commit().map_err(|e| JiraError::Storage(e.to_string()))?;
        // A dropped stale key holder is an eviction, so its content is scrubbed (ADR-008).
        if dropped_stale {
            self.scrub_purged_content(&conn)?;
        }
        Ok(())
    }

    /// The tenant's cached issue `key`, matched without regard to case.
    pub async fn get_issue_by_key(
        &self,
        tenant: TenantKey,
        key: IssueKey,
    ) -> Result<Option<Issue>, JiraError> {
        self.read(move |conn| read_issue_by_key(conn, &tenant, &key))
            .await
    }

    /// [`Self::get_issue_by_key`], blocking the calling thread, for callers that have not moved
    /// to the async entry points yet (ADR-011).
    pub fn blocking_get_issue_by_key(
        &self,
        tenant: &TenantKey,
        key: &IssueKey,
    ) -> Result<Option<Issue>, JiraError> {
        self.with_reader(|conn| read_issue_by_key(conn, tenant, key))
    }

    /// The cached issues among `keys`, matched without regard to case as
    /// [`Self::get_issue_by_key`] does, read in one query. Keys not in the cache are left out;
    /// the issues are in no particular order.
    pub async fn get_issues_by_keys(
        &self,
        tenant: TenantKey,
        keys: Vec<IssueKey>,
    ) -> Result<Vec<Issue>, JiraError> {
        self.read(move |conn| read_issues_by_keys(conn, &tenant, &keys))
            .await
    }

    /// [`Self::get_issues_by_keys`], blocking the calling thread, for callers that have not
    /// moved to the async entry points yet (ADR-011).
    pub fn blocking_get_issues_by_keys(
        &self,
        tenant: &TenantKey,
        keys: &[IssueKey],
    ) -> Result<Vec<Issue>, JiraError> {
        self.with_reader(|conn| read_issues_by_keys(conn, tenant, keys))
    }

    pub fn get_issue_by_id(
        &self,
        tenant: &TenantKey,
        id: &IssueId,
    ) -> Result<Option<Issue>, JiraError> {
        self.with_reader(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT site_id, issue_id, issue_key, project_id, project_key, summary,
                            description_adf_json, status_id, status_name, status_category,
                            issue_type_json, priority_json, assignee_json, reporter_json,
                            labels_json, parent_key, due_date, created_at, updated_at, fetched_at,
                            custom_fields_json, links_json, comment_count, capabilities_json,
                            fix_versions_json
                     FROM issues
                     WHERE account_id = ?1 AND site_id = ?2 AND issue_id = ?3",
                )
                .map_err(|e| JiraError::Storage(e.to_string()))?;
            stmt.query_row(
                params![
                    tenant.account_id.as_str(),
                    tenant.site_id.as_str(),
                    id.as_str()
                ],
                row_to_issue,
            )
            .optional()
            .map_err(|e| JiraError::Storage(e.to_string()))
        })
    }

    /// The tenant's cached issues, optionally only one project's or one assignee's, most
    /// recently updated first.
    pub async fn list_issues(
        &self,
        tenant: TenantKey,
        project_key: Option<ProjectKey>,
        assignee_account_id: Option<UserAccountId>,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<Issue>, JiraError> {
        self.read(move |conn| {
            read_issues(
                conn,
                &tenant,
                project_key.as_ref(),
                assignee_account_id.as_ref(),
                limit,
                offset,
            )
        })
        .await
    }

    /// [`Self::list_issues`], blocking the calling thread, for callers that have not moved
    /// to the async entry points yet (ADR-011).
    pub fn blocking_list_issues(
        &self,
        tenant: &TenantKey,
        project_key: Option<&ProjectKey>,
        assignee_account_id: Option<&UserAccountId>,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<Issue>, JiraError> {
        self.with_reader(|conn| {
            read_issues(
                conn,
                tenant,
                project_key,
                assignee_account_id,
                limit,
                offset,
            )
        })
    }

    /// Lists cached issues matching `query`, sorted as it asks, for offline issue lists.
    ///
    /// Every filter is applied in SQL before `LIMIT`. Key order is numeric within a project
    /// (`ARCH-99` before `ARCH-100`), and date sorts break ties by key ascending, as the online
    /// `ORDER BY …, key ASC` does. The cache holds no Jira rank for priority or status, so those
    /// sorts are refused with [`JiraError::Offline`] rather than replaced by another order.
    pub async fn query_cached_issues(
        &self,
        tenant: TenantKey,
        query: CachedIssueQuery,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<Issue>, JiraError> {
        self.read(move |conn| read_cached_issues(conn, &tenant, &query, limit, offset))
            .await
    }

    /// [`Self::query_cached_issues`], blocking the calling thread, for callers that have not
    /// moved to the async entry points yet (ADR-011).
    pub fn blocking_query_cached_issues(
        &self,
        tenant: &TenantKey,
        query: &CachedIssueQuery,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<Issue>, JiraError> {
        self.with_reader(|conn| read_cached_issues(conn, tenant, query, limit, offset))
    }

    /// Evicts issues in a project that are no longer present in a COMPLETE server membership
    /// scan, with their comments, search entries, recents and favourites, in one transaction
    /// that keeps `search_documents` and `search_fts` in step. Drafts are kept: they hold the
    /// user's unsent text, and reappear if the issue returns. When anything was evicted, the
    /// removed content is then scrubbed from the database files (see
    /// [`Self::scrub_purged_content`]), in the same writer job, so the scrub runs even if the
    /// caller has gone by then (see [`Self::write_and_scrub`]).
    pub async fn reconcile_project_membership(
        &self,
        tenant: TenantKey,
        project_key: ProjectKey,
        live_issue_ids: HashSet<IssueId>,
    ) -> Result<usize, JiraError> {
        self.write_and_scrub("evicting issues", move |tx| {
            let evicted = evict_issues_missing_from(tx, &tenant, &project_key, &live_issue_ids)?;
            Ok((evicted, evicted > 0))
        })
        .await
    }

    /// [`Self::reconcile_project_membership`], blocking the calling thread, for callers that
    /// have not moved to the async entry points yet (ADR-011).
    pub fn blocking_reconcile_project_membership(
        &self,
        tenant: &TenantKey,
        project_key: &ProjectKey,
        live_issue_ids: &HashSet<IssueId>,
    ) -> Result<usize, JiraError> {
        let mut conn = self.lock_conn()?;
        let tx = begin_write(&mut conn).map_err(|e| JiraError::Storage(e.to_string()))?;
        let evicted = evict_issues_missing_from(&tx, tenant, project_key, live_issue_ids)?;
        tx.commit().map_err(|e| JiraError::Storage(e.to_string()))?;
        if evicted > 0 {
            self.scrub_purged_content(&conn)?;
        }
        Ok(evicted)
    }

    /// Evicts the cached projects of `tenant` that are absent from `listed`, which must be a
    /// COMPLETE project listing: a failed or partial listing proves nothing about the
    /// projects it lacks. Projects are matched by their stable ID. Each evicted project's
    /// issues, comments, search entries, sync record, recents and favourites go with it in
    /// one transaction, unless a listed project now holds its key, in which case they belong
    /// to that project and stay. Drafts are kept (see
    /// [`Self::blocking_reconcile_project_membership`]). Returns the number of projects evicted; when
    /// any were, the removed content is then scrubbed from the database files.
    /// The eviction and its scrub run in one writer job, so the scrub runs even if the caller
    /// has gone by then (see [`Self::write_and_scrub`]).
    pub async fn evict_projects_missing_from(
        &self,
        tenant: TenantKey,
        listed: Vec<Project>,
    ) -> Result<usize, JiraError> {
        self.write_and_scrub("evicting projects", move |tx| {
            let evicted = evict_projects_missing_from(tx, &tenant, &listed)?;
            Ok((evicted, evicted > 0))
        })
        .await
    }

    /// [`Self::evict_projects_missing_from`], blocking the calling thread, for callers that
    /// have not moved to the async entry points yet (ADR-011).
    pub fn blocking_evict_projects_missing_from(
        &self,
        tenant: &TenantKey,
        listed: &[Project],
    ) -> Result<usize, JiraError> {
        let mut conn = self.lock_conn()?;
        let tx = begin_write(&mut conn).map_err(|e| JiraError::Storage(e.to_string()))?;
        let evicted = evict_projects_missing_from(&tx, tenant, listed)?;
        tx.commit().map_err(|e| JiraError::Storage(e.to_string()))?;
        if evicted > 0 {
            self.scrub_purged_content(&conn)?;
        }
        Ok(evicted)
    }

    /// Records when a complete membership scan of `scope` last reconciled the cache. Only
    /// an existing sync record is updated: this never creates one.
    pub async fn record_reconciled_at(
        &self,
        tenant: TenantKey,
        scope: String,
        at: DateTime<Utc>,
    ) -> Result<(), JiraError> {
        self.write(move |tx| write_reconciled_at(tx, &tenant, &scope, at))
            .await
    }

    /// [`Self::record_reconciled_at`], blocking the calling thread, for callers that have not
    /// moved to the async entry points yet (ADR-011).
    pub fn blocking_record_reconciled_at(
        &self,
        tenant: &TenantKey,
        scope: &str,
        at: DateTime<Utc>,
    ) -> Result<(), JiraError> {
        write_reconciled_at(&*self.lock_conn()?, tenant, scope, at)
    }

    /// When a complete membership scan of `scope` last reconciled the cache, if ever.
    pub async fn last_reconciled_at(
        &self,
        tenant: TenantKey,
        scope: String,
    ) -> Result<Option<DateTime<Utc>>, JiraError> {
        self.read(move |conn| read_reconciled_at(conn, &tenant, &scope))
            .await
    }

    /// [`Self::last_reconciled_at`], blocking the calling thread, for callers that have not
    /// moved to the async entry points yet (ADR-011).
    pub fn blocking_last_reconciled_at(
        &self,
        tenant: &TenantKey,
        scope: &str,
    ) -> Result<Option<DateTime<Utc>>, JiraError> {
        self.with_reader(|conn| read_reconciled_at(conn, tenant, scope))
    }

    // -------------------------------------------------------------------------
    // Comments + Transactional FTS5 Indexing
    // -------------------------------------------------------------------------

    /// Replaces the cached comments for an issue when a full comment scan completes,
    /// ensuring deleted server comments are evicted from both `comments` and `search_fts`.
    /// Under `MetadataOnly` nothing is stored, but comments cached under a fuller policy
    /// are still evicted. Under `Disabled` nothing is written.
    pub async fn replace_issue_comments(
        &self,
        tenant: TenantKey,
        policy: CachePolicy,
        issue_id: IssueId,
        issue_key: IssueKey,
        project_key: ProjectKey,
        comments: Vec<Comment>,
    ) -> Result<(), JiraError> {
        if policy == CachePolicy::Disabled {
            return Ok(());
        }
        self.write(move |tx| {
            write_issue_comments(
                tx,
                &tenant,
                policy,
                &issue_id,
                &issue_key,
                &project_key,
                &comments,
            )
        })
        .await
    }

    /// [`Self::replace_issue_comments`], blocking the calling thread, for callers that have
    /// not moved to the async entry points yet (ADR-011).
    pub fn blocking_replace_issue_comments(
        &self,
        tenant: &TenantKey,
        policy: CachePolicy,
        issue_id: &IssueId,
        issue_key: &IssueKey,
        project_key: &ProjectKey,
        comments: &[Comment],
    ) -> Result<(), JiraError> {
        if policy == CachePolicy::Disabled {
            return Ok(());
        }
        let mut conn = self.lock_conn()?;
        let tx = begin_write(&mut conn).map_err(|e| JiraError::Storage(e.to_string()))?;
        write_issue_comments(
            &tx,
            tenant,
            policy,
            issue_id,
            issue_key,
            project_key,
            comments,
        )?;
        tx.commit().map_err(|e| JiraError::Storage(e.to_string()))?;
        Ok(())
    }

    /// Caches `comment`, which Jira has confirmed, with its search entry, in one transaction.
    /// Under `MetadataOnly` it stores nothing, and removes any copy cached under a fuller
    /// policy. Under `Disabled` nothing is written.
    pub async fn upsert_comment(
        &self,
        tenant: TenantKey,
        policy: CachePolicy,
        issue_key: IssueKey,
        project_key: ProjectKey,
        comment: Comment,
    ) -> Result<(), JiraError> {
        if policy == CachePolicy::Disabled {
            return Ok(());
        }
        self.write(move |tx| write_comment(tx, &tenant, policy, &issue_key, &project_key, &comment))
            .await
    }

    /// [`Self::upsert_comment`], blocking the calling thread, for callers that have not moved
    /// to the async entry points yet (ADR-011).
    pub fn blocking_upsert_comment(
        &self,
        tenant: &TenantKey,
        policy: CachePolicy,
        issue_key: &IssueKey,
        project_key: &ProjectKey,
        comment: &Comment,
    ) -> Result<(), JiraError> {
        if policy == CachePolicy::Disabled {
            return Ok(());
        }
        let mut conn = self.lock_conn()?;
        let tx = begin_write(&mut conn).map_err(|e| JiraError::Storage(e.to_string()))?;
        write_comment(&tx, tenant, policy, issue_key, project_key, comment)?;
        tx.commit().map_err(|e| JiraError::Storage(e.to_string()))?;
        Ok(())
    }

    /// The comments cached for the tenant's issue `issue_id`, oldest first.
    pub async fn list_comments(
        &self,
        tenant: TenantKey,
        issue_id: IssueId,
    ) -> Result<Vec<Comment>, JiraError> {
        self.read(move |conn| read_comments(conn, &tenant, &issue_id))
            .await
    }

    /// [`Self::list_comments`], blocking the calling thread, for callers that have not moved
    /// to the async entry points yet (ADR-011).
    pub fn blocking_list_comments(
        &self,
        tenant: &TenantKey,
        issue_id: &IssueId,
    ) -> Result<Vec<Comment>, JiraError> {
        self.with_reader(|conn| read_comments(conn, tenant, issue_id))
    }

    // -------------------------------------------------------------------------
    // Search Queries (FTS5 BM25 + Bounded Literal Substring + Quick Lookup)
    // -------------------------------------------------------------------------

    pub fn search_fts(
        &self,
        tenant: &TenantKey,
        fts_match_expr: &str,
        filter: &SearchFilter,
        raw_limit: usize,
    ) -> Result<Vec<RawSearchMatch>, JiraError> {
        self.with_reader(|conn| {
            let mut sql = String::from(
                "SELECT d.issue_id, d.issue_key, d.project_key, i.summary, i.status_name, i.status_category,
                        i.updated_at, d.source_type, d.source_id, d.author, d.updated_at,
                        snippet(search_fts, 0, '«', '»', '…', 20),
                        bm25(search_fts)
                 FROM search_fts
                 JOIN search_documents d ON d.doc_id = search_fts.rowid
                 JOIN issues i ON i.account_id = d.account_id AND i.site_id = d.site_id AND i.issue_id = d.issue_id
                 WHERE search_fts MATCH ?1
                   AND d.account_id = ?2
                   AND d.site_id = ?3",
            );

            let mut values: Vec<rusqlite::types::Value> = vec![
                fts_match_expr.to_owned().into(),
                tenant.account_id.as_str().to_owned().into(),
                tenant.site_id.as_str().to_owned().into(),
            ];

            append_search_filters(&mut sql, &mut values, filter);

            values.push((raw_limit as i64).into());
            sql.push_str(&format!(
                " ORDER BY bm25(search_fts) ASC LIMIT ?{}",
                values.len()
            ));

            let mut stmt = conn
                .prepare(&sql)
                .map_err(|e| JiraError::Storage(format!("prepare fts query: {e}")))?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(values.iter()), row_to_raw_match)
                .map_err(|e| JiraError::Storage(format!("execute fts query: {e}")))?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(|e| JiraError::Storage(e.to_string()))
        })
    }

    /// Bounded literal case-insensitive substring search across local search documents
    /// for technical identifiers that contain arbitrary punctuation.
    pub fn search_literal(
        &self,
        tenant: &TenantKey,
        needle: &str,
        filter: &SearchFilter,
        raw_limit: usize,
    ) -> Result<Vec<RawSearchMatch>, JiraError> {
        self.with_reader(|conn| {
            let mut sql = String::from(
                "SELECT d.issue_id, d.issue_key, d.project_key, i.summary, i.status_name, i.status_category,
                        i.updated_at, d.source_type, d.source_id, d.author, d.updated_at,
                        d.extracted_text,
                        0.0
                 FROM search_documents d
                 JOIN issues i ON i.account_id = d.account_id AND i.site_id = d.site_id AND i.issue_id = d.issue_id
                 WHERE d.account_id = ?1
                   AND d.site_id = ?2
                   AND instr(rj_casefold(d.extracted_text), ?3) > 0",
            );

            let mut values: Vec<rusqlite::types::Value> = vec![
                tenant.account_id.as_str().to_owned().into(),
                tenant.site_id.as_str().to_owned().into(),
                fold_case(needle).into(),
            ];

            append_search_filters(&mut sql, &mut values, filter);

            values.push((raw_limit as i64).into());
            sql.push_str(&format!(
                " ORDER BY i.updated_at DESC LIMIT ?{}",
                values.len()
            ));

            let mut stmt = conn
                .prepare(&sql)
                .map_err(|e| JiraError::Storage(format!("prepare literal query: {e}")))?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(values.iter()), |row| {
                    let mut m = row_to_raw_match(row)?;
                    m.snippet = build_literal_excerpt(&m.snippet, needle, 140);
                    Ok(m)
                })
                .map_err(|e| JiraError::Storage(format!("execute literal query: {e}")))?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(|e| JiraError::Storage(e.to_string()))
        })
    }

    /// One page of a local search, ranked by issue.
    ///
    /// Each matching document is scored with its field boost (see `score_sql`) before
    /// anything is limited, and an issue ranks by its best document. An issue whose key
    /// equals `query_key` (ignoring case) ranks first whatever its score, so an exact key
    /// match is never pushed off the page by better text matches. `include_content: false`
    /// restricts matching to keys and summaries, as `MetadataOnly` requires, before
    /// counting. `total_issues` counts every matching issue, not just this page.
    ///
    /// The page holds up to `limit` issues from `filter.offset`. Its documents come back
    /// grouped by issue in rank order, best first within each issue, with
    /// [`RawSearchMatch::score`] set.
    pub async fn search_page(
        &self,
        tenant: TenantKey,
        text: TextMatch,
        query_key: String,
        filter: SearchFilter,
        include_content: bool,
        limit: usize,
    ) -> Result<SearchPage, JiraError> {
        self.read(move |conn| {
            read_search_page(
                conn,
                &tenant,
                &text,
                &query_key,
                &filter,
                include_content,
                limit,
            )
        })
        .await
    }

    /// Up to `limit` of the tenant's cached issues whose key or summary contains `query`,
    /// ignoring case: the exact key first, then keys starting with `query`, then the rest,
    /// each most recently updated first.
    pub async fn quick_lookup_issues(
        &self,
        tenant: TenantKey,
        query: String,
        limit: usize,
    ) -> Result<Vec<Issue>, JiraError> {
        self.read(move |conn| read_quick_lookup_issues(conn, &tenant, &query, limit))
            .await
    }

    /// [`Self::quick_lookup_issues`], blocking the calling thread, for callers that have not
    /// moved to the async entry points yet (ADR-011).
    pub fn blocking_quick_lookup_issues(
        &self,
        tenant: &TenantKey,
        query: &str,
        limit: usize,
    ) -> Result<Vec<Issue>, JiraError> {
        self.with_reader(|conn| read_quick_lookup_issues(conn, tenant, query, limit))
    }

    // -------------------------------------------------------------------------
    // Sync State & Index Coverage
    // -------------------------------------------------------------------------

    /// Stores the checkpoint `state` of its scope, replacing the one stored before. The time
    /// of the last reconcile is kept.
    pub async fn upsert_sync_state(
        &self,
        tenant: TenantKey,
        state: SyncState,
    ) -> Result<(), JiraError> {
        self.write(move |tx| write_sync_state(tx, &tenant, &state))
            .await
    }

    /// [`Self::upsert_sync_state`], blocking the calling thread, for callers that have not
    /// moved to the async entry points yet (ADR-011).
    pub fn blocking_upsert_sync_state(
        &self,
        tenant: &TenantKey,
        state: &SyncState,
    ) -> Result<(), JiraError> {
        write_sync_state(&*self.lock_conn()?, tenant, state)
    }

    /// The checkpoint of `scope`, if one is stored.
    pub async fn get_sync_state(
        &self,
        tenant: TenantKey,
        scope: String,
    ) -> Result<Option<SyncState>, JiraError> {
        self.read(move |conn| read_sync_state(conn, &tenant, &scope))
            .await
    }

    /// [`Self::get_sync_state`], blocking the calling thread, for callers that have not moved
    /// to the async entry points yet (ADR-011).
    pub fn blocking_get_sync_state(
        &self,
        tenant: &TenantKey,
        scope: &str,
    ) -> Result<Option<SyncState>, JiraError> {
        self.with_reader(|conn| read_sync_state(conn, tenant, scope))
    }

    /// Clears every sync checkpoint and comment-coverage claim of `tenant`, so the next sync
    /// of each project is a full scan. Used when the cache policy is raised: a scan under a
    /// lower policy did not store what the higher one keeps, and an incremental scan from its
    /// watermark would never fetch it for issues that have not changed since.
    pub async fn reset_sync_checkpoints(&self, tenant: TenantKey) -> Result<(), JiraError> {
        self.write(move |tx| reset_sync_checkpoints(tx, &tenant))
            .await
    }

    /// [`Self::reset_sync_checkpoints`], blocking the calling thread, for callers that have not
    /// moved to the async entry points yet (ADR-011).
    pub fn blocking_reset_sync_checkpoints(&self, tenant: &TenantKey) -> Result<(), JiraError> {
        reset_sync_checkpoints(&*self.lock_conn()?, tenant)
    }

    /// Counts the cached issues and comments of one project, as `(issues, comments)`.
    pub async fn project_index_counts(
        &self,
        tenant: TenantKey,
        project_key: ProjectKey,
    ) -> Result<(u64, u64), JiraError> {
        self.read(move |conn| read_project_index_counts(conn, &tenant, &project_key))
            .await
    }

    /// [`Self::project_index_counts`], blocking the calling thread, for callers that have not
    /// moved to the async entry points yet (ADR-011).
    pub fn blocking_project_index_counts(
        &self,
        tenant: &TenantKey,
        project_key: &ProjectKey,
    ) -> Result<(u64, u64), JiraError> {
        self.with_reader(|conn| read_project_index_counts(conn, tenant, project_key))
    }

    /// What the tenant's cache and search index hold under `policy`: how many issues and
    /// comments, which projects, each project's comment coverage and when it last synced.
    pub async fn index_coverage(
        &self,
        tenant: TenantKey,
        policy: CachePolicy,
    ) -> Result<IndexCoverage, JiraError> {
        self.read(move |conn| read_index_coverage(conn, &tenant, policy))
            .await
    }

    /// [`Self::index_coverage`], blocking the calling thread, for callers that have not moved
    /// to the async entry points yet (ADR-011).
    pub fn blocking_index_coverage(
        &self,
        tenant: &TenantKey,
        policy: CachePolicy,
    ) -> Result<IndexCoverage, JiraError> {
        self.with_reader(|conn| read_index_coverage(conn, tenant, policy))
    }

    // -------------------------------------------------------------------------
    // Saved Views, Drafts, Favourites, Recents, Preferences
    // -------------------------------------------------------------------------

    /// Stores the tenant's saved `view`, replacing the one with its ID, if any.
    pub async fn save_view(&self, tenant: TenantKey, view: SavedView) -> Result<(), JiraError> {
        self.write(move |tx| write_saved_view(tx, &tenant, &view))
            .await
    }

    /// [`Self::save_view`], blocking the calling thread, for callers that have not moved to
    /// the async entry points yet (ADR-011).
    pub fn blocking_save_view(
        &self,
        tenant: &TenantKey,
        view: &SavedView,
    ) -> Result<(), JiraError> {
        write_saved_view(&*self.lock_conn()?, tenant, view)
    }

    /// The tenant's saved views, by name.
    pub async fn list_saved_views(&self, tenant: TenantKey) -> Result<Vec<SavedView>, JiraError> {
        self.read(move |conn| read_saved_views(conn, &tenant)).await
    }

    /// [`Self::list_saved_views`], blocking the calling thread, for callers that have not
    /// moved to the async entry points yet (ADR-011).
    pub fn blocking_list_saved_views(
        &self,
        tenant: &TenantKey,
    ) -> Result<Vec<SavedView>, JiraError> {
        self.with_reader(|conn| read_saved_views(conn, tenant))
    }

    /// Deletes the tenant's saved view `id`, if stored.
    pub async fn delete_saved_view(
        &self,
        tenant: TenantKey,
        id: SavedViewId,
    ) -> Result<(), JiraError> {
        self.write(move |tx| remove_saved_view(tx, &tenant, &id))
            .await
    }

    /// [`Self::delete_saved_view`], blocking the calling thread, for callers that have not
    /// moved to the async entry points yet (ADR-011).
    pub fn blocking_delete_saved_view(
        &self,
        tenant: &TenantKey,
        id: &SavedViewId,
    ) -> Result<(), JiraError> {
        remove_saved_view(&*self.lock_conn()?, tenant, id)
    }

    /// Keeps `draft`, replacing the tenant's draft with the same id. Under `Disabled` nothing
    /// is kept.
    ///
    /// Like any queued write, it runs even if the caller goes once it is queued, so a draft is
    /// not lost when the view that saved it is closed.
    pub async fn save_draft(
        &self,
        tenant: TenantKey,
        policy: CachePolicy,
        draft: Draft,
    ) -> Result<(), JiraError> {
        if policy == CachePolicy::Disabled {
            return Ok(());
        }
        self.write(move |tx| write_draft(tx, &tenant, policy, &draft))
            .await
    }

    /// [`Self::save_draft`], blocking the calling thread, for callers that have not moved to
    /// the async entry points yet (ADR-011).
    pub fn blocking_save_draft(
        &self,
        tenant: &TenantKey,
        policy: CachePolicy,
        draft: &Draft,
    ) -> Result<(), JiraError> {
        if policy == CachePolicy::Disabled {
            return Ok(());
        }
        write_draft(&*self.lock_conn()?, tenant, policy, draft)
    }

    /// The tenant's drafts kept for `issue_id`.
    pub async fn list_drafts_for_issue(
        &self,
        tenant: TenantKey,
        issue_id: IssueId,
    ) -> Result<Vec<Draft>, JiraError> {
        self.read(move |conn| read_drafts_for_issue(conn, &tenant, &issue_id))
            .await
    }

    /// [`Self::list_drafts_for_issue`], blocking the calling thread, for callers that have not
    /// moved to the async entry points yet (ADR-011).
    pub fn blocking_list_drafts_for_issue(
        &self,
        tenant: &TenantKey,
        issue_id: &IssueId,
    ) -> Result<Vec<Draft>, JiraError> {
        self.with_reader(|conn| read_drafts_for_issue(conn, tenant, issue_id))
    }

    /// Removes the tenant's draft `draft_id`, if there is one.
    pub async fn delete_draft(
        &self,
        tenant: TenantKey,
        draft_id: DraftId,
    ) -> Result<(), JiraError> {
        self.write(move |tx| remove_draft(tx, &tenant, &draft_id))
            .await
    }

    /// [`Self::delete_draft`], blocking the calling thread, for callers that have not moved to
    /// the async entry points yet (ADR-011).
    pub fn blocking_delete_draft(
        &self,
        tenant: &TenantKey,
        draft_id: &DraftId,
    ) -> Result<(), JiraError> {
        remove_draft(&*self.lock_conn()?, tenant, draft_id)
    }

    /// Stores the tenant's workspace preferences, replacing any stored before.
    pub async fn save_preferences(
        &self,
        tenant: TenantKey,
        prefs: WorkspacePreferences,
    ) -> Result<(), JiraError> {
        self.write(move |tx| write_preferences(tx, &tenant, &prefs))
            .await
    }

    /// [`Self::save_preferences`], blocking the calling thread, for callers that have not
    /// moved to the async entry points yet (ADR-011).
    pub fn blocking_save_preferences(
        &self,
        tenant: &TenantKey,
        prefs: &WorkspacePreferences,
    ) -> Result<(), JiraError> {
        write_preferences(&*self.lock_conn()?, tenant, prefs)
    }

    /// Stores `notifications`, replacing each issue's earlier one, and keeps only the newest
    /// [`NOTIFICATIONS_KEPT`], in one transaction.
    pub async fn upsert_notifications(
        &self,
        tenant: TenantKey,
        notifications: Vec<IssueNotification>,
    ) -> Result<(), JiraError> {
        self.write(move |tx| write_notifications(tx, &tenant, &notifications))
            .await
    }

    /// [`Self::upsert_notifications`], blocking the calling thread, for callers that have not
    /// moved to the async entry points yet (ADR-011).
    pub fn blocking_upsert_notifications(
        &self,
        tenant: &TenantKey,
        notifications: &[IssueNotification],
    ) -> Result<(), JiraError> {
        let mut conn = self.lock_conn()?;
        let tx = begin_write(&mut conn).map_err(|e| JiraError::Storage(e.to_string()))?;
        write_notifications(&tx, tenant, notifications)?;
        tx.commit().map_err(|e| JiraError::Storage(e.to_string()))
    }

    /// The tenant's notifications, newest change first.
    pub async fn notifications(
        &self,
        tenant: TenantKey,
    ) -> Result<Vec<IssueNotification>, JiraError> {
        self.read(move |conn| read_notifications(conn, &tenant))
            .await
    }

    /// [`Self::notifications`], blocking the calling thread, for callers that have not moved to
    /// the async entry points yet (ADR-011).
    pub fn blocking_notifications(
        &self,
        tenant: &TenantKey,
    ) -> Result<Vec<IssueNotification>, JiraError> {
        self.with_reader(|conn| read_notifications(conn, tenant))
    }

    /// Marks the notification for `key` read at `read_at`, or unread when `None`.
    pub async fn set_notification_read(
        &self,
        tenant: TenantKey,
        key: IssueKey,
        read_at: Option<DateTime<Utc>>,
    ) -> Result<(), JiraError> {
        self.write(move |tx| write_notification_read(tx, &tenant, &key, read_at))
            .await
    }

    /// [`Self::set_notification_read`], blocking the calling thread, for callers that have not
    /// moved to the async entry points yet (ADR-011).
    pub fn blocking_set_notification_read(
        &self,
        tenant: &TenantKey,
        key: &IssueKey,
        read_at: Option<DateTime<Utc>>,
    ) -> Result<(), JiraError> {
        let mut conn = self.lock_conn()?;
        let tx = begin_write(&mut conn).map_err(|e| JiraError::Storage(e.to_string()))?;
        write_notification_read(&tx, tenant, key, read_at)?;
        tx.commit().map_err(|e| JiraError::Storage(e.to_string()))
    }

    /// Marks every unread notification read at `read_at`.
    pub async fn mark_all_notifications_read(
        &self,
        tenant: TenantKey,
        read_at: DateTime<Utc>,
    ) -> Result<(), JiraError> {
        self.write(move |tx| write_all_notifications_read(tx, &tenant, read_at))
            .await
    }

    /// [`Self::mark_all_notifications_read`], blocking the calling thread, for callers that
    /// have not moved to the async entry points yet (ADR-011).
    pub fn blocking_mark_all_notifications_read(
        &self,
        tenant: &TenantKey,
        read_at: DateTime<Utc>,
    ) -> Result<(), JiraError> {
        let mut conn = self.lock_conn()?;
        let tx = begin_write(&mut conn).map_err(|e| JiraError::Storage(e.to_string()))?;
        write_all_notifications_read(&tx, tenant, read_at)?;
        tx.commit().map_err(|e| JiraError::Storage(e.to_string()))
    }

    /// How far the tenant's notification checks have got; `None` before the first.
    pub async fn notification_checkpoint(
        &self,
        tenant: TenantKey,
    ) -> Result<Option<NotificationCheckpoint>, JiraError> {
        self.read(move |conn| read_notification_checkpoint(conn, &tenant))
            .await
    }

    /// [`Self::notification_checkpoint`], blocking the calling thread, for callers that have
    /// not moved to the async entry points yet (ADR-011).
    pub fn blocking_notification_checkpoint(
        &self,
        tenant: &TenantKey,
    ) -> Result<Option<NotificationCheckpoint>, JiraError> {
        self.with_reader(|conn| read_notification_checkpoint(conn, tenant))
    }

    /// Stores how far the tenant's notification checks have got.
    pub async fn save_notification_checkpoint(
        &self,
        tenant: TenantKey,
        checkpoint: NotificationCheckpoint,
    ) -> Result<(), JiraError> {
        self.write(move |tx| write_notification_checkpoint(tx, &tenant, &checkpoint))
            .await
    }

    /// [`Self::save_notification_checkpoint`], blocking the calling thread, for callers that
    /// have not moved to the async entry points yet (ADR-011).
    pub fn blocking_save_notification_checkpoint(
        &self,
        tenant: &TenantKey,
        checkpoint: &NotificationCheckpoint,
    ) -> Result<(), JiraError> {
        write_notification_checkpoint(&*self.lock_conn()?, tenant, checkpoint)
    }

    /// The tenant's workspace preferences, or the defaults if none are stored.
    pub async fn load_preferences(
        &self,
        tenant: TenantKey,
    ) -> Result<WorkspacePreferences, JiraError> {
        self.read(move |conn| read_preferences(conn, &tenant)).await
    }

    /// [`Self::load_preferences`], blocking the calling thread, for callers that have not
    /// moved to the async entry points yet (ADR-011).
    pub fn blocking_load_preferences(
        &self,
        tenant: &TenantKey,
    ) -> Result<WorkspacePreferences, JiraError> {
        self.with_reader(|conn| read_preferences(conn, tenant))
    }

    /// Stores the optional MCP settings of one tenant (account and site), as JSON that this
    /// crate does not interpret, replacing any stored before.
    pub async fn save_mcp_settings(
        &self,
        tenant: TenantKey,
        settings_json: String,
    ) -> Result<(), JiraError> {
        self.write(move |tx| write_mcp_settings(tx, &tenant, &settings_json))
            .await
    }

    /// [`Self::save_mcp_settings`], blocking the calling thread, for callers that have not
    /// moved to the async entry points yet (ADR-011).
    pub fn blocking_save_mcp_settings(
        &self,
        tenant: &TenantKey,
        settings_json: &str,
    ) -> Result<(), JiraError> {
        write_mcp_settings(&*self.lock_conn()?, tenant, settings_json)
    }

    /// The MCP settings stored for one tenant, or `None` if it has none.
    pub async fn load_mcp_settings(&self, tenant: TenantKey) -> Result<Option<String>, JiraError> {
        self.read(move |conn| read_mcp_settings(conn, &tenant))
            .await
    }

    /// [`Self::load_mcp_settings`], blocking the calling thread, for callers that have not
    /// moved to the async entry points yet (ADR-011).
    pub fn blocking_load_mcp_settings(
        &self,
        tenant: &TenantKey,
    ) -> Result<Option<String>, JiraError> {
        self.with_reader(|conn| read_mcp_settings(conn, tenant))
    }

    /// Records that the tenant opened `issue` now, so it heads the recent issues
    /// ([`Self::list_recent_issues`]). Under `Disabled` nothing is recorded.
    pub async fn record_recent_issue(
        &self,
        tenant: TenantKey,
        policy: CachePolicy,
        issue: Issue,
    ) -> Result<(), JiraError> {
        if policy == CachePolicy::Disabled {
            return Ok(());
        }
        self.write(move |tx| write_recent_issue(tx, &tenant, policy, &issue))
            .await
    }

    /// [`Self::record_recent_issue`], blocking the calling thread, for callers that have not
    /// moved to the async entry points yet (ADR-011).
    pub fn blocking_record_recent_issue(
        &self,
        tenant: &TenantKey,
        policy: CachePolicy,
        issue: &Issue,
    ) -> Result<(), JiraError> {
        if policy == CachePolicy::Disabled {
            return Ok(());
        }
        write_recent_issue(&*self.lock_conn()?, tenant, policy, issue)
    }

    /// The tenant's most recently opened issues, the latest first, at most `limit`.
    pub async fn list_recent_issues(
        &self,
        tenant: TenantKey,
        limit: usize,
    ) -> Result<Vec<RecentIssue>, JiraError> {
        self.read(move |conn| read_recent_issues(conn, &tenant, limit))
            .await
    }

    /// [`Self::list_recent_issues`], blocking the calling thread, for callers that have not
    /// moved to the async entry points yet (ADR-011).
    pub fn blocking_list_recent_issues(
        &self,
        tenant: &TenantKey,
        limit: usize,
    ) -> Result<Vec<RecentIssue>, JiraError> {
        self.with_reader(|conn| read_recent_issues(conn, tenant, limit))
    }

    /// Marks the tenant's issue `key` favourite, or unmarks it if it was. Returns whether it
    /// is a favourite now.
    pub async fn toggle_favourite_issue(
        &self,
        tenant: TenantKey,
        key: IssueKey,
    ) -> Result<bool, JiraError> {
        self.write(move |tx| write_favourite_toggled(tx, &tenant, &key))
            .await
    }

    /// [`Self::toggle_favourite_issue`], blocking the calling thread, for callers that have
    /// not moved to the async entry points yet (ADR-011).
    pub fn blocking_toggle_favourite_issue(
        &self,
        tenant: &TenantKey,
        key: &IssueKey,
    ) -> Result<bool, JiraError> {
        write_favourite_toggled(&*self.lock_conn()?, tenant, key)
    }

    /// The tenant's favourite issue keys, the latest marked first.
    pub async fn list_favourite_issues(
        &self,
        tenant: TenantKey,
    ) -> Result<Vec<IssueKey>, JiraError> {
        self.read(move |conn| read_favourite_issues(conn, &tenant))
            .await
    }

    /// [`Self::list_favourite_issues`], blocking the calling thread, for callers that have
    /// not moved to the async entry points yet (ADR-011).
    pub fn blocking_list_favourite_issues(
        &self,
        tenant: &TenantKey,
    ) -> Result<Vec<IssueKey>, JiraError> {
        self.with_reader(|conn| read_favourite_issues(conn, tenant))
    }

    // -------------------------------------------------------------------------
    // Explicit Sign-Out / Cache Purge (FR-15, PRD Section 12)
    // -------------------------------------------------------------------------

    /// Purges the issue content that `MetadataOnly` does not allow (ADR-004) for the
    /// given tenant in one transaction: descriptions, custom fields, comments and their
    /// search entries. Projects, issue metadata (key, summary, status, assignee and so
    /// on), their key and summary index entries, drafts and sync checkpoints remain.
    ///
    /// It takes its turn in the write queue, so it runs after every write queued before it
    /// (ADR-011). When it removes anything, the purged content is then scrubbed from the
    /// database files (see [`Self::scrub_purged_content`]) in the same writer job, so the
    /// scrub runs even if the caller has gone by then (see [`Self::write_and_scrub`]). It
    /// runs at every start-up for each `MetadataOnly` tenant, and then usually removes
    /// nothing and rewrites nothing.
    pub async fn purge_issue_content(&self, tenant: TenantKey) -> Result<(), JiraError> {
        self.write_and_scrub("purging issue content", move |tx| {
            let removed = purge_issue_content_tx(tx, &tenant)?;
            Ok(((), removed > 0))
        })
        .await
    }

    /// [`Self::purge_issue_content`], blocking the calling thread, for callers that have not
    /// moved to the async entry points yet (ADR-011).
    pub fn blocking_purge_issue_content(&self, tenant: &TenantKey) -> Result<(), JiraError> {
        let mut conn = self.lock_conn()?;
        let tx = begin_write(&mut conn).map_err(|e| JiraError::Storage(e.to_string()))?;
        let removed = purge_issue_content_tx(&tx, tenant)?;
        tx.commit().map_err(|e| JiraError::Storage(e.to_string()))?;
        if removed > 0 {
            self.scrub_purged_content(&conn)?;
        }
        Ok(())
    }

    /// Purges all cached issues, comments, FTS5 entries, drafts, sync checkpoints,
    /// and optionally the account/site record itself for the given tenant.
    ///
    /// It takes its turn in the write queue, so it runs after every write queued before it,
    /// and a write queued after it that needs the removed site record is refused by its
    /// foreign key (ADR-011). When it removes anything, the purged content is then scrubbed
    /// from the database files (see [`Self::scrub_purged_content`]) in the same writer job,
    /// so the scrub runs even if the caller has gone by then (see [`Self::write_and_scrub`]).
    pub async fn purge_tenant(
        &self,
        tenant: TenantKey,
        remove_account_record: bool,
    ) -> Result<(), JiraError> {
        self.write_and_scrub("purging a site", move |tx| {
            let removed = purge_tenant_tx(tx, &tenant, remove_account_record)?;
            Ok(((), removed > 0))
        })
        .await
    }

    /// [`Self::purge_tenant`], blocking the calling thread, for callers that have not moved
    /// to the async entry points yet (ADR-011).
    pub fn blocking_purge_tenant(
        &self,
        tenant: &TenantKey,
        remove_account_record: bool,
    ) -> Result<(), JiraError> {
        let mut conn = self.lock_conn()?;
        let tx = begin_write(&mut conn).map_err(|e| JiraError::Storage(e.to_string()))?;
        let removed = purge_tenant_tx(&tx, tenant, remove_account_record)?;
        tx.commit().map_err(|e| JiraError::Storage(e.to_string()))?;
        if removed > 0 {
            self.scrub_purged_content(&conn)?;
        }
        Ok(())
    }

    /// Removes committed, purged content from the database files. The FTS5 index is merged
    /// first, because its `delete` command only records tombstones and the purged terms stay
    /// in older index segments until a merge. A file database then has its WAL checkpointed
    /// and truncated, so older page images go, and is rebuilt with `VACUUM`, so no free page
    /// keeps a copy; a last checkpoint truncates the WAL that `VACUUM` wrote. `secure_delete`
    /// already zeroes freed space, so this covers what it cannot reach.
    ///
    /// `VACUUM` rewrites the whole database, every tenant's rows included (unchanged), so it
    /// costs time in proportion to the cache's size. Purges are explicit user actions
    /// (sign-out, lowering the cache policy) or remove content left by an earlier version.
    /// Evictions follow complete reconciliation passes, which run at most every few days per
    /// project once its first scan is done. Each runs this only when it removed something.
    ///
    /// A read holding a snapshot from before the purge would make the checkpoints fail as
    /// busy, so the scrub first waits for running reads to finish and keeps new ones waiting
    /// until it ends (ADR-011). The caller holds the writer connection meanwhile; that cannot
    /// deadlock, because a pooled read never waits for the writer.
    fn scrub_purged_content(&self, conn: &Connection) -> Result<(), JiraError> {
        let _no_reads = self.inner.readers.hold_all();
        conn.execute("INSERT INTO search_fts(search_fts) VALUES('optimize')", [])
            .map_err(|e| JiraError::Storage(format!("optimise search index: {e}")))?;
        if self.inner.location.is_file() {
            checkpoint_and_truncate_wal(conn)?;
            conn.execute_batch("VACUUM")
                .map_err(|e| JiraError::Storage(format!("vacuum: {e}")))?;
            checkpoint_and_truncate_wal(conn)?;
        }
        Ok(())
    }
}

/// Removes the tenant's issue content that `MetadataOnly` does not allow (see
/// [`SqliteStorage::purge_issue_content`]), and returns how many rows held content.
fn purge_issue_content_tx(tx: &Connection, tenant: &TenantKey) -> Result<usize, JiraError> {
    let content_kinds = params![
        tenant.account_id.as_str(),
        tenant.site_id.as_str(),
        SearchFieldKind::Description.as_str(),
        SearchFieldKind::Comment.as_str(),
    ];
    {
        let mut stmt = tx
            .prepare(
                "SELECT doc_id, extracted_text FROM search_documents
                 WHERE account_id = ?1 AND site_id = ?2 AND source_type IN (?3, ?4)",
            )
            .map_err(|e| JiraError::Storage(e.to_string()))?;
        let docs: Vec<(i64, String)> = stmt
            .query_map(content_kinds, |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(|e| JiraError::Storage(e.to_string()))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| JiraError::Storage(e.to_string()))?;
        for (doc_id, text) in docs {
            tx.execute(
                "INSERT INTO search_fts(search_fts, rowid, extracted_text) VALUES('delete', ?1, ?2)",
                params![doc_id, text],
            )
            .map_err(|e| JiraError::Storage(format!("fts delete: {e}")))?;
        }
    }
    let mut removed = tx
        .execute(
            "DELETE FROM search_documents
             WHERE account_id = ?1 AND site_id = ?2 AND source_type IN (?3, ?4)",
            content_kinds,
        )
        .map_err(|e| JiraError::Storage(format!("purge search_documents: {e}")))?;
    removed += tx
        .execute(
            "DELETE FROM comments WHERE account_id = ?1 AND site_id = ?2",
            params![tenant.account_id.as_str(), tenant.site_id.as_str()],
        )
        .map_err(|e| JiraError::Storage(format!("purge comments: {e}")))?;
    // Only issues that still hold content count as removed.
    removed += tx
        .execute(
            "UPDATE issues SET description_adf_json = NULL, custom_fields_json = '{}'
             WHERE account_id = ?1 AND site_id = ?2
               AND (description_adf_json IS NOT NULL OR custom_fields_json != '{}')",
            params![tenant.account_id.as_str(), tenant.site_id.as_str()],
        )
        .map_err(|e| JiraError::Storage(format!("purge issue content: {e}")))?;

    Ok(removed)
}

/// Removes the tenant's cached data, and its site record and settings when
/// `remove_account_record` is set (see [`SqliteStorage::purge_tenant`]), and returns how many
/// rows it removed.
fn purge_tenant_tx(
    tx: &Connection,
    tenant: &TenantKey,
    remove_account_record: bool,
) -> Result<usize, JiraError> {
    // Delete FTS5 entries matching tenant's search_documents first
    {
        let mut stmt = tx
            .prepare(
                "SELECT doc_id, extracted_text FROM search_documents WHERE account_id = ?1 AND site_id = ?2",
            )
            .map_err(|e| JiraError::Storage(e.to_string()))?;
        let docs: Vec<(i64, String)> = stmt
            .query_map(
                params![tenant.account_id.as_str(), tenant.site_id.as_str()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(|e| JiraError::Storage(e.to_string()))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| JiraError::Storage(e.to_string()))?;
        for (doc_id, text) in docs {
            tx.execute(
                "INSERT INTO search_fts(search_fts, rowid, extracted_text) VALUES('delete', ?1, ?2)",
                params![doc_id, text],
            )
            .map_err(|e| JiraError::Storage(e.to_string()))?;
        }
    }

    let mut removed = 0;
    for table in [
        "search_documents",
        "comments",
        "issues",
        "projects",
        "sync_state",
        "drafts",
        "favourite_issues",
        "recent_issues",
        "notifications",
        "notification_checkpoints",
    ] {
        removed += tx
            .execute(
                &format!("DELETE FROM {table} WHERE account_id = ?1 AND site_id = ?2"),
                params![tenant.account_id.as_str(), tenant.site_id.as_str()],
            )
            .map_err(|e| JiraError::Storage(format!("purge {table}: {e}")))?;
    }

    if remove_account_record {
        // Signing out of a site withdraws its opt-in to MCP (ADR-009).
        for table in [
            "saved_views",
            "preferences",
            "mcp_settings",
            "accounts_sites",
        ] {
            removed += tx
                .execute(
                    &format!("DELETE FROM {table} WHERE account_id = ?1 AND site_id = ?2"),
                    params![tenant.account_id.as_str(), tenant.site_id.as_str()],
                )
                .map_err(|e| JiraError::Storage(format!("purge {table}: {e}")))?;
        }
    }

    Ok(removed)
}

/// Runs `read` in one read transaction, so a read of several statements sees the database as
/// it was at its first, whatever commits meanwhile. The transaction always ends before this
/// returns: an open one would keep a snapshot, and in a memory database it would hold up
/// every later commit.
fn read_in_transaction<T>(
    conn: &mut Connection,
    read: impl FnOnce(&Connection) -> Result<T, JiraError>,
) -> Result<T, JiraError> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Deferred)
        .map_err(read_err)?;
    // On an error the transaction is dropped, which rolls it back.
    let out = read(&tx)?;
    tx.commit().map_err(read_err)?;
    Ok(out)
}

fn read_err(e: rusqlite::Error) -> JiraError {
    JiraError::Storage(format!("read: {e}"))
}

/// Runs `write` in one transaction begun with `BEGIN IMMEDIATE` (see [`begin_write`]),
/// committed if it succeeds and rolled back if it fails.
fn write_in_transaction<T>(
    conn: &mut Connection,
    write: impl FnOnce(&Transaction<'_>) -> Result<T, JiraError>,
) -> Result<T, JiraError> {
    let tx = begin_write(conn).map_err(|e| JiraError::Storage(format!("begin write: {e}")))?;
    // On an error the transaction is dropped, which rolls it back.
    let out = write(&tx)?;
    tx.commit()
        .map_err(|e| JiraError::Storage(format!("commit write: {e}")))?;
    Ok(out)
}

/// The cache policy a write for `tenant` keeps to: the lower of `policy`, which its caller
/// read when it started, and the policy stored for the site now, read in the write's own
/// transaction (ADR-004).
///
/// A sync, list load or confirmed edit that started before the user lowered the policy
/// still carries the policy it started with, and its writes queue after the purge that
/// the lowering ran. The site's new policy is stored before that purge is queued, so each
/// such write finds it here and keeps nothing the purge removed. A site with no stored
/// record keeps `policy`; a write for it is refused by its foreign key.
fn policy_in_force(
    conn: &Connection,
    tenant: &TenantKey,
    policy: CachePolicy,
) -> Result<CachePolicy, JiraError> {
    let stored: Option<String> = conn
        .query_row(
            "SELECT cache_config_json FROM accounts_sites WHERE account_id = ?1 AND site_id = ?2",
            params![tenant.account_id.as_str(), tenant.site_id.as_str()],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| JiraError::Storage(format!("read the cache policy: {e}")))?;
    let Some(stored) = stored else {
        return Ok(policy);
    };
    let stored: CacheConfig = serde_json::from_str(&stored)
        .map_err(|e| JiraError::Storage(format!("read the cache policy: {e}")))?;
    Ok(lower_policy(policy, stored.policy))
}

/// The lower of two cache policies: the one that keeps less.
fn lower_policy(a: CachePolicy, b: CachePolicy) -> CachePolicy {
    fn keeps(policy: CachePolicy) -> u8 {
        match policy {
            CachePolicy::Disabled => 0,
            CachePolicy::MetadataOnly => 1,
            CachePolicy::FullSelectedProjects => 2,
        }
    }
    if keeps(b) < keeps(a) { b } else { a }
}

/// Caches the listed `projects`, keeping each one's favourite mark.
fn write_projects(
    conn: &Connection,
    tenant: &TenantKey,
    policy: CachePolicy,
    projects: &[Project],
) -> Result<(), JiraError> {
    if policy_in_force(conn, tenant, policy)? == CachePolicy::Disabled {
        return Ok(());
    }
    let now = Utc::now().to_rfc3339();
    for p in projects {
        conn.execute(
            "INSERT INTO projects
             (account_id, site_id, project_id, project_key, name, project_type_key, style, avatar_url, is_favourite, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
             ON CONFLICT(account_id, site_id, project_id) DO UPDATE SET
               project_key = excluded.project_key,
               name = excluded.name,
               project_type_key = excluded.project_type_key,
               style = excluded.style,
               avatar_url = excluded.avatar_url,
               updated_at = excluded.updated_at",
            params![
                tenant.account_id.as_str(),
                tenant.site_id.as_str(),
                p.id.as_str(),
                p.key.as_str(),
                &p.name,
                &p.project_type_key,
                &p.style,
                &p.avatar_url,
                i32::from(p.is_favourite),
                &now,
            ],
        )
        .map_err(|e| JiraError::Storage(format!("upsert project: {e}")))?;
    }
    Ok(())
}

/// Evicts the cached issues of `project_key` absent from `live_issue_ids`, which must come
/// from a COMPLETE membership scan, with everything that goes with them (see
/// [`SqliteStorage::reconcile_project_membership`]). Returns how many were evicted.
fn evict_issues_missing_from(
    tx: &Transaction<'_>,
    tenant: &TenantKey,
    project_key: &ProjectKey,
    live_issue_ids: &HashSet<IssueId>,
) -> Result<usize, JiraError> {
    let mut evicted = 0usize;
    for (id, key) in project_issues_tx(tx, tenant, project_key.as_str())? {
        if !live_issue_ids.contains(&IssueId::new(id.clone())) {
            evict_issue_tx(tx, tenant, &id, &key)?;
            evicted += 1;
        }
    }
    Ok(evicted)
}

/// Evicts the cached projects of `tenant` absent from `listed`, which must be a COMPLETE
/// project listing, with everything that goes with them (see
/// [`SqliteStorage::evict_projects_missing_from`]). Returns how many were evicted.
fn evict_projects_missing_from(
    tx: &Transaction<'_>,
    tenant: &TenantKey,
    listed: &[Project],
) -> Result<usize, JiraError> {
    let listed_ids: HashSet<&str> = listed.iter().map(|p| p.id.as_str()).collect();
    let listed_keys: HashSet<&str> = listed.iter().map(|p| p.key.as_str()).collect();
    let cached: Vec<(String, String)> = {
        let mut stmt = tx
            .prepare(
                "SELECT project_id, project_key FROM projects
                 WHERE account_id = ?1 AND site_id = ?2",
            )
            .map_err(|e| JiraError::Storage(e.to_string()))?;
        stmt.query_map(
            params![tenant.account_id.as_str(), tenant.site_id.as_str()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(|e| JiraError::Storage(e.to_string()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| JiraError::Storage(e.to_string()))?
    };

    let mut evicted = 0usize;
    for (project_id, project_key) in cached {
        if listed_ids.contains(project_id.as_str()) {
            continue;
        }
        tx.execute(
            "DELETE FROM projects WHERE account_id = ?1 AND site_id = ?2 AND project_id = ?3",
            params![
                tenant.account_id.as_str(),
                tenant.site_id.as_str(),
                &project_id
            ],
        )
        .map_err(|e| JiraError::Storage(format!("evict project: {e}")))?;
        evicted += 1;
        if listed_keys.contains(project_key.as_str()) {
            continue;
        }
        for (id, key) in project_issues_tx(tx, tenant, &project_key)? {
            evict_issue_tx(tx, tenant, &id, &key)?;
        }
        let tenant_project = params![
            tenant.account_id.as_str(),
            tenant.site_id.as_str(),
            &project_key
        ];
        tx.execute(
            "DELETE FROM sync_state
             WHERE account_id = ?1 AND site_id = ?2 AND scope = 'project:' || ?3",
            tenant_project,
        )
        .map_err(|e| JiraError::Storage(format!("evict sync record: {e}")))?;
        tx.execute(
            "DELETE FROM recent_issues
             WHERE account_id = ?1 AND site_id = ?2 AND project_key = ?3",
            tenant_project,
        )
        .map_err(|e| JiraError::Storage(format!("evict recents: {e}")))?;
        // Favourites hold only a key; those of issues never cached share its prefix.
        tx.execute(
            "DELETE FROM favourite_issues
             WHERE account_id = ?1 AND site_id = ?2
               AND substr(issue_key, 1, length(?3) + 1) = ?3 || '-'",
            tenant_project,
        )
        .map_err(|e| JiraError::Storage(format!("evict favourites: {e}")))?;
    }
    Ok(evicted)
}

fn write_reconciled_at(
    conn: &Connection,
    tenant: &TenantKey,
    scope: &str,
    at: DateTime<Utc>,
) -> Result<(), JiraError> {
    conn.execute(
        "UPDATE sync_state SET last_reconciled_at = ?4
         WHERE account_id = ?1 AND site_id = ?2 AND scope = ?3",
        params![
            tenant.account_id.as_str(),
            tenant.site_id.as_str(),
            scope,
            at.to_rfc3339()
        ],
    )
    .map_err(|e| JiraError::Storage(format!("record reconcile time: {e}")))?;
    Ok(())
}

fn read_reconciled_at(
    conn: &Connection,
    tenant: &TenantKey,
    scope: &str,
) -> Result<Option<DateTime<Utc>>, JiraError> {
    let raw: Option<Option<String>> = conn
        .query_row(
            "SELECT last_reconciled_at FROM sync_state
             WHERE account_id = ?1 AND site_id = ?2 AND scope = ?3",
            params![tenant.account_id.as_str(), tenant.site_id.as_str(), scope],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| JiraError::Storage(format!("read reconcile time: {e}")))?;
    raw.flatten().map(|s| parse_rfc3339(&s)).transpose()
}

fn write_sync_state(
    conn: &Connection,
    tenant: &TenantKey,
    state: &SyncState,
) -> Result<(), JiraError> {
    conn.execute(
        "INSERT INTO sync_state
         (account_id, site_id, scope, watermark, last_completed_at, indexed_issues, indexed_comments, comments_complete, last_error)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT(account_id, site_id, scope) DO UPDATE SET
           watermark = excluded.watermark,
           last_completed_at = excluded.last_completed_at,
           indexed_issues = excluded.indexed_issues,
           indexed_comments = excluded.indexed_comments,
           comments_complete = excluded.comments_complete,
           last_error = excluded.last_error",
        params![
            tenant.account_id.as_str(),
            tenant.site_id.as_str(),
            &state.scope,
            state.watermark.map(|d| d.to_rfc3339()),
            state.last_completed_at.map(|d| d.to_rfc3339()),
            state.indexed_issues as i64,
            state.indexed_comments as i64,
            i32::from(state.comments_complete),
            &state.last_error,
        ],
    )
    .map_err(|e| JiraError::Storage(e.to_string()))?;
    Ok(())
}

fn read_sync_state(
    conn: &Connection,
    tenant: &TenantKey,
    scope: &str,
) -> Result<Option<SyncState>, JiraError> {
    conn.query_row(
        "SELECT scope, watermark, last_completed_at, indexed_issues, indexed_comments, comments_complete, last_error
         FROM sync_state WHERE account_id = ?1 AND site_id = ?2 AND scope = ?3",
        params![tenant.account_id.as_str(), tenant.site_id.as_str(), scope],
        |row| {
            Ok(SyncState {
                scope: row.get(0)?,
                watermark: opt_time_at(row, 1)?,
                last_completed_at: opt_time_at(row, 2)?,
                indexed_issues: row.get::<_, i64>(3)?.max(0) as u64,
                indexed_comments: row.get::<_, i64>(4)?.max(0) as u64,
                comments_complete: row.get::<_, i32>(5)? != 0,
                last_error: row.get(6)?,
            })
        },
    )
    .optional()
    .map_err(|e| JiraError::Storage(e.to_string()))
}

fn reset_sync_checkpoints(conn: &Connection, tenant: &TenantKey) -> Result<(), JiraError> {
    conn.execute(
        "UPDATE sync_state
         SET watermark = NULL, last_completed_at = NULL,
             comments_complete = 0, indexed_comments = 0
         WHERE account_id = ?1 AND site_id = ?2",
        params![tenant.account_id.as_str(), tenant.site_id.as_str()],
    )
    .map_err(|e| JiraError::Storage(format!("reset sync checkpoints: {e}")))?;
    Ok(())
}

fn read_project_index_counts(
    conn: &Connection,
    tenant: &TenantKey,
    project_key: &ProjectKey,
) -> Result<(u64, u64), JiraError> {
    let tenant_project = params![
        tenant.account_id.as_str(),
        tenant.site_id.as_str(),
        project_key.as_str()
    ];
    let issues: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM issues
             WHERE account_id = ?1 AND site_id = ?2 AND project_key = ?3",
            tenant_project,
            |r| r.get(0),
        )
        .map_err(|e| JiraError::Storage(e.to_string()))?;
    // Comments carry no project key; it is the key of the issue they belong to.
    let comments: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM comments c
             JOIN issues i ON i.account_id = c.account_id AND i.site_id = c.site_id
                            AND i.issue_id = c.issue_id
             WHERE c.account_id = ?1 AND c.site_id = ?2 AND i.project_key = ?3",
            tenant_project,
            |r| r.get(0),
        )
        .map_err(|e| JiraError::Storage(e.to_string()))?;
    Ok((issues.max(0) as u64, comments.max(0) as u64))
}

/// Stores `notifications`, replacing each issue's earlier one, and keeps only the newest
/// [`NOTIFICATIONS_KEPT`].
fn write_notifications(
    conn: &Connection,
    tenant: &TenantKey,
    notifications: &[IssueNotification],
) -> Result<(), JiraError> {
    // A site whose policy is `Disabled` keeps its notifications in memory, not here.
    if policy_in_force(conn, tenant, CachePolicy::FullSelectedProjects)? == CachePolicy::Disabled {
        return Ok(());
    }
    for n in notifications {
        write_notification(conn, tenant, n)?;
    }
    conn.execute(
        "DELETE FROM notifications WHERE account_id = ?1 AND site_id = ?2 AND issue_key NOT IN (
             SELECT issue_key FROM notifications WHERE account_id = ?1 AND site_id = ?2
             ORDER BY changed_at DESC LIMIT ?3)",
        params![
            tenant.account_id.as_str(),
            tenant.site_id.as_str(),
            NOTIFICATIONS_KEPT as i64
        ],
    )
    .map_err(|e| JiraError::Storage(e.to_string()))?;
    Ok(())
}

fn write_notification_read(
    conn: &Connection,
    tenant: &TenantKey,
    key: &IssueKey,
    read_at: Option<DateTime<Utc>>,
) -> Result<(), JiraError> {
    for mut n in read_notifications(conn, tenant)? {
        if &n.issue_key == key {
            n.read_at = read_at;
            write_notification(conn, tenant, &n)?;
        }
    }
    Ok(())
}

fn write_all_notifications_read(
    conn: &Connection,
    tenant: &TenantKey,
    read_at: DateTime<Utc>,
) -> Result<(), JiraError> {
    for mut n in read_notifications(conn, tenant)? {
        if n.is_unread() {
            n.read_at = Some(read_at);
            write_notification(conn, tenant, &n)?;
        }
    }
    Ok(())
}

fn read_notification_checkpoint(
    conn: &Connection,
    tenant: &TenantKey,
) -> Result<Option<NotificationCheckpoint>, JiraError> {
    let row: Option<(String, String)> = conn
        .query_row(
            "SELECT checked_at, seen_through FROM notification_checkpoints
             WHERE account_id = ?1 AND site_id = ?2",
            params![tenant.account_id.as_str(), tenant.site_id.as_str()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|e| JiraError::Storage(e.to_string()))?;
    row.map(|(checked_at, seen_through)| {
        Ok(NotificationCheckpoint {
            checked_at: parse_rfc3339(&checked_at)?,
            seen_through: parse_rfc3339(&seen_through)?,
        })
    })
    .transpose()
}

fn write_notification_checkpoint(
    conn: &Connection,
    tenant: &TenantKey,
    checkpoint: &NotificationCheckpoint,
) -> Result<(), JiraError> {
    conn.execute(
        "INSERT INTO notification_checkpoints (account_id, site_id, checked_at, seen_through)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(account_id, site_id) DO UPDATE SET
           checked_at = excluded.checked_at,
           seen_through = excluded.seen_through",
        params![
            tenant.account_id.as_str(),
            tenant.site_id.as_str(),
            checkpoint.checked_at.to_rfc3339(),
            checkpoint.seen_through.to_rfc3339()
        ],
    )
    .map_err(|e| JiraError::Storage(e.to_string()))?;
    Ok(())
}

fn write_mcp_settings(
    conn: &Connection,
    tenant: &TenantKey,
    settings_json: &str,
) -> Result<(), JiraError> {
    conn.execute(
        "INSERT INTO mcp_settings (account_id, site_id, settings_json, updated_at)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(account_id, site_id) DO UPDATE SET
           settings_json = excluded.settings_json,
           updated_at = excluded.updated_at",
        params![
            tenant.account_id.as_str(),
            tenant.site_id.as_str(),
            settings_json,
            Utc::now().to_rfc3339()
        ],
    )
    .map_err(|e| JiraError::Storage(e.to_string()))?;
    Ok(())
}

fn read_mcp_settings(conn: &Connection, tenant: &TenantKey) -> Result<Option<String>, JiraError> {
    conn.query_row(
        "SELECT settings_json FROM mcp_settings WHERE account_id = ?1 AND site_id = ?2",
        params![tenant.account_id.as_str(), tenant.site_id.as_str()],
        |r| r.get(0),
    )
    .optional()
    .map_err(|e| JiraError::Storage(e.to_string()))
}

/// How many notifications a tenant keeps; older ones are dropped.
pub const NOTIFICATIONS_KEPT: usize = 200;

fn write_notification(
    conn: &Connection,
    tenant: &TenantKey,
    n: &IssueNotification,
) -> Result<(), JiraError> {
    let json = serde_json::to_string(n).map_err(|e| JiraError::Storage(e.to_string()))?;
    conn.execute(
        "INSERT INTO notifications (account_id, site_id, issue_key, notification_json, changed_at)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(account_id, site_id, issue_key) DO UPDATE SET
           notification_json = excluded.notification_json,
           changed_at = excluded.changed_at",
        params![
            tenant.account_id.as_str(),
            tenant.site_id.as_str(),
            n.issue_key.as_str(),
            json,
            n.changed_at.to_rfc3339()
        ],
    )
    .map_err(|e| JiraError::Storage(e.to_string()))?;
    Ok(())
}

fn read_notifications(
    conn: &Connection,
    tenant: &TenantKey,
) -> Result<Vec<IssueNotification>, JiraError> {
    let mut stmt = conn
        .prepare(
            "SELECT notification_json FROM notifications
             WHERE account_id = ?1 AND site_id = ?2 ORDER BY changed_at DESC",
        )
        .map_err(|e| JiraError::Storage(e.to_string()))?;
    let rows = stmt
        .query_map(
            params![tenant.account_id.as_str(), tenant.site_id.as_str()],
            |r| r.get::<_, String>(0),
        )
        .map_err(|e| JiraError::Storage(e.to_string()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| JiraError::Storage(e.to_string()))?;
    rows.iter()
        .map(|json| serde_json::from_str(json).map_err(|e| JiraError::Storage(e.to_string())))
        .collect()
}

/// Marks the tenant's project `project_key` favourite, or not.
fn write_project_favourite(
    conn: &Connection,
    tenant: &TenantKey,
    project_key: &ProjectKey,
    favourite: bool,
) -> Result<(), JiraError> {
    conn.execute(
        "UPDATE projects SET is_favourite = ?1 WHERE account_id = ?2 AND site_id = ?3 AND project_key = ?4",
        params![
            i32::from(favourite),
            tenant.account_id.as_str(),
            tenant.site_id.as_str(),
            project_key.as_str()
        ],
    )
    .map_err(|e| JiraError::Storage(e.to_string()))?;
    Ok(())
}

/// The tenant's cached projects, favourites first, then by name.
fn read_projects(conn: &Connection, tenant: &TenantKey) -> Result<Vec<Project>, JiraError> {
    let mut stmt = conn
        .prepare(
            "SELECT project_id, project_key, name, project_type_key, style, avatar_url, is_favourite
             FROM projects
             WHERE account_id = ?1 AND site_id = ?2
             ORDER BY is_favourite DESC, name ASC",
        )
        .map_err(|e| JiraError::Storage(e.to_string()))?;
    let rows = stmt
        .query_map(
            params![tenant.account_id.as_str(), tenant.site_id.as_str()],
            |row| {
                Ok(Project {
                    id: ProjectId::new(row.get::<_, String>(0)?),
                    key: ProjectKey::new(row.get::<_, String>(1)?),
                    name: row.get(2)?,
                    project_type_key: row.get(3)?,
                    style: row.get(4)?,
                    avatar_url: row.get(5)?,
                    is_favourite: row.get::<_, i32>(6)? != 0,
                })
            },
        )
        .map_err(|e| JiraError::Storage(e.to_string()))?;

    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| JiraError::Storage(e.to_string()))
}

/// Caches `issues` with their search entries, in the caller's transaction. Returns whether a
/// cached issue holding one of their keys was dropped, which the caller scrubs once the
/// transaction commits (ADR-008).
fn write_issues(
    tx: &Transaction<'_>,
    tenant: &TenantKey,
    policy: CachePolicy,
    issues: &[Issue],
) -> Result<bool, JiraError> {
    let policy = policy_in_force(tx, tenant, policy)?;
    if policy == CachePolicy::Disabled {
        return Ok(false);
    }
    let mut dropped_stale = false;
    for issue in issues {
        dropped_stale |= upsert_issue_tx(tx, tenant, policy, issue)?;
    }
    Ok(dropped_stale)
}

/// The cached issues among `keys`; see [`SqliteStorage::get_issues_by_keys`].
fn read_issues_by_keys(
    conn: &Connection,
    tenant: &TenantKey,
    keys: &[IssueKey],
) -> Result<Vec<Issue>, JiraError> {
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    let placeholders = (0..keys.len())
        .map(|n| format!("UPPER(?{})", n + 3))
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!(
        "SELECT site_id, issue_id, issue_key, project_id, project_key, summary,
                description_adf_json, status_id, status_name, status_category,
                issue_type_json, priority_json, assignee_json, reporter_json,
                labels_json, parent_key, due_date, created_at, updated_at, fetched_at,
                custom_fields_json, links_json, comment_count, capabilities_json,
                fix_versions_json
         FROM issues
         WHERE account_id = ?1 AND site_id = ?2 AND UPPER(issue_key) IN ({placeholders})"
    );
    let mut values: Vec<rusqlite::types::Value> = vec![
        tenant.account_id.as_str().to_owned().into(),
        tenant.site_id.as_str().to_owned().into(),
    ];
    values.extend(keys.iter().map(|k| k.as_str().to_owned().into()));
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|e| JiraError::Storage(e.to_string()))?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(values.iter()), row_to_issue)
        .map_err(|e| JiraError::Storage(e.to_string()))?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| JiraError::Storage(e.to_string()))
}

/// The tenant's cached issues; see [`SqliteStorage::list_issues`].
fn read_issues(
    conn: &Connection,
    tenant: &TenantKey,
    project_key: Option<&ProjectKey>,
    assignee_account_id: Option<&UserAccountId>,
    limit: usize,
    offset: usize,
) -> Result<Vec<Issue>, JiraError> {
    let mut sql = String::from(
        "SELECT site_id, issue_id, issue_key, project_id, project_key, summary,
                description_adf_json, status_id, status_name, status_category,
                issue_type_json, priority_json, assignee_json, reporter_json,
                labels_json, parent_key, due_date, created_at, updated_at, fetched_at,
                custom_fields_json, links_json, comment_count, capabilities_json,
                fix_versions_json
         FROM issues
         WHERE account_id = ?1 AND site_id = ?2",
    );
    let mut values: Vec<rusqlite::types::Value> = vec![
        tenant.account_id.as_str().to_owned().into(),
        tenant.site_id.as_str().to_owned().into(),
    ];

    if let Some(pk) = project_key {
        values.push(pk.as_str().to_owned().into());
        sql.push_str(&format!(" AND project_key = ?{}", values.len()));
    }
    if let Some(acc) = assignee_account_id {
        values.push(acc.as_str().to_owned().into());
        sql.push_str(&format!(" AND assignee_account_id = ?{}", values.len()));
    }

    values.push((limit as i64).into());
    let limit_idx = values.len();
    values.push((offset as i64).into());
    let offset_idx = values.len();
    sql.push_str(&format!(
        " ORDER BY updated_at DESC, issue_key ASC LIMIT ?{limit_idx} OFFSET ?{offset_idx}"
    ));

    let mut stmt = conn
        .prepare(&sql)
        .map_err(|e| JiraError::Storage(e.to_string()))?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(values.iter()), row_to_issue)
        .map_err(|e| JiraError::Storage(e.to_string()))?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| JiraError::Storage(e.to_string()))
}

/// One page of a local search; see [`SqliteStorage::search_page`].
fn read_search_page(
    conn: &Connection,
    tenant: &TenantKey,
    text: &TextMatch,
    query_key: &str,
    filter: &SearchFilter,
    include_content: bool,
    limit: usize,
) -> Result<SearchPage, JiraError> {
    let offset = filter.offset;
    let storage_err = |e: rusqlite::Error| JiraError::Storage(format!("search page: {e}"));
    let base = MatchSql::new(text, tenant, filter, include_content);

    let total: i64 = conn
        .query_row(
            &format!("SELECT COUNT(DISTINCT d.issue_id) {}", base.from_where),
            rusqlite::params_from_iter(base.values.iter()),
            |row| row.get(0),
        )
        .map_err(storage_err)?;
    let total_issues = usize::try_from(total).unwrap_or(0);
    if limit == 0 || offset >= total_issues {
        return Ok(SearchPage {
            matches: Vec::new(),
            total_issues,
        });
    }

    // Rank issues by exact key first, then by their best boosted document.
    let mut values = base.values.clone();
    values.push(query_key.to_owned().into());
    let key_param = values.len();
    values.push(i64::try_from(limit).unwrap_or(i64::MAX).into());
    values.push(i64::try_from(offset).unwrap_or(i64::MAX).into());
    let ranked_sql = format!(
        "SELECT d.issue_id,
                MAX(d.source_type = 'key' AND upper(d.issue_key) = upper(?{key_param})) AS exact,
                MAX({score}) AS best,
                MAX(i.updated_at) AS upd
         {from_where}
         GROUP BY d.issue_id
         ORDER BY exact DESC, best DESC, upd DESC, d.issue_id ASC
         LIMIT ?{limit_param} OFFSET ?{offset_param}",
        score = score_sql(base.relevance, key_param),
        from_where = base.from_where,
        limit_param = key_param + 1,
        offset_param = key_param + 2,
    );
    let page_ids: Vec<String> = {
        let mut stmt = conn.prepare(&ranked_sql).map_err(storage_err)?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(values.iter()), |row| row.get(0))
            .map_err(storage_err)?;
        rows.collect::<Result<_, _>>().map_err(storage_err)?
    };

    // Fetch the best documents, with excerpts, of this page's issues only. Excerpts are
    // built only for the documents kept, so a busy issue cannot hold the lock for long.
    let mut values = base.values.clone();
    values.push(query_key.to_owned().into());
    let key_param = values.len();
    values.push(
        i64::try_from(MAX_EXCERPTS_PER_ISSUE)
            .unwrap_or(i64::MAX)
            .into(),
    );
    let cap_param = values.len();
    let mut placeholders = Vec::with_capacity(page_ids.len());
    for id in &page_ids {
        values.push(id.clone().into());
        placeholders.push(format!("?{}", values.len()));
    }
    let score = score_sql(base.relevance, key_param);
    let docs_sql = format!(
        "SELECT {MATCH_COLUMNS}, {excerpt}, {rank}, {score}
         {from_where} AND d.doc_id IN (
            SELECT doc_id FROM (
                SELECT d.doc_id AS doc_id,
                       ROW_NUMBER() OVER (PARTITION BY d.issue_id ORDER BY {score} DESC, d.doc_id ASC) AS n
                {from_where} AND d.issue_id IN ({ids})
            ) WHERE n <= ?{cap_param}
         )",
        excerpt = base.excerpt,
        rank = base.rank,
        from_where = base.from_where,
        ids = placeholders.join(", "),
    );
    let mut matches: Vec<RawSearchMatch> = {
        let mut stmt = conn.prepare(&docs_sql).map_err(storage_err)?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(values.iter()), |row| {
                let mut m = row_to_raw_match(row)?;
                m.score = row.get(13)?;
                if let TextMatch::Literal(needle) = text {
                    m.snippet = build_literal_excerpt(&m.snippet, needle, 140);
                }
                Ok(m)
            })
            .map_err(storage_err)?;
        rows.collect::<Result<_, _>>().map_err(storage_err)?
    };
    let position = |m: &RawSearchMatch| {
        page_ids
            .iter()
            .position(|id| id == m.issue_id.as_str())
            .unwrap_or(usize::MAX)
    };
    matches.sort_by(|a, b| {
        position(a)
            .cmp(&position(b))
            .then_with(|| b.score.total_cmp(&a.score))
    });
    Ok(SearchPage {
        matches,
        total_issues,
    })
}

/// The tenant's cached issues whose key or summary contains `query`; see
/// [`SqliteStorage::quick_lookup_issues`].
fn read_quick_lookup_issues(
    conn: &Connection,
    tenant: &TenantKey,
    query: &str,
    limit: usize,
) -> Result<Vec<Issue>, JiraError> {
    let q = query.trim();
    let escaped = escape_like(q);
    let like_pattern = format!("%{escaped}%");
    let prefix_pattern = format!("{escaped}%");

    let mut stmt = conn
        .prepare(
            "SELECT site_id, issue_id, issue_key, project_id, project_key, summary,
                    description_adf_json, status_id, status_name, status_category,
                    issue_type_json, priority_json, assignee_json, reporter_json,
                    labels_json, parent_key, due_date, created_at, updated_at, fetched_at,
                    custom_fields_json, links_json, comment_count, capabilities_json,
                    fix_versions_json
             FROM issues
             WHERE account_id = ?1 AND site_id = ?2
               AND (UPPER(issue_key) LIKE UPPER(?3) ESCAPE '\\'
                    OR LOWER(summary) LIKE LOWER(?3) ESCAPE '\\')
             ORDER BY
               CASE
                 WHEN UPPER(issue_key) = UPPER(?4) THEN 0
                 WHEN UPPER(issue_key) LIKE UPPER(?5) ESCAPE '\\' THEN 1
                 ELSE 2
               END,
               updated_at DESC
             LIMIT ?6",
        )
        .map_err(|e| JiraError::Storage(e.to_string()))?;

    let rows = stmt
        .query_map(
            params![
                tenant.account_id.as_str(),
                tenant.site_id.as_str(),
                like_pattern,
                q,
                prefix_pattern,
                limit as i64,
            ],
            row_to_issue,
        )
        .map_err(|e| JiraError::Storage(e.to_string()))?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| JiraError::Storage(e.to_string()))
}

/// What the tenant's cache and search index hold; see [`SqliteStorage::index_coverage`].
fn read_index_coverage(
    conn: &Connection,
    tenant: &TenantKey,
    policy: CachePolicy,
) -> Result<IndexCoverage, JiraError> {
    let indexed_issues: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM issues WHERE account_id = ?1 AND site_id = ?2",
            params![tenant.account_id.as_str(), tenant.site_id.as_str()],
            |r| r.get(0),
        )
        .map_err(|e| JiraError::Storage(e.to_string()))?;

    let indexed_comments: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM comments WHERE account_id = ?1 AND site_id = ?2",
            params![tenant.account_id.as_str(), tenant.site_id.as_str()],
            |r| r.get(0),
        )
        .map_err(|e| JiraError::Storage(e.to_string()))?;

    let mut proj_stmt = conn
        .prepare(
            "SELECT DISTINCT project_key FROM issues WHERE account_id = ?1 AND site_id = ?2 ORDER BY project_key ASC",
        )
        .map_err(|e| JiraError::Storage(e.to_string()))?;
    let projects_indexed: Vec<String> = proj_stmt
        .query_map(
            params![tenant.account_id.as_str(), tenant.site_id.as_str()],
            |r| r.get(0),
        )
        .map_err(|e| JiraError::Storage(e.to_string()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| JiraError::Storage(e.to_string()))?;

    // Cached projects without an error-free sync that fetched every comment. Issues cached
    // by browsing, or by a scan that failed, leave their project's comments uncovered.
    let uncovered_projects: i64 = conn
        .query_row(
            "SELECT COUNT(DISTINCT i.project_key) FROM issues i
             WHERE i.account_id = ?1 AND i.site_id = ?2
               AND NOT EXISTS (
                 SELECT 1 FROM sync_state s
                 WHERE s.account_id = i.account_id AND s.site_id = i.site_id
                   AND s.scope = 'project:' || i.project_key
                   AND s.comments_complete = 1 AND s.last_error IS NULL)",
            params![tenant.account_id.as_str(), tenant.site_id.as_str()],
            |r| r.get(0),
        )
        .map_err(|e| JiraError::Storage(e.to_string()))?;

    let mut state_stmt = conn
        .prepare(
            "SELECT scope, comments_complete, last_error, last_completed_at FROM sync_state
             WHERE account_id = ?1 AND site_id = ?2 AND scope LIKE 'project:%'
             ORDER BY scope ASC",
        )
        .map_err(|e| JiraError::Storage(e.to_string()))?;
    let rows: Vec<(ProjectKey, ProjectIndexState, Option<DateTime<Utc>>)> = state_stmt
        .query_map(
            params![tenant.account_id.as_str(), tenant.site_id.as_str()],
            |r| {
                let scope: String = r.get(0)?;
                let comments_complete: i32 = r.get(1)?;
                let last_error: Option<String> = r.get(2)?;
                let completed_at = opt_time_at(r, 3)?;
                let key = scope.strip_prefix("project:").unwrap_or(&scope).to_owned();
                // A row from a sync under `FullSelectedProjects` stays complete after a
                // move to a lower policy purges the comments, so only that policy counts it.
                let st = if last_error.is_some() {
                    ProjectIndexState::SyncFailed
                } else if comments_complete == 0 || policy != CachePolicy::FullSelectedProjects {
                    ProjectIndexState::CommentsPartial
                } else {
                    ProjectIndexState::Complete
                };
                Ok((ProjectKey::new(key), st, completed_at))
            },
        )
        .map_err(|e| JiraError::Storage(e.to_string()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| JiraError::Storage(e.to_string()))?;
    let project_states = rows
        .iter()
        .map(|(key, state, _)| (key.clone(), *state))
        .collect();
    let project_sync_times: Vec<(ProjectKey, Option<DateTime<Utc>>)> = rows
        .into_iter()
        .map(|(key, _, completed_at)| (key, completed_at))
        .collect();
    // The cache is as fresh as its stalest synced project, and has no freshness at all
    // while one of them has never completed a sync.
    let last_sync_at = project_sync_times
        .iter()
        .map(|(_, at)| *at)
        .collect::<Option<Vec<_>>>()
        .and_then(|times| times.into_iter().min());

    Ok(IndexCoverage {
        indexed_issues: indexed_issues.max(0) as u64,
        indexed_comments: indexed_comments.max(0) as u64,
        projects_indexed,
        project_states,
        project_sync_times,
        last_sync_at,
        // Only `FullSelectedProjects` stores comments, so no other policy covers them.
        comments_complete: policy == CachePolicy::FullSelectedProjects
            && indexed_issues > 0
            && uncovered_projects == 0,
        policy,
    })
}

/// The cached issues matching `query`; see [`SqliteStorage::query_cached_issues`].
fn read_cached_issues(
    conn: &Connection,
    tenant: &TenantKey,
    query: &CachedIssueQuery,
    limit: usize,
    offset: usize,
) -> Result<Vec<Issue>, JiraError> {
    const KEY_NUMBER: &str = "CAST(substr(issue_key, instr(issue_key, '-') + 1) AS INTEGER)";
    let (field, direction) = query.sort;
    let dir = match direction {
        SortDirection::Asc => "ASC",
        SortDirection::Desc => "DESC",
    };
    let order_by = match field {
        SortField::Updated => {
            format!("updated_at {dir}, project_key ASC, {KEY_NUMBER} ASC")
        }
        SortField::Created => {
            format!("created_at {dir}, project_key ASC, {KEY_NUMBER} ASC")
        }
        SortField::Key => format!("project_key {dir}, {KEY_NUMBER} {dir}"),
        SortField::Priority => {
            return Err(JiraError::Offline {
                operation: "sort by priority".into(),
            });
        }
        SortField::Status => {
            return Err(JiraError::Offline {
                operation: "sort by status".into(),
            });
        }
    };

    let mut sql = String::from(
        "SELECT site_id, issue_id, issue_key, project_id, project_key, summary,
                description_adf_json, status_id, status_name, status_category,
                issue_type_json, priority_json, assignee_json, reporter_json,
                labels_json, parent_key, due_date, created_at, updated_at, fetched_at,
                custom_fields_json, links_json, comment_count, capabilities_json,
                fix_versions_json
         FROM issues
         WHERE account_id = ?1 AND site_id = ?2",
    );
    let mut values: Vec<rusqlite::types::Value> = vec![
        tenant.account_id.as_str().to_owned().into(),
        tenant.site_id.as_str().to_owned().into(),
    ];

    if let Some(pk) = &query.project_key {
        values.push(pk.as_str().to_owned().into());
        sql.push_str(&format!(" AND project_key = ?{}", values.len()));
    }
    if let Some(acc) = &query.assignee {
        values.push(acc.as_str().to_owned().into());
        sql.push_str(&format!(" AND assignee_account_id = ?{}", values.len()));
    }
    if let Some(status) = &query.status_name {
        values.push(status.clone().into());
        sql.push_str(&format!(
            " AND status_name = ?{} COLLATE NOCASE",
            values.len()
        ));
    }
    if query.exclude_done {
        values.push(
            status_category_to_str(StatusCategory::Done)
                .to_owned()
                .into(),
        );
        sql.push_str(&format!(" AND status_category <> ?{}", values.len()));
    }
    if let Some(issue_type) = &query.issue_type_name {
        values.push(issue_type.clone().into());
        sql.push_str(&format!(
            " AND json_extract(issue_type_json, '$.name') = ?{} COLLATE NOCASE",
            values.len()
        ));
    }

    values.push((limit as i64).into());
    let limit_idx = values.len();
    values.push((offset as i64).into());
    let offset_idx = values.len();
    sql.push_str(&format!(
        " ORDER BY {order_by} LIMIT ?{limit_idx} OFFSET ?{offset_idx}"
    ));

    let mut stmt = conn
        .prepare(&sql)
        .map_err(|e| JiraError::Storage(e.to_string()))?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(values.iter()), row_to_issue)
        .map_err(|e| JiraError::Storage(e.to_string()))?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| JiraError::Storage(e.to_string()))
}

/// Stores the tenant's saved `view`, replacing the one with its ID, if any.
fn write_saved_view(
    conn: &Connection,
    tenant: &TenantKey,
    view: &SavedView,
) -> Result<(), JiraError> {
    let cols =
        serde_json::to_string(&view.columns).map_err(|e| JiraError::Storage(e.to_string()))?;
    conn.execute(
        "INSERT INTO saved_views
         (account_id, site_id, view_id, name, jql, project_key, columns_json, group_by, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT(account_id, site_id, view_id) DO UPDATE SET
           name = excluded.name,
           jql = excluded.jql,
           project_key = excluded.project_key,
           columns_json = excluded.columns_json,
           group_by = excluded.group_by",
        params![
            tenant.account_id.as_str(),
            tenant.site_id.as_str(),
            view.id.as_str(),
            &view.name,
            &view.jql,
            view.project_key.as_ref().map(|k| k.as_str()),
            cols,
            &view.group_by,
            view.created_at.to_rfc3339(),
        ],
    )
    .map_err(|e| JiraError::Storage(e.to_string()))?;
    Ok(())
}

/// The tenant's saved views, by name.
fn read_saved_views(conn: &Connection, tenant: &TenantKey) -> Result<Vec<SavedView>, JiraError> {
    let mut stmt = conn
        .prepare(
            "SELECT view_id, name, jql, project_key, columns_json, group_by, created_at
             FROM saved_views WHERE account_id = ?1 AND site_id = ?2 ORDER BY name ASC",
        )
        .map_err(|e| JiraError::Storage(e.to_string()))?;
    let rows = stmt
        .query_map(
            params![tenant.account_id.as_str(), tenant.site_id.as_str()],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, String>(6)?,
                ))
            },
        )
        .map_err(|e| JiraError::Storage(e.to_string()))?;

    let mut out = Vec::new();
    let mut damaged = 0usize;
    for r in rows {
        let (id, name, jql, pk, cols_json, group_by, created) =
            r.map_err(|e| JiraError::Storage(e.to_string()))?;
        // A view is the user's own query, so an unreadable creation time keeps it listed
        // with [`UNKNOWN_TIME`] rather than failing every view, or start-up.
        let created_at = parse_rfc3339(&created).unwrap_or_else(|_| {
            damaged += 1;
            UNKNOWN_TIME
        });
        let columns: Vec<String> = serde_json::from_str(&cols_json).unwrap_or_default();
        out.push(SavedView {
            id: SavedViewId::new(id),
            name,
            jql,
            project_key: pk.map(ProjectKey::new),
            columns,
            group_by,
            created_at,
        });
    }
    if damaged > 0 {
        warn!(damaged, "saved views with an unreadable creation time");
    }
    Ok(out)
}

/// Deletes the tenant's saved view `id`, if stored.
fn remove_saved_view(
    conn: &Connection,
    tenant: &TenantKey,
    id: &SavedViewId,
) -> Result<(), JiraError> {
    conn.execute(
        "DELETE FROM saved_views WHERE account_id = ?1 AND site_id = ?2 AND view_id = ?3",
        params![
            tenant.account_id.as_str(),
            tenant.site_id.as_str(),
            id.as_str()
        ],
    )
    .map_err(|e| JiraError::Storage(e.to_string()))?;
    Ok(())
}

/// The tenant's cached issue `key`, matched without regard to case.
fn read_issue_by_key(
    conn: &Connection,
    tenant: &TenantKey,
    key: &IssueKey,
) -> Result<Option<Issue>, JiraError> {
    let mut stmt = conn
        .prepare(
            "SELECT site_id, issue_id, issue_key, project_id, project_key, summary,
                    description_adf_json, status_id, status_name, status_category,
                    issue_type_json, priority_json, assignee_json, reporter_json,
                    labels_json, parent_key, due_date, created_at, updated_at, fetched_at,
                    custom_fields_json, links_json, comment_count, capabilities_json,
                    fix_versions_json
             FROM issues
             WHERE account_id = ?1 AND site_id = ?2 AND UPPER(issue_key) = UPPER(?3)",
        )
        .map_err(|e| JiraError::Storage(e.to_string()))?;
    stmt.query_row(
        params![
            tenant.account_id.as_str(),
            tenant.site_id.as_str(),
            key.as_str()
        ],
        row_to_issue,
    )
    .optional()
    .map_err(|e| JiraError::Storage(e.to_string()))
}

/// Replaces the comments cached for an issue with `comments`, with their search entries,
/// as [`SqliteStorage::replace_issue_comments`] describes.
fn write_issue_comments(
    tx: &Transaction<'_>,
    tenant: &TenantKey,
    policy: CachePolicy,
    issue_id: &IssueId,
    issue_key: &IssueKey,
    project_key: &ProjectKey,
    comments: &[Comment],
) -> Result<(), JiraError> {
    let policy = policy_in_force(tx, tenant, policy)?;
    if policy == CachePolicy::Disabled {
        return Ok(());
    }
    let stores_comments = policy == CachePolicy::FullSelectedProjects;
    // Remove stale comment search docs first
    delete_comment_search_docs_for_issue_tx(tx, tenant, issue_id.as_str())?;
    tx.execute(
        "DELETE FROM comments WHERE account_id = ?1 AND site_id = ?2 AND issue_id = ?3",
        params![
            tenant.account_id.as_str(),
            tenant.site_id.as_str(),
            issue_id.as_str()
        ],
    )
    .map_err(|e| JiraError::Storage(e.to_string()))?;

    if stores_comments {
        for c in comments {
            upsert_comment_tx(tx, tenant, issue_key, project_key, c)?;
        }
    }

    tx.execute(
        "UPDATE issues SET comment_count = ?1 WHERE account_id = ?2 AND site_id = ?3 AND issue_id = ?4",
        params![
            comments.len() as i64,
            tenant.account_id.as_str(),
            tenant.site_id.as_str(),
            issue_id.as_str()
        ],
    )
    .map_err(|e| JiraError::Storage(e.to_string()))?;

    Ok(())
}

/// Caches `comment` with its search entry under `FullSelectedProjects`. Under
/// `MetadataOnly` it stores nothing, and removes any copy cached under a fuller policy.
fn write_comment(
    tx: &Transaction<'_>,
    tenant: &TenantKey,
    policy: CachePolicy,
    issue_key: &IssueKey,
    project_key: &ProjectKey,
    comment: &Comment,
) -> Result<(), JiraError> {
    let policy = policy_in_force(tx, tenant, policy)?;
    if policy == CachePolicy::Disabled {
        return Ok(());
    }
    if policy == CachePolicy::FullSelectedProjects {
        upsert_comment_tx(tx, tenant, issue_key, project_key, comment)?;
    } else {
        // MetadataOnly stores no comments; evict any copy cached under a fuller policy.
        delete_search_doc_tx(
            tx,
            tenant,
            comment.issue_id.as_str(),
            SearchFieldKind::Comment,
            comment.id.as_str(),
        )?;
        tx.execute(
            "DELETE FROM comments WHERE account_id = ?1 AND site_id = ?2 AND comment_id = ?3",
            params![
                tenant.account_id.as_str(),
                tenant.site_id.as_str(),
                comment.id.as_str()
            ],
        )
        .map_err(|e| JiraError::Storage(e.to_string()))?;
    }
    Ok(())
}

/// The comments cached for the tenant's issue `issue_id`, oldest first.
fn read_comments(
    conn: &Connection,
    tenant: &TenantKey,
    issue_id: &IssueId,
) -> Result<Vec<Comment>, JiraError> {
    let mut stmt = conn
        .prepare(
            "SELECT comment_id, issue_id, author_json, body_adf_json, created_at, updated_at, fetched_at
             FROM comments
             WHERE account_id = ?1 AND site_id = ?2 AND issue_id = ?3
             ORDER BY created_at ASC",
        )
        .map_err(|e| JiraError::Storage(e.to_string()))?;
    let rows = stmt
        .query_map(
            params![
                tenant.account_id.as_str(),
                tenant.site_id.as_str(),
                issue_id.as_str()
            ],
            |row| {
                let author_json: String = row.get(2)?;
                let body_json: String = row.get(3)?;
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    author_json,
                    body_json,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                ))
            },
        )
        .map_err(|e| JiraError::Storage(e.to_string()))?;

    let mut out = Vec::new();
    for r in rows {
        let (id, iid, author_json, body_json, created, updated, fetched) =
            r.map_err(|e| JiraError::Storage(e.to_string()))?;
        let author: UserRef =
            serde_json::from_str(&author_json).map_err(|e| JiraError::Storage(e.to_string()))?;
        let body_adf: serde_json::Value =
            serde_json::from_str(&body_json).map_err(|e| JiraError::Storage(e.to_string()))?;
        out.push(Comment {
            id: CommentId::new(id),
            issue_id: IssueId::new(iid),
            author,
            body_adf,
            created_at: parse_rfc3339(&created)?,
            updated_at: parse_rfc3339(&updated)?,
            fetched_at: parse_rfc3339(&fetched)?,
        });
    }
    Ok(out)
}

/// Stores `draft`, replacing the tenant's draft with the same id.
fn write_draft(
    conn: &Connection,
    tenant: &TenantKey,
    policy: CachePolicy,
    draft: &Draft,
) -> Result<(), JiraError> {
    if policy_in_force(conn, tenant, policy)? == CachePolicy::Disabled {
        return Ok(());
    }
    let kind = match draft.kind {
        DraftKind::IssueEdit => "issue_edit",
        DraftKind::Comment => "comment",
        DraftKind::NewIssue => "new_issue",
    };
    conn.execute(
        "INSERT INTO drafts
         (account_id, site_id, draft_id, issue_id, issue_key, kind, payload_json, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT(account_id, site_id, draft_id) DO UPDATE SET
           payload_json = excluded.payload_json,
           updated_at = excluded.updated_at",
        params![
            tenant.account_id.as_str(),
            tenant.site_id.as_str(),
            draft.id.as_str(),
            draft.issue_id.as_str(),
            draft.issue_key.as_str(),
            kind,
            &draft.payload_json,
            draft.updated_at.to_rfc3339(),
        ],
    )
    .map_err(|e| JiraError::Storage(e.to_string()))?;
    Ok(())
}

/// The tenant's drafts kept for `issue_id`.
fn read_drafts_for_issue(
    conn: &Connection,
    tenant: &TenantKey,
    issue_id: &IssueId,
) -> Result<Vec<Draft>, JiraError> {
    let mut stmt = conn
        .prepare(
            "SELECT draft_id, issue_id, issue_key, kind, payload_json, updated_at
             FROM drafts WHERE account_id = ?1 AND site_id = ?2 AND issue_id = ?3",
        )
        .map_err(|e| JiraError::Storage(e.to_string()))?;
    let rows = stmt
        .query_map(
            params![
                tenant.account_id.as_str(),
                tenant.site_id.as_str(),
                issue_id.as_str()
            ],
            |row| {
                let kind_str: String = row.get(3)?;
                let kind = match kind_str.as_str() {
                    "comment" => DraftKind::Comment,
                    "new_issue" => DraftKind::NewIssue,
                    _ => DraftKind::IssueEdit,
                };
                Ok(Draft {
                    id: DraftId::new(row.get::<_, String>(0)?),
                    issue_id: IssueId::new(row.get::<_, String>(1)?),
                    issue_key: IssueKey::new(row.get::<_, String>(2)?),
                    kind,
                    payload_json: row.get(4)?,
                    updated_at: time_at(row, 5)?,
                })
            },
        )
        .map_err(|e| JiraError::Storage(e.to_string()))?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| JiraError::Storage(e.to_string()))
}

/// Removes the tenant's draft `draft_id`, if there is one.
fn remove_draft(
    conn: &Connection,
    tenant: &TenantKey,
    draft_id: &DraftId,
) -> Result<(), JiraError> {
    conn.execute(
        "DELETE FROM drafts WHERE account_id = ?1 AND site_id = ?2 AND draft_id = ?3",
        params![
            tenant.account_id.as_str(),
            tenant.site_id.as_str(),
            draft_id.as_str()
        ],
    )
    .map_err(|e| JiraError::Storage(e.to_string()))?;
    Ok(())
}

/// Records that the tenant opened `issue` now, as its most recent issue.
fn write_recent_issue(
    conn: &Connection,
    tenant: &TenantKey,
    policy: CachePolicy,
    issue: &Issue,
) -> Result<(), JiraError> {
    if policy_in_force(conn, tenant, policy)? == CachePolicy::Disabled {
        return Ok(());
    }
    conn.execute(
        "INSERT INTO recent_issues (account_id, site_id, issue_id, issue_key, summary, project_key, viewed_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT(account_id, site_id, issue_id) DO UPDATE SET
           issue_key = excluded.issue_key,
           summary = excluded.summary,
           project_key = excluded.project_key,
           viewed_at = excluded.viewed_at",
        params![
            tenant.account_id.as_str(),
            tenant.site_id.as_str(),
            issue.id.as_str(),
            issue.key.as_str(),
            &issue.summary,
            issue.project_key.as_str(),
            Utc::now().to_rfc3339(),
        ],
    )
    .map_err(|e| JiraError::Storage(e.to_string()))?;
    Ok(())
}

/// The tenant's most recently opened issues, the latest first, at most `limit`.
fn read_recent_issues(
    conn: &Connection,
    tenant: &TenantKey,
    limit: usize,
) -> Result<Vec<RecentIssue>, JiraError> {
    let mut stmt = conn
        .prepare(
            "SELECT issue_id, issue_key, summary, project_key, viewed_at
             FROM recent_issues WHERE account_id = ?1 AND site_id = ?2
             ORDER BY viewed_at DESC LIMIT ?3",
        )
        .map_err(|e| JiraError::Storage(e.to_string()))?;
    let rows = stmt
        .query_map(
            params![
                tenant.account_id.as_str(),
                tenant.site_id.as_str(),
                limit as i64
            ],
            |row| {
                Ok(RecentIssue {
                    issue_id: IssueId::new(row.get::<_, String>(0)?),
                    issue_key: IssueKey::new(row.get::<_, String>(1)?),
                    summary: row.get(2)?,
                    project_key: ProjectKey::new(row.get::<_, String>(3)?),
                    viewed_at: time_at(row, 4)?,
                })
            },
        )
        .map_err(|e| JiraError::Storage(e.to_string()))?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| JiraError::Storage(e.to_string()))
}

/// Marks the tenant's issue `key` favourite, or unmarks it if it was. Returns whether it is a
/// favourite now.
fn write_favourite_toggled(
    conn: &Connection,
    tenant: &TenantKey,
    key: &IssueKey,
) -> Result<bool, JiraError> {
    let exists: bool = conn
        .query_row(
            "SELECT 1 FROM favourite_issues WHERE account_id = ?1 AND site_id = ?2 AND issue_key = ?3",
            params![tenant.account_id.as_str(), tenant.site_id.as_str(), key.as_str()],
            |_| Ok(true),
        )
        .optional()
        .map_err(|e| JiraError::Storage(e.to_string()))?
        .unwrap_or(false);
    if exists {
        conn.execute(
            "DELETE FROM favourite_issues WHERE account_id = ?1 AND site_id = ?2 AND issue_key = ?3",
            params![tenant.account_id.as_str(), tenant.site_id.as_str(), key.as_str()],
        )
        .map_err(|e| JiraError::Storage(e.to_string()))?;
        Ok(false)
    } else {
        conn.execute(
            "INSERT INTO favourite_issues (account_id, site_id, issue_key, added_at) VALUES (?1, ?2, ?3, ?4)",
            params![
                tenant.account_id.as_str(),
                tenant.site_id.as_str(),
                key.as_str(),
                Utc::now().to_rfc3339()
            ],
        )
        .map_err(|e| JiraError::Storage(e.to_string()))?;
        Ok(true)
    }
}

/// The tenant's favourite issue keys, the latest marked first.
fn read_favourite_issues(
    conn: &Connection,
    tenant: &TenantKey,
) -> Result<Vec<IssueKey>, JiraError> {
    let mut stmt = conn
        .prepare(
            "SELECT issue_key FROM favourite_issues WHERE account_id = ?1 AND site_id = ?2 ORDER BY added_at DESC",
        )
        .map_err(|e| JiraError::Storage(e.to_string()))?;
    let rows = stmt
        .query_map(
            params![tenant.account_id.as_str(), tenant.site_id.as_str()],
            |r| Ok(IssueKey::new(r.get::<_, String>(0)?)),
        )
        .map_err(|e| JiraError::Storage(e.to_string()))?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| JiraError::Storage(e.to_string()))
}

/// Stores `site`, or updates the stored one's details and cache settings, keeping when it was
/// created and last used.
fn write_account_site(conn: &Connection, site: &AccountSite) -> Result<(), JiraError> {
    let auth_json =
        serde_json::to_string(&site.auth_mode).map_err(|e| JiraError::Storage(e.to_string()))?;
    let cache_json =
        serde_json::to_string(&site.cache_config).map_err(|e| JiraError::Storage(e.to_string()))?;
    conn.execute(
        "INSERT INTO accounts_sites
         (account_id, site_id, display_name, base_url, cloud_id, auth_mode_json, cache_config_json, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT(account_id, site_id) DO UPDATE SET
           display_name = excluded.display_name,
           base_url = excluded.base_url,
           cloud_id = excluded.cloud_id,
           auth_mode_json = excluded.auth_mode_json,
           cache_config_json = excluded.cache_config_json",
        params![
            site.account_id.as_str(),
            site.site_id.as_str(),
            &site.display_name,
            &site.base_url,
            &site.cloud_id,
            auth_json,
            cache_json,
            site.created_at.to_rfc3339(),
        ],
    )
    .map_err(|e| JiraError::Storage(format!("upsert account_site: {e}")))?;
    Ok(())
}

fn write_site_used(
    conn: &Connection,
    tenant: &TenantKey,
    at: DateTime<Utc>,
) -> Result<(), JiraError> {
    conn.execute(
        "UPDATE accounts_sites SET last_used_at = ?3 WHERE account_id = ?1 AND site_id = ?2",
        params![
            tenant.account_id.as_str(),
            tenant.site_id.as_str(),
            at.to_rfc3339()
        ],
    )
    .map_err(|e| JiraError::Storage(format!("mark site used: {e}")))?;
    Ok(())
}

/// The stored sites, the most recently used first; see [`SqliteStorage::sites_by_last_use`].
fn read_sites_by_last_use(conn: &Connection) -> Result<Vec<AccountSite>, JiraError> {
    let mut sites = read_account_sites(conn)?;
    // Stable, so sites used at the same moment keep their creation order.
    sites.sort_by(|a, b| {
        a.damaged.cmp(&b.damaged).then_with(|| {
            b.last_used_at
                .unwrap_or(b.site.created_at)
                .cmp(&a.last_used_at.unwrap_or(a.site.created_at))
        })
    });
    Ok(sites.into_iter().map(|row| row.site).collect())
}

/// The stored sites, oldest created first.
fn read_sites_by_creation(conn: &Connection) -> Result<Vec<AccountSite>, JiraError> {
    Ok(read_account_sites(conn)?
        .into_iter()
        .map(|row| row.site)
        .collect())
}

/// The stored sites, oldest created first, each with when it was last used, if recorded.
///
/// A site whose stored times cannot be read is still listed, so its cache policy keeps
/// governing what is purged and reconnecting finds it: its creation time reads as
/// [`UNKNOWN_TIME`], its last use as unrecorded, and it is marked damaged. A count of such
/// sites is logged, without any site detail or stored value.
fn read_account_sites(conn: &Connection) -> Result<Vec<SiteRow>, JiraError> {
    let mut stmt = conn
        .prepare(
            "SELECT account_id, site_id, display_name, base_url, cloud_id, auth_mode_json, cache_config_json, created_at, last_used_at
             FROM accounts_sites ORDER BY created_at ASC",
        )
        .map_err(|e| JiraError::Storage(e.to_string()))?;
    let rows = stmt
        .query_map([], |row| {
            let auth_json: String = row.get(5)?;
            let cache_json: String = row.get(6)?;
            let created_str: String = row.get(7)?;
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, Option<String>>(4)?,
                auth_json,
                cache_json,
                created_str,
                row.get::<_, Option<String>>(8)?,
            ))
        })
        .map_err(|e| JiraError::Storage(e.to_string()))?;

    let mut out = Vec::new();
    for row in rows {
        let (acc, site, name, url, cloud_id, auth_json, cache_json, created_str, used_str) =
            row.map_err(|e| JiraError::Storage(e.to_string()))?;
        let auth_mode: AuthMode =
            serde_json::from_str(&auth_json).map_err(|e| JiraError::Storage(e.to_string()))?;
        let cache_config: CacheConfig =
            serde_json::from_str(&cache_json).map_err(|e| JiraError::Storage(e.to_string()))?;
        let created_at = parse_rfc3339(&created_str);
        let last_used_at = used_str.as_deref().map(parse_rfc3339).transpose();
        let damaged = created_at.is_err() || last_used_at.is_err();
        out.push(SiteRow {
            site: AccountSite {
                account_id: AccountId::new(acc),
                site_id: SiteId::new(site),
                display_name: name,
                base_url: url,
                cloud_id,
                auth_mode,
                cache_config,
                created_at: created_at.unwrap_or(UNKNOWN_TIME),
            },
            last_used_at: last_used_at.ok().flatten(),
            damaged,
        });
    }
    let damaged = out.iter().filter(|row| row.damaged).count();
    if damaged > 0 {
        warn!(
            damaged,
            "saved sites with an unreadable stored time are listed last"
        );
    }
    Ok(out)
}

fn read_preferences(
    conn: &Connection,
    tenant: &TenantKey,
) -> Result<WorkspacePreferences, JiraError> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT prefs_json FROM preferences WHERE account_id = ?1 AND site_id = ?2",
            params![tenant.account_id.as_str(), tenant.site_id.as_str()],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| JiraError::Storage(e.to_string()))?;
    match raw {
        Some(s) => serde_json::from_str(&s).map_err(|e| JiraError::Storage(e.to_string())),
        None => Ok(WorkspacePreferences::default()),
    }
}

fn write_preferences(
    conn: &Connection,
    tenant: &TenantKey,
    prefs: &WorkspacePreferences,
) -> Result<(), JiraError> {
    let json = serde_json::to_string(prefs).map_err(|e| JiraError::Storage(e.to_string()))?;
    conn.execute(
        "INSERT INTO preferences (account_id, site_id, prefs_json, updated_at)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(account_id, site_id) DO UPDATE SET
           prefs_json = excluded.prefs_json,
           updated_at = excluded.updated_at",
        params![
            tenant.account_id.as_str(),
            tenant.site_id.as_str(),
            json,
            Utc::now().to_rfc3339()
        ],
    )
    .map_err(|e| JiraError::Storage(e.to_string()))?;
    Ok(())
}

/// Begins a transaction that writes with `BEGIN IMMEDIATE` (ADR-011), so it takes the write
/// lock, waiting up to the busy timeout, before its first statement. A transaction that read
/// first and then tried to take the lock could find another connection had written since its
/// snapshot, and fail with `SQLITE_BUSY` without waiting.
fn begin_write(conn: &mut Connection) -> rusqlite::Result<Transaction<'_>> {
    conn.transaction_with_behavior(TransactionBehavior::Immediate)
}

/// Brings the schema up to date in one transaction (ADR-011): the embedded migration, run
/// idempotently (which also verifies FTS5 support), the columns added since, and its record.
/// If any step fails, none is kept.
fn migrate(conn: &mut Connection) -> Result<(), JiraError> {
    let tx = begin_write(conn).map_err(|e| JiraError::Storage(format!("begin migration: {e}")))?;
    tx.execute_batch(MIGRATION_0001)
        .map_err(|e| JiraError::Storage(format!("apply migration 0001: {e}")))?;
    // Columns added after the first release, for databases created before them.
    add_column_if_missing(
        &tx,
        "ALTER TABLE issues ADD COLUMN fix_versions_json TEXT NOT NULL DEFAULT '[]'",
    )?;
    add_column_if_missing(
        &tx,
        "ALTER TABLE sync_state ADD COLUMN last_reconciled_at TEXT",
    )?;
    add_column_if_missing(
        &tx,
        "ALTER TABLE accounts_sites ADD COLUMN last_used_at TEXT",
    )?;
    tx.execute(
        "INSERT OR IGNORE INTO schema_migrations (version, applied_at) VALUES (1, ?1)",
        params![Utc::now().to_rfc3339()],
    )
    .map_err(|e| JiraError::Storage(format!("record migration: {e}")))?;
    tx.commit()
        .map_err(|e| JiraError::Storage(format!("commit migration: {e}")))
}

/// Copies every WAL frame into the database and truncates the WAL to zero bytes.
/// Runs an `ALTER TABLE ... ADD COLUMN` for a database that may already have the column.
/// Only the "duplicate column name" error, which means the column is already there, is
/// ignored; any other failure is reported.
fn add_column_if_missing(conn: &Connection, alter_sql: &str) -> Result<(), JiraError> {
    match conn.execute(alter_sql, []) {
        Ok(_) => Ok(()),
        Err(rusqlite::Error::SqliteFailure(_, Some(message)))
            if message.starts_with("duplicate column name") =>
        {
            Ok(())
        }
        Err(e) => Err(JiraError::Storage(format!("upgrade schema: {e}"))),
    }
}

fn checkpoint_and_truncate_wal(conn: &Connection) -> Result<(), JiraError> {
    let busy: i64 = conn
        .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))
        .map_err(|e| JiraError::Storage(format!("checkpoint WAL: {e}")))?;
    if busy != 0 {
        return Err(JiraError::Storage(
            "checkpoint WAL: the database is busy".to_owned(),
        ));
    }
    Ok(())
}

/// Creates `dir` and any missing parents and, on Unix, makes `dir` readable only by the
/// user (0700), tightening it if it already existed.
fn create_private_dir(dir: &Path) -> Result<(), JiraError> {
    let create_err = |e: std::io::Error| JiraError::Storage(format!("create db dir: {e}"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .map_err(create_err)?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| JiraError::Storage(format!("restrict db dir: {e}")))?;
    }
    #[cfg(not(unix))]
    std::fs::create_dir_all(dir).map_err(create_err)?;
    Ok(())
}

/// Options that open a file for writing, creating it if it does not exist without truncating
/// it, and on Unix creating it readable and writable only by the user (0600).
fn private_file_options() -> std::fs::OpenOptions {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
}

/// Creates `path` if it does not exist without truncating it and, on Unix, makes it
/// readable and writable only by the user (0600).
fn create_private_file(path: &Path) -> Result<(), JiraError> {
    private_file_options()
        .open(path)
        .map_err(|e| JiraError::Storage(format!("create db file: {e}")))?;
    restrict_existing_file(path)
}

/// Locks `data_dir` for this process by taking an exclusive lock on its
/// [`INSTANCE_LOCK_FILE`] (0600 on Unix), and returns the file that holds the lock.
///
/// The operating system releases the lock when the file is closed or the process ends, even
/// after a crash, so a lock is never left behind. Another holder, in this process or another,
/// is [`JiraError::AlreadyRunning`]. Any other failure is a storage error that names the
/// directory: the database is then not opened unlocked.
fn lock_data_dir(data_dir: &Path) -> Result<std::fs::File, JiraError> {
    let lock_path = data_dir.join(INSTANCE_LOCK_FILE);
    let unavailable = |e: std::io::Error| {
        JiraError::Storage(format!(
            "lock the data directory {}: {e}",
            data_dir.display()
        ))
    };
    let file = private_file_options()
        .open(&lock_path)
        .map_err(unavailable)?;
    restrict_existing_file(&lock_path).map_err(|e| {
        let detail = match e {
            JiraError::Storage(detail) => detail,
            other => other.to_string(),
        };
        JiraError::Storage(format!(
            "lock the data directory {}: {detail}",
            data_dir.display()
        ))
    })?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(std::fs::TryLockError::WouldBlock) => Err(JiraError::AlreadyRunning {
            data_dir: data_dir.display().to_string(),
        }),
        Err(std::fs::TryLockError::Error(e)) => Err(unavailable(e)),
    }
}

/// On Unix, makes `path` readable and writable only by the user (0600) if it exists.
fn restrict_existing_file(path: &Path) -> Result<(), JiraError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        match std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(JiraError::Storage(format!("restrict db file: {e}")));
            }
            _ => {}
        }
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

// -----------------------------------------------------------------------------
// Transactional Helpers
// -----------------------------------------------------------------------------

/// Upserts one issue with its search entries. Returns whether a stale holder of its key
/// was dropped (see [`drop_stale_key_holder_tx`]), so the caller can scrub the files.
fn upsert_issue_tx(
    tx: &Transaction<'_>,
    tenant: &TenantKey,
    policy: CachePolicy,
    issue: &Issue,
) -> Result<bool, JiraError> {
    // Every full-content fetch requests `description`, so under FullSelectedProjects a
    // missing description means it was cleared on the server. Other policies never keep
    // issue content (ADR-004), so any description or custom fields cached under a fuller
    // policy are dropped rather than preserved.
    let stores_content = policy == CachePolicy::FullSelectedProjects;
    let description_json = match policy {
        CachePolicy::FullSelectedProjects => issue
            .description_adf
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|e| JiraError::Storage(e.to_string()))?,
        CachePolicy::MetadataOnly | CachePolicy::Disabled => None,
    };

    let issue_type_json =
        serde_json::to_string(&issue.issue_type).map_err(|e| JiraError::Storage(e.to_string()))?;
    let priority_json = issue
        .priority
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|e| JiraError::Storage(e.to_string()))?;
    let assignee_json = issue
        .assignee
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|e| JiraError::Storage(e.to_string()))?;
    let reporter_json = issue
        .reporter
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|e| JiraError::Storage(e.to_string()))?;
    let labels_json =
        serde_json::to_string(&issue.labels).map_err(|e| JiraError::Storage(e.to_string()))?;
    let fix_versions_json = serde_json::to_string(&issue.fix_versions)
        .map_err(|e| JiraError::Storage(e.to_string()))?;
    let custom_fields_json = if stores_content {
        serde_json::to_string(&issue.custom_fields)
            .map_err(|e| JiraError::Storage(e.to_string()))?
    } else {
        "{}".to_owned()
    };
    let links_json =
        serde_json::to_string(&issue.links).map_err(|e| JiraError::Storage(e.to_string()))?;
    let capabilities_json = serde_json::to_string(&issue.capabilities)
        .map_err(|e| JiraError::Storage(e.to_string()))?;

    let dropped_stale = drop_stale_key_holder_tx(tx, tenant, issue)?;
    tx.execute(
        "INSERT INTO issues (
            account_id, site_id, issue_id, issue_key, project_id, project_key,
            summary, description_adf_json, status_id, status_name, status_category,
            issue_type_json, priority_json, assignee_account_id, assignee_json, reporter_json,
            labels_json, parent_key, due_date, created_at, updated_at, fetched_at,
            custom_fields_json, links_json, comment_count, capabilities_json, fix_versions_json
         ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6,
            ?7, ?8, ?9, ?10, ?11,
            ?12, ?13, ?14, ?15, ?16,
            ?17, ?18, ?19, ?20, ?21, ?22,
            ?23, ?24, ?25, ?26, ?27
         )
         ON CONFLICT(account_id, site_id, issue_id) DO UPDATE SET
            issue_key = excluded.issue_key,
            project_id = excluded.project_id,
            project_key = excluded.project_key,
            summary = excluded.summary,
            description_adf_json = excluded.description_adf_json,
            status_id = excluded.status_id,
            status_name = excluded.status_name,
            status_category = excluded.status_category,
            issue_type_json = excluded.issue_type_json,
            priority_json = excluded.priority_json,
            assignee_account_id = excluded.assignee_account_id,
            assignee_json = excluded.assignee_json,
            reporter_json = excluded.reporter_json,
            labels_json = excluded.labels_json,
            parent_key = excluded.parent_key,
            due_date = excluded.due_date,
            updated_at = excluded.updated_at,
            fetched_at = excluded.fetched_at,
            custom_fields_json = excluded.custom_fields_json,
            links_json = excluded.links_json,
            comment_count = excluded.comment_count,
            capabilities_json = excluded.capabilities_json,
            fix_versions_json = excluded.fix_versions_json",
        params![
            tenant.account_id.as_str(),
            tenant.site_id.as_str(),
            issue.id.as_str(),
            issue.key.as_str(),
            issue.project_id.as_str(),
            issue.project_key.as_str(),
            &issue.summary,
            description_json,
            issue.status.id.as_str(),
            &issue.status.name,
            status_category_to_str(issue.status.category),
            issue_type_json,
            priority_json,
            issue.assignee.as_ref().map(|a| a.account_id.as_str()),
            assignee_json,
            reporter_json,
            labels_json,
            issue.parent_key.as_ref().map(|k| k.as_str()),
            &issue.due_date,
            issue.created_at.to_rfc3339(),
            issue.updated_at.to_rfc3339(),
            issue.fetched_at.to_rfc3339(),
            custom_fields_json,
            links_json,
            issue.comment_count as i64,
            capabilities_json,
            fix_versions_json,
        ],
    )
    .map_err(|e| JiraError::Storage(format!("upsert issue {}: {e}", issue.key)))?;

    // A moved issue's documents, comments included, follow it to its new key and project.
    // Only `extracted_text` is indexed by FTS5, so the index itself is unchanged.
    tx.execute(
        "UPDATE search_documents SET issue_key = ?4, project_key = ?5
         WHERE account_id = ?1 AND site_id = ?2 AND issue_id = ?3
           AND (issue_key <> ?4 OR project_key <> ?5)",
        params![
            tenant.account_id.as_str(),
            tenant.site_id.as_str(),
            issue.id.as_str(),
            issue.key.as_str(),
            issue.project_key.as_str(),
        ],
    )
    .map_err(|e| JiraError::Storage(format!("re-key search documents: {e}")))?;

    // Update FTS5 documents for key, summary, and (if policy allows) description.
    let updated_str = issue.updated_at.to_rfc3339();
    upsert_search_doc_tx(
        tx,
        tenant,
        issue.id.as_str(),
        issue.key.as_str(),
        issue.project_key.as_str(),
        SearchFieldKind::Key,
        issue.id.as_str(),
        None,
        &updated_str,
        issue.key.as_str(),
    )?;
    upsert_search_doc_tx(
        tx,
        tenant,
        issue.id.as_str(),
        issue.key.as_str(),
        issue.project_key.as_str(),
        SearchFieldKind::Summary,
        issue.id.as_str(),
        None,
        &updated_str,
        &issue.summary,
    )?;

    let extracted = if stores_content {
        issue
            .description_adf
            .as_ref()
            .and_then(|desc_val| AdfDocument::from_value(desc_val.clone()).ok())
            .map(|doc| doc.extract_plain_text())
            .unwrap_or_default()
    } else {
        String::new()
    };
    if extracted.is_empty() {
        // No description text is stored (cleared on the server or withheld by policy);
        // drop any stale index entry.
        delete_search_doc_tx(
            tx,
            tenant,
            issue.id.as_str(),
            SearchFieldKind::Description,
            issue.id.as_str(),
        )?;
    } else {
        upsert_search_doc_tx(
            tx,
            tenant,
            issue.id.as_str(),
            issue.key.as_str(),
            issue.project_key.as_str(),
            SearchFieldKind::Description,
            issue.id.as_str(),
            None,
            &updated_str,
            &extracted,
        )?;
    }

    Ok(dropped_stale)
}

/// Drops a cached issue that holds `issue`'s key under a different issue id. Jira has given
/// the key to `issue`, so the cached holder is stale: it has moved or been deleted since it
/// was fetched. Issues are resolved by their immutable id, so the stale row goes with its
/// search entries and recents (its comments by cascade), rather than the unique key index
/// failing the whole batch; its next sync fetches it under its new key. Favourites name a
/// key, which now belongs to `issue`, and drafts are the user's unsent text, so both stay.
/// Returns whether a stale holder was dropped.
fn drop_stale_key_holder_tx(
    tx: &Transaction<'_>,
    tenant: &TenantKey,
    issue: &Issue,
) -> Result<bool, JiraError> {
    let stale_id: Option<String> = tx
        .query_row(
            "SELECT issue_id FROM issues
             WHERE account_id = ?1 AND site_id = ?2 AND issue_key = ?3 AND issue_id <> ?4",
            params![
                tenant.account_id.as_str(),
                tenant.site_id.as_str(),
                issue.key.as_str(),
                issue.id.as_str(),
            ],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| JiraError::Storage(format!("find stale key holder: {e}")))?;
    let Some(stale_id) = stale_id else {
        return Ok(false);
    };
    delete_search_docs_for_issue_tx(tx, tenant, &stale_id)?;
    let by_id = params![
        tenant.account_id.as_str(),
        tenant.site_id.as_str(),
        stale_id
    ];
    tx.execute(
        "DELETE FROM recent_issues WHERE account_id = ?1 AND site_id = ?2 AND issue_id = ?3",
        by_id,
    )
    .map_err(|e| JiraError::Storage(format!("drop stale recent issue: {e}")))?;
    tx.execute(
        "DELETE FROM issues WHERE account_id = ?1 AND site_id = ?2 AND issue_id = ?3",
        by_id,
    )
    .map_err(|e| JiraError::Storage(format!("drop stale key holder: {e}")))?;
    Ok(true)
}

fn delete_search_doc_tx(
    tx: &Transaction<'_>,
    tenant: &TenantKey,
    issue_id: &str,
    field: SearchFieldKind,
    source_id: &str,
) -> Result<(), JiraError> {
    let existing: Option<(i64, String)> = tx
        .query_row(
            "SELECT doc_id, extracted_text FROM search_documents
             WHERE account_id = ?1 AND site_id = ?2 AND issue_id = ?3 AND source_type = ?4 AND source_id = ?5",
            params![
                tenant.account_id.as_str(),
                tenant.site_id.as_str(),
                issue_id,
                field.as_str(),
                source_id
            ],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|e| JiraError::Storage(e.to_string()))?;
    if let Some((doc_id, text)) = existing {
        tx.execute(
            "INSERT INTO search_fts(search_fts, rowid, extracted_text) VALUES('delete', ?1, ?2)",
            params![doc_id, text],
        )
        .map_err(|e| JiraError::Storage(format!("fts delete: {e}")))?;
        tx.execute(
            "DELETE FROM search_documents WHERE doc_id = ?1",
            params![doc_id],
        )
        .map_err(|e| JiraError::Storage(format!("delete search_doc: {e}")))?;
    }
    Ok(())
}

fn upsert_comment_tx(
    tx: &Transaction<'_>,
    tenant: &TenantKey,
    issue_key: &IssueKey,
    project_key: &ProjectKey,
    comment: &Comment,
) -> Result<(), JiraError> {
    let author_json =
        serde_json::to_string(&comment.author).map_err(|e| JiraError::Storage(e.to_string()))?;
    let body_json =
        serde_json::to_string(&comment.body_adf).map_err(|e| JiraError::Storage(e.to_string()))?;

    tx.execute(
        "INSERT INTO comments
         (account_id, site_id, comment_id, issue_id, author_json, body_adf_json, created_at, updated_at, fetched_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT(account_id, site_id, comment_id) DO UPDATE SET
           author_json = excluded.author_json,
           body_adf_json = excluded.body_adf_json,
           updated_at = excluded.updated_at,
           fetched_at = excluded.fetched_at",
        params![
            tenant.account_id.as_str(),
            tenant.site_id.as_str(),
            comment.id.as_str(),
            comment.issue_id.as_str(),
            author_json,
            body_json,
            comment.created_at.to_rfc3339(),
            comment.updated_at.to_rfc3339(),
            comment.fetched_at.to_rfc3339(),
        ],
    )
    .map_err(|e| JiraError::Storage(format!("upsert comment: {e}")))?;

    let extracted = AdfDocument::from_value(comment.body_adf.clone())
        .map(|doc| doc.extract_plain_text())
        .unwrap_or_default();
    if extracted.is_empty() {
        // The stored comment no longer has text; drop any stale index entry.
        delete_search_doc_tx(
            tx,
            tenant,
            comment.issue_id.as_str(),
            SearchFieldKind::Comment,
            comment.id.as_str(),
        )?;
    } else {
        upsert_search_doc_tx(
            tx,
            tenant,
            comment.issue_id.as_str(),
            issue_key.as_str(),
            project_key.as_str(),
            SearchFieldKind::Comment,
            comment.id.as_str(),
            Some(&comment.author.display_name),
            &comment.updated_at.to_rfc3339(),
            &extracted,
        )?;
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn upsert_search_doc_tx(
    tx: &Transaction<'_>,
    tenant: &TenantKey,
    issue_id: &str,
    issue_key: &str,
    project_key: &str,
    field: SearchFieldKind,
    source_id: &str,
    author: Option<&str>,
    updated_at: &str,
    extracted_text: &str,
) -> Result<(), JiraError> {
    let existing: Option<(i64, String)> = tx
        .query_row(
            "SELECT doc_id, extracted_text FROM search_documents
             WHERE account_id = ?1 AND site_id = ?2 AND issue_id = ?3 AND source_type = ?4 AND source_id = ?5",
            params![
                tenant.account_id.as_str(),
                tenant.site_id.as_str(),
                issue_id,
                field.as_str(),
                source_id
            ],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|e| JiraError::Storage(e.to_string()))?;

    if let Some((old_id, old_text)) = existing {
        tx.execute(
            "INSERT INTO search_fts(search_fts, rowid, extracted_text) VALUES('delete', ?1, ?2)",
            params![old_id, old_text],
        )
        .map_err(|e| JiraError::Storage(format!("fts delete old: {e}")))?;

        tx.execute(
            "UPDATE search_documents
             SET issue_key = ?1, project_key = ?2, author = ?3, updated_at = ?4, extracted_text = ?5
             WHERE doc_id = ?6",
            params![
                issue_key,
                project_key,
                author,
                updated_at,
                extracted_text,
                old_id
            ],
        )
        .map_err(|e| JiraError::Storage(format!("update search_doc: {e}")))?;

        tx.execute(
            "INSERT INTO search_fts(rowid, extracted_text) VALUES(?1, ?2)",
            params![old_id, extracted_text],
        )
        .map_err(|e| JiraError::Storage(format!("fts reinsert: {e}")))?;
    } else {
        tx.execute(
            "INSERT INTO search_documents
             (account_id, site_id, issue_id, issue_key, project_key, source_type, source_id, author, updated_at, extracted_text)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                tenant.account_id.as_str(),
                tenant.site_id.as_str(),
                issue_id,
                issue_key,
                project_key,
                field.as_str(),
                source_id,
                author,
                updated_at,
                extracted_text,
            ],
        )
        .map_err(|e| JiraError::Storage(format!("insert search_doc: {e}")))?;
        let new_id = tx.last_insert_rowid();
        tx.execute(
            "INSERT INTO search_fts(rowid, extracted_text) VALUES(?1, ?2)",
            params![new_id, extracted_text],
        )
        .map_err(|e| JiraError::Storage(format!("fts insert: {e}")))?;
    }
    Ok(())
}

/// Lists the `(issue_id, issue_key)` of every cached issue in a project.
fn project_issues_tx(
    tx: &Transaction<'_>,
    tenant: &TenantKey,
    project_key: &str,
) -> Result<Vec<(String, String)>, JiraError> {
    let mut stmt = tx
        .prepare(
            "SELECT issue_id, issue_key FROM issues
             WHERE account_id = ?1 AND site_id = ?2 AND project_key = ?3",
        )
        .map_err(|e| JiraError::Storage(e.to_string()))?;
    stmt.query_map(
        params![
            tenant.account_id.as_str(),
            tenant.site_id.as_str(),
            project_key
        ],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .map_err(|e| JiraError::Storage(e.to_string()))?
    .collect::<Result<Vec<_>, _>>()
    .map_err(|e| JiraError::Storage(e.to_string()))
}

/// Removes a cached issue with its search entries, recents and favourites. Its comments
/// go by the foreign key's cascade. Drafts are kept: they are the user's unsent text.
fn evict_issue_tx(
    tx: &Transaction<'_>,
    tenant: &TenantKey,
    issue_id: &str,
    issue_key: &str,
) -> Result<(), JiraError> {
    delete_search_docs_for_issue_tx(tx, tenant, issue_id)?;
    let by_id = params![
        tenant.account_id.as_str(),
        tenant.site_id.as_str(),
        issue_id
    ];
    tx.execute(
        "DELETE FROM recent_issues WHERE account_id = ?1 AND site_id = ?2 AND issue_id = ?3",
        by_id,
    )
    .map_err(|e| JiraError::Storage(format!("evict recent issue: {e}")))?;
    tx.execute(
        "DELETE FROM favourite_issues WHERE account_id = ?1 AND site_id = ?2 AND issue_key = ?3",
        params![
            tenant.account_id.as_str(),
            tenant.site_id.as_str(),
            issue_key
        ],
    )
    .map_err(|e| JiraError::Storage(format!("evict favourite issue: {e}")))?;
    tx.execute(
        "DELETE FROM issues WHERE account_id = ?1 AND site_id = ?2 AND issue_id = ?3",
        by_id,
    )
    .map_err(|e| JiraError::Storage(format!("evict issue: {e}")))?;
    Ok(())
}

fn delete_search_docs_for_issue_tx(
    tx: &Transaction<'_>,
    tenant: &TenantKey,
    issue_id: &str,
) -> Result<(), JiraError> {
    let docs: Vec<(i64, String)> = {
        let mut stmt = tx
            .prepare(
                "SELECT doc_id, extracted_text FROM search_documents
                 WHERE account_id = ?1 AND site_id = ?2 AND issue_id = ?3",
            )
            .map_err(|e| JiraError::Storage(e.to_string()))?;
        let rows = stmt
            .query_map(
                params![
                    tenant.account_id.as_str(),
                    tenant.site_id.as_str(),
                    issue_id
                ],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(|e| JiraError::Storage(e.to_string()))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| JiraError::Storage(e.to_string()))?
    };

    for (doc_id, text) in docs {
        tx.execute(
            "INSERT INTO search_fts(search_fts, rowid, extracted_text) VALUES('delete', ?1, ?2)",
            params![doc_id, text],
        )
        .map_err(|e| JiraError::Storage(e.to_string()))?;
    }
    tx.execute(
        "DELETE FROM search_documents WHERE account_id = ?1 AND site_id = ?2 AND issue_id = ?3",
        params![
            tenant.account_id.as_str(),
            tenant.site_id.as_str(),
            issue_id
        ],
    )
    .map_err(|e| JiraError::Storage(e.to_string()))?;
    Ok(())
}

fn delete_comment_search_docs_for_issue_tx(
    tx: &Transaction<'_>,
    tenant: &TenantKey,
    issue_id: &str,
) -> Result<(), JiraError> {
    let docs: Vec<(i64, String)> = {
        let mut stmt = tx
            .prepare(
                "SELECT doc_id, extracted_text FROM search_documents
                 WHERE account_id = ?1 AND site_id = ?2 AND issue_id = ?3 AND source_type = 'comment'",
            )
            .map_err(|e| JiraError::Storage(e.to_string()))?;
        let rows = stmt
            .query_map(
                params![
                    tenant.account_id.as_str(),
                    tenant.site_id.as_str(),
                    issue_id
                ],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(|e| JiraError::Storage(e.to_string()))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| JiraError::Storage(e.to_string()))?
    };
    for (doc_id, text) in docs {
        tx.execute(
            "INSERT INTO search_fts(search_fts, rowid, extracted_text) VALUES('delete', ?1, ?2)",
            params![doc_id, text],
        )
        .map_err(|e| JiraError::Storage(e.to_string()))?;
    }
    tx.execute(
        "DELETE FROM search_documents
         WHERE account_id = ?1 AND site_id = ?2 AND issue_id = ?3 AND source_type = 'comment'",
        params![
            tenant.account_id.as_str(),
            tenant.site_id.as_str(),
            issue_id
        ],
    )
    .map_err(|e| JiraError::Storage(e.to_string()))?;
    Ok(())
}

fn append_search_filters(
    sql: &mut String,
    values: &mut Vec<rusqlite::types::Value>,
    filter: &SearchFilter,
) {
    if let Some(pk) = &filter.project_key {
        values.push(pk.as_str().to_owned().into());
        sql.push_str(&format!(" AND d.project_key = ?{}", values.len()));
    }
    if let Some(status) = &filter.status_name {
        values.push(status.clone().into());
        sql.push_str(&format!(
            " AND LOWER(i.status_name) = LOWER(?{})",
            values.len()
        ));
    }
    if let Some(issue_type) = &filter.issue_type {
        values.push(issue_type.clone().into());
        sql.push_str(&format!(
            " AND LOWER(json_extract(i.issue_type_json, '$.name')) = LOWER(?{})",
            values.len()
        ));
    }
    if let Some(assignee) = &filter.assignee_account_id {
        values.push(assignee.as_str().to_owned().into());
        sql.push_str(&format!(" AND i.assignee_account_id = ?{}", values.len()));
    }
    if let Some(field) = filter.field_kind {
        values.push(field.as_str().to_owned().into());
        sql.push_str(&format!(" AND d.source_type = ?{}", values.len()));
    }
}

/// Escapes backslash, `%` and `_` so user input matches literally in a `LIKE` clause
/// declared with a backslash `ESCAPE` character.
fn escape_like(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

fn row_to_issue(row: &rusqlite::Row<'_>) -> rusqlite::Result<Issue> {
    let desc_json: Option<String> = row.get(6)?;
    let status_cat_str: String = row.get(9)?;
    let issue_type_json: String = row.get(10)?;
    let priority_json: Option<String> = row.get(11)?;
    let assignee_json: Option<String> = row.get(12)?;
    let reporter_json: Option<String> = row.get(13)?;
    let labels_json: String = row.get(14)?;
    let custom_fields_json: String = row.get(20)?;
    let links_json: String = row.get(21)?;
    let capabilities_json: String = row.get(23)?;
    let fix_versions_json: String = row.get(24).unwrap_or_else(|_| "[]".to_owned());

    Ok(Issue {
        site_id: SiteId::new(row.get::<_, String>(0)?),
        id: IssueId::new(row.get::<_, String>(1)?),
        key: IssueKey::new(row.get::<_, String>(2)?),
        project_id: ProjectId::new(row.get::<_, String>(3)?),
        project_key: ProjectKey::new(row.get::<_, String>(4)?),
        summary: row.get(5)?,
        description_adf: desc_json.and_then(|s| serde_json::from_str(&s).ok()),
        status: Status {
            id: StatusId::new(row.get::<_, String>(7)?),
            name: row.get(8)?,
            category: StatusCategory::from_jira_key(&status_cat_str),
        },
        issue_type: serde_json::from_str(&issue_type_json).unwrap_or(IssueType {
            id: "unknown".into(),
            name: "Task".into(),
            subtask: false,
            hierarchy_level: None,
        }),
        priority: priority_json.and_then(|s| serde_json::from_str(&s).ok()),
        assignee: assignee_json.and_then(|s| serde_json::from_str(&s).ok()),
        reporter: reporter_json.and_then(|s| serde_json::from_str(&s).ok()),
        labels: serde_json::from_str(&labels_json).unwrap_or_default(),
        fix_versions: serde_json::from_str(&fix_versions_json).unwrap_or_default(),
        parent_key: row.get::<_, Option<String>>(15)?.map(IssueKey::new),
        due_date: row.get(16)?,
        created_at: time_at(row, 17)?,
        updated_at: time_at(row, 18)?,
        fetched_at: time_at(row, 19)?,
        custom_fields: serde_json::from_str::<BTreeMap<String, serde_json::Value>>(
            &custom_fields_json,
        )
        .unwrap_or_default(),
        links: serde_json::from_str(&links_json).unwrap_or_default(),
        comment_count: row.get::<_, i64>(22)?.max(0) as u32,
        capabilities: serde_json::from_str(&capabilities_json).unwrap_or_default(),
    })
}

fn row_to_raw_match(row: &rusqlite::Row<'_>) -> rusqlite::Result<RawSearchMatch> {
    let status_cat_str: String = row.get(5)?;
    let source_type_str: String = row.get(7)?;
    Ok(RawSearchMatch {
        issue_id: IssueId::new(row.get::<_, String>(0)?),
        issue_key: IssueKey::new(row.get::<_, String>(1)?),
        project_key: ProjectKey::new(row.get::<_, String>(2)?),
        summary: row.get(3)?,
        status_name: row.get(4)?,
        status_category: StatusCategory::from_jira_key(&status_cat_str),
        issue_updated_at: time_at(row, 6)?,
        source_type: SearchFieldKind::parse(&source_type_str),
        source_id: row.get(8)?,
        author: row.get(9)?,
        doc_updated_at: time_at(row, 10)?,
        snippet: row.get(11)?,
        raw_rank: row.get(12)?,
        score: 0.0,
    })
}

fn status_category_to_str(cat: StatusCategory) -> &'static str {
    match cat {
        StatusCategory::ToDo => "new",
        StatusCategory::InProgress => "indeterminate",
        StatusCategory::Done => "done",
        StatusCategory::Unknown => "unknown",
    }
}

/// A stored site with when it was last used, if that was recorded, and whether any of its
/// stored times could not be read.
struct SiteRow {
    site: AccountSite,
    last_used_at: Option<DateTime<Utc>>,
    damaged: bool,
}

/// Parses a stored RFC 3339 time. Every write stores one, so a value that does not parse
/// means the database is damaged: it is an error, never passed off as the current time,
/// and the message names no stored value.
fn parse_rfc3339(raw: &str) -> Result<DateTime<Utc>, JiraError> {
    DateTime::parse_from_rfc3339(raw)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|e| JiraError::Storage(format!("stored time is not RFC 3339: {e}")))
}

/// Reads the RFC 3339 time in column `idx` of a row; see [`parse_rfc3339`].
fn time_at(row: &rusqlite::Row<'_>, idx: usize) -> rusqlite::Result<DateTime<Utc>> {
    let raw: String = row.get(idx)?;
    DateTime::parse_from_rfc3339(&raw)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(idx, rusqlite::types::Type::Text, Box::new(e))
        })
}

/// Reads the optional RFC 3339 time in column `idx` of a row; see [`parse_rfc3339`].
fn opt_time_at(row: &rusqlite::Row<'_>, idx: usize) -> rusqlite::Result<Option<DateTime<Utc>>> {
    match row.get_ref(idx)? {
        rusqlite::types::ValueRef::Null => Ok(None),
        _ => time_at(row, idx).map(Some),
    }
}

fn build_literal_excerpt(text: &str, needle: &str, max_len: usize) -> String {
    // Lower-casing can change byte lengths (e.g. 'İ'), so map each byte of the
    // lowered text back to the index of the original character it came from.
    let mut lower_text = String::with_capacity(text.len());
    let mut source_char = Vec::with_capacity(text.len());
    for (idx, ch) in text.chars().enumerate() {
        for lowered in ch.to_lowercase() {
            lower_text.push(lowered);
            source_char.resize(lower_text.len(), idx);
        }
    }
    let lower_needle: String = needle.chars().flat_map(char::to_lowercase).collect();
    let Some(byte_pos) = lower_text.find(&lower_needle) else {
        return text.chars().take(max_len).collect();
    };
    let match_char = source_char.get(byte_pos).copied().unwrap_or(0);
    let start_char = match_char.saturating_sub(35);
    let snippet: String = text.chars().skip(start_char).take(max_len).collect();
    if start_char > 0 {
        format!("…{snippet}")
    } else {
        snippet
    }
}

#[cfg(test)]
mod repository_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use rusty_jira_adf::AdfDocument;

    fn sample_site(acc: &str, site: &str) -> AccountSite {
        AccountSite {
            account_id: AccountId::new(acc),
            site_id: SiteId::new(site),
            display_name: "Test Site".into(),
            base_url: "https://example.atlassian.net".into(),
            cloud_id: None,
            auth_mode: AuthMode::Demo,
            cache_config: CacheConfig {
                policy: CachePolicy::FullSelectedProjects,
                ..CacheConfig::default()
            },
            created_at: Utc::now(),
        }
    }

    fn sample_issue(site_id: &str, id: &str, key: &str, summary: &str, desc: &str) -> Issue {
        let now = Utc::now();
        Issue {
            site_id: SiteId::new(site_id),
            id: IssueId::new(id),
            key: IssueKey::new(key),
            project_id: ProjectId::new("10000"),
            project_key: ProjectKey::new("ARCH"),
            summary: summary.into(),
            description_adf: Some(AdfDocument::from_plain_text(desc).into_value()),
            status: Status {
                id: StatusId::new("3"),
                name: "In Progress".into(),
                category: StatusCategory::InProgress,
            },
            issue_type: IssueType {
                id: "10001".into(),
                name: "Story".into(),
                subtask: false,
                hierarchy_level: None,
            },
            priority: Some(Priority {
                id: "2".into(),
                name: "High".into(),
                icon_url: None,
            }),
            assignee: None,
            reporter: None,
            labels: vec!["backend".into()],
            fix_versions: Vec::new(),
            parent_key: None,
            due_date: None,
            created_at: now,
            updated_at: now,
            fetched_at: now,
            custom_fields: BTreeMap::new(),
            links: Vec::new(),
            comment_count: 0,
            capabilities: IssueCapabilities::default(),
        }
    }

    #[tokio::test]
    async fn issues_are_read_by_key_in_one_query_for_the_tenant_only() {
        let storage = SqliteStorage::open_in_memory().expect("open mem db");
        let mine = sample_site("acc-1", "site-1");
        let other = sample_site("acc-2", "site-1");
        for site in [&mine, &other] {
            storage
                .upsert_account_site(site.clone())
                .await
                .expect("site");
        }
        let issues: Vec<Issue> = (1..=3)
            .map(|n| sample_issue("site-1", &format!("{n}"), &format!("ARCH-{n}"), "s", "d"))
            .collect();
        storage
            .upsert_issues(
                mine.tenant_key(),
                CachePolicy::MetadataOnly,
                issues.to_vec(),
            )
            .await
            .expect("cache mine");
        storage
            .upsert_issues(
                other.tenant_key(),
                CachePolicy::MetadataOnly,
                vec![sample_issue("site-1", "9", "ARCH-9", "s", "d")],
            )
            .await
            .expect("cache another account's");

        let wanted = [
            IssueKey::new("arch-3"),
            IssueKey::new("ARCH-1"),
            IssueKey::new("ARCH-9"),
            IssueKey::new("ARCH-404"),
        ];
        let mut found: Vec<String> = storage
            .get_issues_by_keys(mine.tenant_key(), wanted.to_vec())
            .await
            .expect("read")
            .into_iter()
            .map(|i| i.key.as_str().to_owned())
            .collect();
        found.sort();
        assert_eq!(found, vec!["ARCH-1", "ARCH-3"]);
        assert!(
            storage
                .get_issues_by_keys(mine.tenant_key(), vec![])
                .await
                .expect("no keys")
                .is_empty()
        );
    }

    #[tokio::test]
    async fn fts5_transactional_index_comment_eviction_and_tenant_isolation() {
        let storage = SqliteStorage::open_in_memory().expect("open mem db");
        let s1 = sample_site("acc-1", "site-1");
        let s2 = sample_site("acc-2", "site-2");
        storage.upsert_account_site(s1.clone()).await.expect("s1");
        storage.upsert_account_site(s2.clone()).await.expect("s2");

        let t1 = s1.tenant_key();
        let t2 = s2.tenant_key();

        let issue1 = sample_issue(
            "site-1",
            "101",
            "ARCH-124",
            "GraphQL federation deadlock",
            "Investigate NullPointerException in com.example.Service",
        );
        let issue2 = sample_issue(
            "site-2",
            "202",
            "SEC-99",
            "Confidential incident",
            "Should never appear for tenant 1",
        );

        storage
            .upsert_issues(
                t1.clone(),
                CachePolicy::FullSelectedProjects,
                vec![issue1.clone()],
            )
            .await
            .expect("upsert t1");
        storage
            .upsert_issues(t2.clone(), CachePolicy::FullSelectedProjects, vec![issue2])
            .await
            .expect("upsert t2");

        // Add comment and verify FTS finds it
        let comment = Comment {
            id: CommentId::new("c-1"),
            issue_id: issue1.id.clone(),
            author: UserRef {
                account_id: UserAccountId::new("u-1"),
                display_name: "Alice".into(),
                email_address: None,
                avatar_url: None,
            },
            body_adf: AdfDocument::from_plain_text("Found spring.graphql timeout").into_value(),
            created_at: Utc::now(),
            updated_at: Utc::now(),
            fetched_at: Utc::now(),
        };
        storage
            .replace_issue_comments(
                t1.clone(),
                CachePolicy::FullSelectedProjects,
                issue1.id.clone(),
                issue1.key.clone(),
                issue1.project_key.clone(),
                vec![comment],
            )
            .await
            .expect("replace comments");

        let hits = storage
            .search_page(
                t1.clone(),
                TextMatch::Fts("\"spring.graphql\"".to_owned()),
                String::new(),
                SearchFilter::default(),
                true,
                20,
            )
            .await
            .map(|page| page.matches)
            .expect("fts comment hit");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].source_type, SearchFieldKind::Comment);

        // Tenant isolation: tenant 1 cannot see tenant 2's Confidential issue
        let leak = storage
            .search_page(
                t1.clone(),
                TextMatch::Fts("Confidential".to_owned()),
                String::new(),
                SearchFilter::default(),
                true,
                20,
            )
            .await
            .map(|page| page.matches)
            .expect("fts isolation");
        assert!(leak.is_empty());

        // Deleting comment atomically removes it from FTS5
        storage
            .replace_issue_comments(
                t1.clone(),
                CachePolicy::FullSelectedProjects,
                issue1.id.clone(),
                issue1.key.clone(),
                issue1.project_key.clone(),
                vec![],
            )
            .await
            .expect("evict comment");
        let after_delete = storage
            .search_page(
                t1.clone(),
                TextMatch::Fts("\"spring.graphql\"".to_owned()),
                String::new(),
                SearchFilter::default(),
                true,
                20,
            )
            .await
            .map(|page| page.matches)
            .expect("fts after delete");
        assert!(after_delete.is_empty());

        // Purge tenant 1 leaves tenant 2 intact
        storage
            .purge_tenant(t1.clone(), false)
            .await
            .expect("purge t1");
        assert!(
            storage
                .list_issues(t1.clone(), None, None, 10, 0)
                .await
                .expect("list t1")
                .is_empty()
        );
        assert_eq!(
            storage
                .list_issues(t2.clone(), None, None, 10, 0)
                .await
                .expect("list t2")
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn cache_policy_disabled_never_writes_issues() {
        let storage = SqliteStorage::open_in_memory().expect("open");
        let s1 = sample_site("acc-1", "site-1");
        storage.upsert_account_site(s1.clone()).await.expect("site");
        let t1 = s1.tenant_key();

        let issue = sample_issue("site-1", "101", "ARCH-1", "Secret", "Body");
        storage
            .upsert_issues(t1.clone(), CachePolicy::Disabled, vec![issue])
            .await
            .expect("no-op");
        assert!(
            storage
                .list_issues(t1.clone(), None, None, 10, 0)
                .await
                .expect("empty")
                .is_empty()
        );
    }
}
