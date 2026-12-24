//! SQLite-WAL leased worker queue for Tier-2 fallback OCR / VLM jobs.
//!
//! Keeps a dedicated `ocr_jobs` table idempotently initialized with WAL + `busy_timeout = 5000`
//! and uses `BEGIN IMMEDIATE` transactions so multiple worker threads or processes cannot double-lease
//! the same job. Expired leases are atomically reclaimed (or transitioned to `dead` when
//! `attempts >= max_attempts`) during `lease_next_job`.

use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Mutex;
use thiserror::Error;
use uuid::Uuid;

pub const VALID_LICENSE_TAGS: [&str; 4] =
    ["synthetic", "public_domain", "restricted_local", "private"];

pub const DEFAULT_MAX_ATTEMPTS: u32 = 3;
pub const DEFAULT_LEASE_SECS: i64 = 60;
pub const DEFAULT_BACKOFF_SECS: i64 = 30;

const MAX_BACKOFF_SHIFT: u32 = 16;

fn default_max_attempts() -> u32 {
    DEFAULT_MAX_ATTEMPTS
}

#[derive(Debug, Error)]
pub enum JobError {
    #[error("job `{0}` not found")]
    NotFound(String),
    #[error("worker mismatch for job `{job_id}`")]
    WorkerMismatch { job_id: String },
    #[error("lease expired for job `{job_id}` (expired at {lease_expires_at}, now {now_epoch})")]
    LeaseExpired {
        job_id: String,
        lease_expires_at: i64,
        now_epoch: i64,
    },
    #[error("job `{job_id}` is not leased (current status: `{status}`)")]
    InvalidState { job_id: String, status: String },
    #[error("invalid job request: {0}")]
    InvalidInput(String),
    #[error("sqlite error: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    Pending,
    Leased,
    Done,
    Failed,
    Dead,
}

