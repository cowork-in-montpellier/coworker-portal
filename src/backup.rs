//! Daily backups of the modules' own SQLite databases (SUTOM, calendar, lunch), kept on the
//! same machine, in another directory.
//!
//! The databases run in WAL mode, so copying their files while the app writes can give a
//! broken copy. Each backup is instead made by SQLite itself with `VACUUM INTO`, which writes a
//! consistent snapshot to a single file. That file is then checked with
//! `PRAGMA integrity_check` before taking its final name: a backup on disk is always a sound
//! database. The `SQLITE_BACKUP_KEEP` (default 7, a week) most recent backups of each database are kept.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use chrono::NaiveDate;
use chrono_tz::Europe::Paris;
use sqlx::sqlite::{SqliteConnectOptions, SqliteConnection, SqliteJournalMode, SqlitePool};
use sqlx::{ConnectOptions, Connection};
use tokio_cron_scheduler::{Job, JobScheduler};

#[derive(Clone)]
pub struct Config {
    pub dir: PathBuf,
    pub cron: String,
    pub keep: usize,
}

impl Config {
    pub fn from_env() -> Result<Self> {
        Ok(Self {
            dir: std::env::var("SQLITE_BACKUP_DIR").unwrap_or_else(|_| "data/backups".into()).into(),
            // At night (Paris time), when nobody is using the portal.
            cron: std::env::var("SQLITE_BACKUP_CRON").unwrap_or_else(|_| "0 30 3 * * *".into()),
            keep: std::env::var("SQLITE_BACKUP_KEEP")
                .ok()
                .map(|v| v.parse())
                .transpose()
                .context("SQLITE_BACKUP_KEEP must be a number")?
                .unwrap_or(7),
        })
    }
}

/// Registers the daily backup of `databases`, given as (name, pool) pairs. The name is the
/// prefix of the backup files: `<name>-<YYYY-MM-DD>.db`.
pub async fn register(scheduler: &JobScheduler, config: Config, databases: Vec<(&'static str, SqlitePool)>) -> Result<()> {
    config.cron.parse::<croner::Cron>()
        .map_err(|e| anyhow::anyhow!("Invalid SQLITE_BACKUP_CRON {:?}: {}", config.cron, e))?;
    if config.keep == 0 {
        bail!("SQLITE_BACKUP_KEEP must be at least 1");
    }

    let cron = config.cron.clone();
    scheduler.add(Job::new_async_tz(&cron, Paris, move |_id, _sched| {
        let config = config.clone();
        let databases = databases.clone();
        Box::pin(async move {
            let today = chrono::Utc::now().with_timezone(&Paris).date_naive();
            for (name, pool) in &databases {
                match backup(pool, &config.dir, name, today, config.keep).await {
                    Ok(path) => tracing::info!(path = %path.display(), "SQLite backup done"),
                    Err(e) => tracing::error!(database = name, error = format!("{e:#}"), "SQLite backup failed"),
                }
            }
        })
    })?).await?;

    tracing::info!(cron, timezone = "Europe/Paris", "SQLite backup task registered");
    Ok(())
}

/// Backs `pool` up to `<dir>/<name>-<date>.db` (replacing a backup of the same day), checks
/// it, then deletes the oldest backups of that database beyond `keep`. Returns the backup's path.
pub async fn backup(pool: &SqlitePool, dir: &Path, name: &str, date: NaiveDate, keep: usize) -> Result<PathBuf> {
    std::fs::create_dir_all(dir).with_context(|| format!("Creating backup directory {dir:?}"))?;
    let path = dir.join(format!("{name}-{date}.db"));
    let tmp = dir.join(format!("{name}-{date}.db.tmp"));

    // `VACUUM INTO` refuses to write over an existing file, e.g. one left by an interrupted run.
    remove_if_exists(&tmp)?;
    let written = write_and_check(pool, &tmp).await;
    if let Err(e) = written {
        let _ = remove_if_exists(&tmp);
        return Err(e);
    }
    std::fs::rename(&tmp, &path).with_context(|| format!("Renaming {tmp:?} to {path:?}"))?;

    prune(dir, name, keep)?;
    Ok(path)
}

async fn write_and_check(pool: &SqlitePool, tmp: &Path) -> Result<()> {
    let target = tmp.to_str().with_context(|| format!("Backup path {tmp:?} is not valid UTF-8"))?;
    sqlx::query("VACUUM INTO ?").bind(target).execute(pool).await.context("VACUUM INTO")?;

    let mut conn = open(tmp).await.with_context(|| format!("Opening backup {tmp:?}"))?;
    let report: Vec<String> = sqlx::query_scalar("PRAGMA integrity_check").fetch_all(&mut conn).await?;
    conn.close().await?;

    if report != ["ok"] {
        bail!("Backup failed its integrity check: {}", report.join("; "));
    }
    Ok(())
}

/// Opens a backup file as it was written: a single file, without WAL, so that restoring it
/// is just copying it back.
async fn open(path: &Path) -> sqlx::Result<SqliteConnection> {
    SqliteConnectOptions::new().filename(path).journal_mode(SqliteJournalMode::Delete).connect().await
}

/// Deletes the oldest `<name>-<date>.db` files in `dir`, keeping the `keep` most recent ones.
fn prune(dir: &Path, name: &str, keep: usize) -> Result<()> {
    let prefix = format!("{name}-");
    let mut backups: Vec<PathBuf> = std::fs::read_dir(dir)?
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| {
            path.file_name().and_then(|f| f.to_str()).and_then(|f| f.strip_prefix(&prefix)).and_then(|f| f.strip_suffix(".db"))
                .is_some_and(|date| NaiveDate::parse_from_str(date, "%Y-%m-%d").is_ok())
        })
        .collect();
    // ISO dates sort like the days they name.
    backups.sort();
    let excess = backups.len().saturating_sub(keep);
    for old in &backups[..excess] {
        std::fs::remove_file(old).with_context(|| format!("Deleting old backup {old:?}"))?;
    }
    Ok(())
}