impl JobStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Leased => "leased",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Dead => "dead",
        }
    }

    pub fn from_db(s: &str) -> Result<Self, JobError> {
        match s {
            "pending" => Ok(Self::Pending),
            "leased" => Ok(Self::Leased),
            "done" => Ok(Self::Done),
            "failed" => Ok(Self::Failed),
            "dead" => Ok(Self::Dead),
            other => Err(JobError::InvalidInput(format!("unknown job status `{other}`"))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OcrJob {
    pub id: String,
    pub document_id: String,
    pub page_number: u32,
    pub bbox_json: Option<String>,
    pub backend: String,
    pub license_tag: String,
    pub status: JobStatus,
    pub worker_id: Option<String>,
    pub lease_expires_at: Option<i64>,
    pub attempts: u32,
    pub max_attempts: u32,
    pub last_error: Option<String>,
    pub result_text: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnqueueJobRequest {
    pub document_id: String,
    pub page_number: u32,
    #[serde(default)]
    pub bbox_json: Option<String>,
    pub backend: String,
    pub license_tag: String,
    #[serde(default = "default_max_attempts")]
    pub max_attempts: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobStats {
    pub pending: u64,
    pub leased: u64,
    pub done: u64,
    pub failed: u64,
    pub dead: u64,
    pub total: u64,
}

pub struct JobQueue {
    conn: Mutex<Connection>,
}

impl JobQueue {
    pub fn open(db_path: &Path) -> Result<Self, JobError> {
        if let Some(parent) = db_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(db_path)?;
        let queue = Self {
            conn: Mutex::new(conn),
        };
        queue.init_schema()?;
        Ok(queue)
    }

    fn init_schema(&self) -> Result<(), JobError> {
        let conn = self.conn.lock().unwrap();
        conn.execute_batch(
            r#"
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;
            PRAGMA busy_timeout = 5000;

            CREATE TABLE IF NOT EXISTS ocr_jobs (
                id TEXT PRIMARY KEY,
                document_id TEXT NOT NULL,
                page_number INTEGER NOT NULL,
                bbox_json TEXT,
                backend TEXT NOT NULL,
                license_tag TEXT NOT NULL,
                status TEXT NOT NULL CHECK (status IN ('pending', 'leased', 'done', 'failed', 'dead')),
                worker_id TEXT,
                lease_expires_at INTEGER,
                attempts INTEGER NOT NULL DEFAULT 0,
                max_attempts INTEGER NOT NULL DEFAULT 3 CHECK (max_attempts >= 1),
                last_error TEXT,
                result_text TEXT,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_ocr_jobs_sched
                ON ocr_jobs(status, lease_expires_at, created_at);
            "#,
        )?;
        Ok(())
    }

    pub fn enqueue_job(&self, req: &EnqueueJobRequest, now_epoch: i64) -> Result<OcrJob, JobError> {
        let document_id = req.document_id.trim();
        if document_id.is_empty() {
            return Err(JobError::InvalidInput("document_id must not be empty".to_string()));
        }
        if req.page_number == 0 {
            return Err(JobError::InvalidInput("page_number must be >= 1".to_string()));
        }
        let backend = req.backend.trim();
        if backend.is_empty() {
            return Err(JobError::InvalidInput("backend must not be empty".to_string()));
        }
        let license_tag = req.license_tag.trim();
        if !VALID_LICENSE_TAGS.contains(&license_tag) {
            return Err(JobError::InvalidInput(format!(
                "license_tag `{license_tag}` must be one of: {}",
                VALID_LICENSE_TAGS.join(", ")
            )));
        }
        if req.max_attempts == 0 {
            return Err(JobError::InvalidInput("max_attempts must be >= 1".to_string()));
        }
        let bbox_json = match req.bbox_json.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(raw) => {
                serde_json::from_str::<serde_json::Value>(raw).map_err(|e| {
                    JobError::InvalidInput(format!("bbox_json must be valid JSON: {e}"))
                })?;
                Some(raw.to_string())
            }
            None => None,
        };

        let id = Uuid::new_v4().to_string();
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO ocr_jobs (
                 id, document_id, page_number, bbox_json, backend, license_tag,
                 status, worker_id, lease_expires_at, attempts, max_attempts,
                 last_error, result_text, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'pending', NULL, NULL, 0, ?7, NULL, NULL, ?8, ?8)",
            params![
                id,
                document_id,
                i64::from(req.page_number),
                bbox_json,
                backend,
                license_tag,
                i64::from(req.max_attempts),
                now_epoch,
            ],
        )?;

        Ok(OcrJob {
            id,
            document_id: document_id.to_string(),
            page_number: req.page_number,
            bbox_json,
            backend: backend.to_string(),
            license_tag: license_tag.to_string(),
            status: JobStatus::Pending,
            worker_id: None,
            lease_expires_at: None,
            attempts: 0,
            max_attempts: req.max_attempts,
            last_error: None,
            result_text: None,
            created_at: now_epoch,
            updated_at: now_epoch,
        })
    }

    /// Atomically reclaim expired leases (and elapsed retry backoffs), then lease the oldest
    /// `pending` job inside a single `BEGIN IMMEDIATE` transaction.
    pub fn lease_next_job(
        &self,
        worker_id: &str,
        lease_secs: i64,
        now_epoch: i64,
    ) -> Result<Option<OcrJob>, JobError> {
        let worker_id = worker_id.trim();
        if worker_id.is_empty() {
            return Err(JobError::InvalidInput("worker_id must not be empty".to_string()));
        }
        if lease_secs <= 0 {
            return Err(JobError::InvalidInput("lease_secs must be > 0".to_string()));
        }

        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        // 1a. Expired leases that exhausted max_attempts become dead.
        tx.execute(
            "UPDATE ocr_jobs
             SET status = 'dead',
                 worker_id = NULL,
                 lease_expires_at = NULL,
                 last_error = COALESCE(last_error, 'lease expired after max_attempts'),
                 updated_at = ?1
             WHERE status = 'leased'
               AND lease_expires_at IS NOT NULL
               AND lease_expires_at <= ?1
               AND attempts >= max_attempts",
            params![now_epoch],
        )?;

        // 1b. Expired leases with remaining attempts return to pending.
        tx.execute(
            "UPDATE ocr_jobs
             SET status = 'pending',
                 worker_id = NULL,
                 lease_expires_at = NULL,
                 updated_at = ?1
             WHERE status = 'leased'
               AND lease_expires_at IS NOT NULL
               AND lease_expires_at <= ?1
               AND attempts < max_attempts",
            params![now_epoch],
        )?;

        // 1c. Failed jobs whose exponential backoff window has elapsed return to pending.
        tx.execute(
            "UPDATE ocr_jobs
             SET status = 'pending',
                 worker_id = NULL,
                 lease_expires_at = NULL,
                 updated_at = ?1
             WHERE status = 'failed'
               AND lease_expires_at IS NOT NULL
               AND lease_expires_at <= ?1",
            params![now_epoch],
        )?;

        // 2. Pick oldest pending job (FIFO by created_at, tie-broken by rowid).
        let candidate_id: Option<String> = tx
            .query_row(
                "SELECT id FROM ocr_jobs
                 WHERE status = 'pending'
                 ORDER BY created_at ASC, rowid ASC
                 LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()?;

        let Some(job_id) = candidate_id else {
            tx.commit()?;
            return Ok(None);
        };

        let expires_at = now_epoch.saturating_add(lease_secs);
        let updated = tx.execute(
            "UPDATE ocr_jobs
             SET status = 'leased',
                 worker_id = ?2,
                 lease_expires_at = ?3,
                 attempts = attempts + 1,
                 updated_at = ?4
             WHERE id = ?1 AND status = 'pending'",
            params![job_id, worker_id, expires_at, now_epoch],
        )?;
        if updated != 1 {
            tx.commit()?;
            return Ok(None);
        }

        let job = query_job_tx(&tx, &job_id)?
            .ok_or_else(|| JobError::NotFound(job_id.clone()))?;
        tx.commit()?;
        Ok(Some(job))
    }

    /// Mark a leased job as `done`. Rejects wrong worker, expired lease, or non-leased state.
    pub fn complete_job(
        &self,
        job_id: &str,
        worker_id: &str,
        result_text: &str,
        now_epoch: i64,
    ) -> Result<OcrJob, JobError> {
        let worker_id = worker_id.trim();
        if worker_id.is_empty() {
            return Err(JobError::InvalidInput("worker_id must not be empty".to_string()));
        }

        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        validate_active_lease(&tx, job_id, worker_id, now_epoch)?;

        tx.execute(
            "UPDATE ocr_jobs
             SET status = 'done',
                 lease_expires_at = NULL,
                 result_text = ?3,
                 last_error = NULL,
                 updated_at = ?4
             WHERE id = ?1 AND status = 'leased' AND worker_id = ?2",
            params![job_id, worker_id, result_text, now_epoch],
        )?;

        let job = query_job_tx(&tx, job_id)?
            .ok_or_else(|| JobError::NotFound(job_id.to_string()))?;
        tx.commit()?;
        Ok(job)
    }

    /// Record a failed attempt on a leased job. Applies exponential backoff (`backoff_secs * 2^(attempts-1)`)
    /// or transitions directly to `dead` when `attempts >= max_attempts`.
    pub fn fail_job(
        &self,
        job_id: &str,
        worker_id: &str,
        error: &str,
        backoff_secs: i64,
        now_epoch: i64,
    ) -> Result<OcrJob, JobError> {
        let worker_id = worker_id.trim();
        if worker_id.is_empty() {
            return Err(JobError::InvalidInput("worker_id must not be empty".to_string()));
        }
        if backoff_secs < 0 {
            return Err(JobError::InvalidInput("backoff_secs must be >= 0".to_string()));
        }

        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (attempts, max_attempts) = validate_active_lease(&tx, job_id, worker_id, now_epoch)?;

        if attempts >= max_attempts {
            tx.execute(
                "UPDATE ocr_jobs
                 SET status = 'dead',
                     worker_id = NULL,
                     lease_expires_at = NULL,
                     last_error = ?3,
                     updated_at = ?4
                 WHERE id = ?1 AND status = 'leased' AND worker_id = ?2",
                params![job_id, worker_id, error, now_epoch],
            )?;
        } else {
            let shift = attempts.saturating_sub(1).min(MAX_BACKOFF_SHIFT);
            let delay = backoff_secs.saturating_mul(1_i64 << shift);
            let retry_at = now_epoch.saturating_add(delay);
            tx.execute(
                "UPDATE ocr_jobs
                 SET status = 'failed',
                     worker_id = NULL,
                     lease_expires_at = ?3,
                     last_error = ?4,
                     updated_at = ?5
                 WHERE id = ?1 AND status = 'leased' AND worker_id = ?2",
                params![job_id, worker_id, retry_at, error, now_epoch],
            )?;
        }

        let job = query_job_tx(&tx, job_id)?
            .ok_or_else(|| JobError::NotFound(job_id.to_string()))?;
        tx.commit()?;
        Ok(job)
    }

    pub fn get_job(&self, job_id: &str) -> Result<Option<OcrJob>, JobError> {
        let conn = self.conn.lock().unwrap();
        query_job_conn(&conn, job_id)
    }

    pub fn stats(&self) -> Result<JobStats, JobError> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT status, COUNT(*) FROM ocr_jobs GROUP BY status")?;
        let mut stats = JobStats::default();
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
        for row in rows {
            let (status, count) = row?;
            let count = count.max(0) as u64;
            match status.as_str() {
                "pending" => stats.pending = count,
                "leased" => stats.leased = count,
                "done" => stats.done = count,
                "failed" => stats.failed = count,
                "dead" => stats.dead = count,
                _ => {}
            }
            stats.total = stats.total.saturating_add(count);
        }
        Ok(stats)
    }
}

struct LeaseRow {
    status: String,
    worker_id: Option<String>,
    lease_expires_at: Option<i64>,
    attempts: i64,
    max_attempts: i64,
}

fn validate_active_lease(
    tx: &rusqlite::Transaction<'_>,
    job_id: &str,
    worker_id: &str,
    now_epoch: i64,
) -> Result<(u32, u32), JobError> {
    let row = tx
        .query_row(
            "SELECT status, worker_id, lease_expires_at, attempts, max_attempts
             FROM ocr_jobs WHERE id = ?1",
            params![job_id],
            |r| {
                Ok(LeaseRow {
                    status: r.get(0)?,
                    worker_id: r.get(1)?,
                    lease_expires_at: r.get(2)?,
                    attempts: r.get(3)?,
                    max_attempts: r.get(4)?,
                })
            },
        )
        .optional()?;

    let Some(LeaseRow {
        status,
        worker_id: current_worker,
        lease_expires_at,
        attempts,
        max_attempts,
    }) = row
    else {
        return Err(JobError::NotFound(job_id.to_string()));
    };
    if status != "leased" {
        return Err(JobError::InvalidState {
            job_id: job_id.to_string(),
            status,
        });
    }
    if current_worker.as_deref() != Some(worker_id) {
        return Err(JobError::WorkerMismatch {
            job_id: job_id.to_string(),
        });
    }
    if let Some(exp) = lease_expires_at
        && exp <= now_epoch
    {
        return Err(JobError::LeaseExpired {
            job_id: job_id.to_string(),
            lease_expires_at: exp,
            now_epoch,
        });
    }
    Ok((attempts.max(0) as u32, max_attempts.max(1) as u32))
}

const SELECT_JOB_SQL: &str = "\
    SELECT id, document_id, page_number, bbox_json, backend, license_tag,
           status, worker_id, lease_expires_at, attempts, max_attempts,
           last_error, result_text, created_at, updated_at
    FROM ocr_jobs
    WHERE id = ?1";

fn query_job_tx(tx: &rusqlite::Transaction<'_>, job_id: &str) -> Result<Option<OcrJob>, JobError> {
    match tx.query_row(SELECT_JOB_SQL, params![job_id], row_to_job) {
        Ok(job) => Ok(Some(job)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn query_job_conn(conn: &Connection, job_id: &str) -> Result<Option<OcrJob>, JobError> {
    match conn.query_row(SELECT_JOB_SQL, params![job_id], row_to_job) {
        Ok(job) => Ok(Some(job)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn row_to_job(r: &Row<'_>) -> rusqlite::Result<OcrJob> {
    let status_str: String = r.get(6)?;
    let status = JobStatus::from_db(&status_str).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(
            6,
            rusqlite::types::Type::Text,
            Box::new(e),
        )
    })?;
    Ok(OcrJob {
        id: r.get(0)?,
        document_id: r.get(1)?,
        page_number: r.get::<_, i64>(2)?.max(0) as u32,
        bbox_json: r.get(3)?,
        backend: r.get(4)?,
        license_tag: r.get(5)?,
        status,
        worker_id: r.get(7)?,
        lease_expires_at: r.get(8)?,
        attempts: r.get::<_, i64>(9)?.max(0) as u32,
        max_attempts: r.get::<_, i64>(10)?.max(1) as u32,
        last_error: r.get(11)?,
        result_text: r.get(12)?,
        created_at: r.get(13)?,
        updated_at: r.get(14)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::thread;
    use tempfile::tempdir;

    fn sample_req(doc_id: &str, page: u32, max_attempts: u32) -> EnqueueJobRequest {
        EnqueueJobRequest {
            document_id: doc_id.to_string(),
            page_number: page,
            bbox_json: Some(r#"{"x0":0.1,"y0":0.2,"x1":0.9,"y1":0.3}"#.to_string()),
            backend: "tesseract".to_string(),
            license_tag: "synthetic".to_string(),
            max_attempts,
        }
    }

    #[test]
    fn enqueue_lease_complete_happy_path() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("jobs.sqlite");
        let q = JobQueue::open(&db_path).unwrap();

        let enq1 = q.enqueue_job(&sample_req("doc-1", 1, 3), 1000).unwrap();
        let enq2 = q.enqueue_job(&sample_req("doc-1", 2, 3), 1001).unwrap();
        assert_eq!(enq1.status, JobStatus::Pending);

        let leased = q.lease_next_job("worker-a", 60, 1005).unwrap().unwrap();
        assert_eq!(leased.id, enq1.id, "must lease oldest pending job first");
        assert_eq!(leased.status, JobStatus::Leased);
        assert_eq!(leased.worker_id.as_deref(), Some("worker-a"));
        assert_eq!(leased.lease_expires_at, Some(1065));
        assert_eq!(leased.attempts, 1);

        let done = q.complete_job(&leased.id, "worker-a", "नेपाल", 1020).unwrap();
        assert_eq!(done.status, JobStatus::Done);
        assert_eq!(done.result_text.as_deref(), Some("नेपाल"));
        assert_eq!(done.lease_expires_at, None);

        let next = q.lease_next_job("worker-b", 60, 1021).unwrap().unwrap();
        assert_eq!(next.id, enq2.id);

        let stats = q.stats().unwrap();
        assert_eq!(
            stats,
            JobStats {
                pending: 0,
                leased: 1,
                done: 1,
                failed: 0,
                dead: 0,
                total: 2,
            }
        );
    }

    #[test]
    fn double_lease_exclusion_across_threads() {
        let dir = tempdir().unwrap();
        let db_path = Arc::new(dir.path().join("jobs.sqlite"));
        let setup = JobQueue::open(&db_path).unwrap();
        let job = setup.enqueue_job(&sample_req("doc-race", 1, 3), 2000).unwrap();
        drop(setup);

        let mut handles = Vec::new();
        for idx in 0..8 {
            let path = Arc::clone(&db_path);
            handles.push(thread::spawn(move || {
                let q = JobQueue::open(&path).unwrap();
                q.lease_next_job(&format!("worker-{idx}"), 60, 2001).unwrap()
            }));
        }

        let winners: Vec<OcrJob> = handles
            .into_iter()
            .filter_map(|h| h.join().unwrap())
            .collect();
        assert_eq!(winners.len(), 1, "exactly one worker must acquire the lease");
        assert_eq!(winners[0].id, job.id);
    }

    #[test]
    fn expired_lease_is_reclaimed_and_exhausted_lease_dies() {
        let dir = tempdir().unwrap();
        let q = JobQueue::open(&dir.path().join("jobs.sqlite")).unwrap();
        let job = q.enqueue_job(&sample_req("doc-exp", 1, 2), 100).unwrap();

        let first = q.lease_next_job("w1", 30, 100).unwrap().unwrap();
        assert_eq!(first.id, job.id);
        assert_eq!(first.attempts, 1);
        assert_eq!(first.lease_expires_at, Some(130));

        // Before expiry: nothing available.
        assert!(q.lease_next_job("w2", 30, 129).unwrap().is_none());

        // At expiry: reclaimed and leased to w2.
        let second = q.lease_next_job("w2", 30, 130).unwrap().unwrap();
        assert_eq!(second.id, job.id);
        assert_eq!(second.worker_id.as_deref(), Some("w2"));
        assert_eq!(second.attempts, 2);

        // Old worker cannot complete after expiry/re-lease.
        assert!(matches!(
            q.complete_job(&job.id, "w1", "stale", 131),
            Err(JobError::WorkerMismatch { .. })
        ));

        // Once second lease expires at 160 with attempts == max_attempts == 2, job becomes dead.
        assert!(q.lease_next_job("w3", 30, 160).unwrap().is_none());
        let stored = q.get_job(&job.id).unwrap().unwrap();
        assert_eq!(stored.status, JobStatus::Dead);
        assert_eq!(stored.worker_id, None);
    }

    #[test]
    fn wrong_worker_expired_and_non_leased_complete_rejected() {
        let dir = tempdir().unwrap();
        let q = JobQueue::open(&dir.path().join("jobs.sqlite")).unwrap();
        let job = q.enqueue_job(&sample_req("doc-reject", 1, 3), 500).unwrap();

        // Completing a pending job fails.
        assert!(matches!(
            q.complete_job(&job.id, "w1", "x", 501),
            Err(JobError::InvalidState { .. })
        ));

        let leased = q.lease_next_job("w1", 20, 500).unwrap().unwrap();
        // Wrong worker rejected.
        assert!(matches!(
            q.complete_job(&leased.id, "w2", "x", 505),
            Err(JobError::WorkerMismatch { .. })
        ));
        assert!(matches!(
            q.fail_job(&leased.id, "w2", "boom", 10, 505),
            Err(JobError::WorkerMismatch { .. })
        ));
        // Expired lease rejected even for original worker.
        assert!(matches!(
            q.complete_job(&leased.id, "w1", "late", 520),
            Err(JobError::LeaseExpired { .. })
        ));
        assert!(matches!(
            q.fail_job(&leased.id, "w1", "late-fail", 10, 520),
            Err(JobError::LeaseExpired { .. })
        ));

        // Unknown job rejected.
        assert!(matches!(
            q.complete_job("missing-id", "w1", "x", 505),
            Err(JobError::NotFound(_))
        ));

        // Valid completion then duplicate completion rejected as InvalidState.
        q.complete_job(&leased.id, "w1", "ok", 510).unwrap();
        assert!(matches!(
            q.complete_job(&leased.id, "w1", "dup", 511),
            Err(JobError::InvalidState { .. })
        ));
    }

    #[test]
    fn exponential_backoff_then_dead_transition() {
        let dir = tempdir().unwrap();
        let q = JobQueue::open(&dir.path().join("jobs.sqlite")).unwrap();
        let job = q.enqueue_job(&sample_req("doc-fail", 1, 3), 1000).unwrap();

        // Attempt 1 fails -> backoff = 10 * 2^0 = 10s (retry at 1010)
        let l1 = q.lease_next_job("w1", 60, 1000).unwrap().unwrap();
        assert_eq!(l1.id, job.id);
        assert_eq!(l1.attempts, 1);
        let f1 = q.fail_job(&l1.id, "w1", "timeout 1", 10, 1000).unwrap();
        assert_eq!(f1.status, JobStatus::Failed);
        assert_eq!(f1.lease_expires_at, Some(1010));
        assert_eq!(f1.last_error.as_deref(), Some("timeout 1"));
        assert!(q.lease_next_job("w1", 60, 1009).unwrap().is_none());

        // Attempt 2 fails -> backoff = 10 * 2^1 = 20s (retry at 1030)
        let l2 = q.lease_next_job("w1", 60, 1010).unwrap().unwrap();
        assert_eq!(l2.attempts, 2);
        let f2 = q.fail_job(&l2.id, "w1", "timeout 2", 10, 1010).unwrap();
        assert_eq!(f2.status, JobStatus::Failed);
        assert_eq!(f2.lease_expires_at, Some(1030));
        assert!(q.lease_next_job("w1", 60, 1029).unwrap().is_none());

        // Attempt 3 fails -> attempts == max_attempts == 3 -> dead
        let l3 = q.lease_next_job("w1", 60, 1030).unwrap().unwrap();
        assert_eq!(l3.attempts, 3);
        let f3 = q.fail_job(&l3.id, "w1", "fatal", 10, 1030).unwrap();
        assert_eq!(f3.status, JobStatus::Dead);
        assert_eq!(f3.lease_expires_at, None);
        assert_eq!(f3.worker_id, None);
        assert_eq!(f3.last_error.as_deref(), Some("fatal"));

        // Dead job is never re-leased.
        assert!(q.lease_next_job("w2", 60, 99999).unwrap().is_none());
        let stats = q.stats().unwrap();
        assert_eq!(stats.dead, 1);
        assert_eq!(stats.total, 1);
    }

    #[test]
    fn enqueue_rejects_invalid_inputs() {
        let dir = tempdir().unwrap();
        let q = JobQueue::open(&dir.path().join("jobs.sqlite")).unwrap();

        let mut bad_license = sample_req("doc-1", 1, 3);
        bad_license.license_tag = "unknown".to_string();
        assert!(matches!(
            q.enqueue_job(&bad_license, 100),
            Err(JobError::InvalidInput(_))
        ));

        let mut bad_page = sample_req("doc-1", 0, 3);
        bad_page.license_tag = "public_domain".to_string();
        assert!(matches!(
            q.enqueue_job(&bad_page, 100),
            Err(JobError::InvalidInput(_))
        ));

        let mut bad_bbox = sample_req("doc-1", 1, 3);
        bad_bbox.bbox_json = Some("{not-json".to_string());
        assert!(matches!(
            q.enqueue_job(&bad_bbox, 100),
            Err(JobError::InvalidInput(_))
        ));
    }
}