fn remove_if_exists(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e).with_context(|| format!("Deleting {path:?}")),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(test: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("coworker-portal-backup-{test}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn day(d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 12, d).unwrap()
    }

    /// A database like the real ones: a file in WAL mode, here in its own directory.
    async fn source(test: &str) -> SqlitePool {
        let dir = temp_dir(&format!("{test}-source"));
        let url = format!("sqlite:{}", dir.join("source.db").display());
        let pool = crate::sqlite::open(&url, "TEST_DATABASE_URL").await.unwrap();
        sqlx::query("CREATE TABLE room (id INTEGER PRIMARY KEY, name TEXT NOT NULL)").execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO room (name) VALUES ('Titanic'), ('Cloclostro')").execute(&pool).await.unwrap();
        pool
    }

    #[tokio::test]
    async fn backup_is_a_readable_copy() {
        let dir = temp_dir("copy");
        let pool = source("copy").await;

        let path = backup(&pool, &dir, "calendar", day(2), 14).await.unwrap();

        assert_eq!(path, dir.join("calendar-2026-12-02.db"));
        assert!(!dir.join("calendar-2026-12-02.db.tmp").exists());
        let mut conn = open(&path).await.unwrap();
        let names: Vec<String> = sqlx::query_scalar("SELECT name FROM room ORDER BY id").fetch_all(&mut conn).await.unwrap();
        assert_eq!(names, ["Titanic", "Cloclostro"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn same_day_backup_and_leftover_tmp_are_replaced() {
        let dir = temp_dir("replace");
        let pool = source("replace").await;
        backup(&pool, &dir, "calendar", day(2), 14).await.unwrap();
        std::fs::write(dir.join("calendar-2026-12-02.db.tmp"), "left by an interrupted run").unwrap();

        backup(&pool, &dir, "calendar", day(2), 14).await.unwrap();

        assert!(dir.join("calendar-2026-12-02.db").exists());
        assert!(!dir.join("calendar-2026-12-02.db.tmp").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn only_the_most_recent_backups_of_that_database_are_kept() {
        let dir = temp_dir("prune");
        let pool = source("prune").await;
        backup(&pool, &dir, "sutom", day(1), 2).await.unwrap();
        for d in 1..=4 {
            backup(&pool, &dir, "calendar", day(d), 2).await.unwrap();
        }

        let mut files: Vec<String> = std::fs::read_dir(&dir).unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        files.sort();
        assert_eq!(files, ["calendar-2026-12-03.db", "calendar-2026-12-04.db", "sutom-2026-12-01.db"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
