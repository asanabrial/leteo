use super::*;

#[derive(Default)]
pub(super) struct BackgroundAutosync {
    shutdown: Option<tokio::sync::watch::Sender<bool>>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl BackgroundAutosync {
    /// Whether a loop actually started, rather than the configuration being
    /// absent or disabled.
    pub(super) fn is_running(&self) -> bool {
        self.handle.is_some()
    }

    pub(super) async fn shutdown(self) {
        if let Some(shutdown) = self.shutdown {
            let _ = shutdown.send(true);
        }
        if let Some(handle) = self.handle {
            // Joining a thread blocks, so it goes to the blocking pool instead
            // of stalling the runtime that is shutting down.
            let _ = tokio::task::spawn_blocking(move || handle.join()).await;
        }
    }
}

/// Starts cloud replication alongside `serve` and `mcp` when the persisted
/// configuration is complete and enabled.
///
/// The loop gets its own thread, its own single-threaded runtime, and its own
/// SQLite connection. rusqlite is synchronous and the store waits up to five
/// seconds for a write lock, so running the loop on the shared runtime would
/// let one contended `ack` block a worker that requests need — latency nobody
/// could explain from the outside. On its own thread it can block as long as
/// SQLite wants without touching the foreground.
pub(super) fn start_background_autosync(
    store_config: &StoreConfig,
    cloud_config_path: &Path,
) -> Result<BackgroundAutosync> {
    // An optional feature's configuration cannot take the memory tools away.
    // The error used to travel out of here and end `leteo mcp` and `leteo
    // serve` before any tool existed, with the reason on a stream most hosts
    // hide (#504). The servers run without replication instead, and `doctor`
    // and the session's opening block read the same sentence from
    // `ClientConfig::problem`.
    let config = match crate::cloud::ClientConfig::load(cloud_config_path) {
        Ok(config) => config,
        Err(error) => {
            tracing::warn!(%error, "cloud replication is off, and the memory tools are not");
            return Ok(BackgroundAutosync::default());
        }
    };
    if !config.is_runnable() {
        return Ok(BackgroundAutosync::default());
    }
    let store_config = store_config.clone();
    let (shutdown, receiver) = tokio::sync::watch::channel(false);
    let handle = std::thread::Builder::new()
        .name("leteo-autosync".to_owned())
        .spawn(move || {
            let runtime = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime,
                Err(error) => {
                    tracing::error!(%error, "background autosync could not start a runtime");
                    return;
                }
            };
            runtime.block_on(async move {
                let mut store = match Store::open(store_config) {
                    Ok(store) => store,
                    Err(error) => {
                        tracing::error!(%error, "background autosync could not open the store");
                        return;
                    }
                };
                let remote = match crate::cloud::RemoteClient::new(&config.server, &config.token) {
                    Ok(remote) => remote,
                    Err(error) => {
                        tracing::error!(%error, "background autosync could not reach the cloud");
                        return;
                    }
                };
                let autosync_config = crate::cloud::AutosyncConfig {
                    poll_interval: config.poll_interval(),
                    allowed_projects: config.projects.clone(),
                    ..crate::cloud::AutosyncConfig::default()
                };
                let mut autosync =
                    match crate::cloud::Autosync::new(&mut store, remote, autosync_config) {
                        Ok(autosync) => autosync,
                        Err(error) => {
                            tracing::error!(%error, "background autosync configuration is invalid");
                            return;
                        }
                    };
                if let Err(error) = autosync.run(receiver).await {
                    tracing::error!(%error, "background autosync stopped");
                }
            });
        })
        .context("start the background autosync thread")?;
    Ok(BackgroundAutosync {
        shutdown: Some(shutdown),
        handle: Some(handle),
    })
}

/// How the background backfill ends: a flag the loop checks, and the thread.
pub(super) struct BackgroundBackfill {
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl BackgroundBackfill {
    pub(super) fn shutdown(self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(handle) = self.handle {
            let _ = handle.join();
        }
    }
}

/// Fills the vectors an existing store is missing, in the background.
///
/// The search no longer builds vectors, so a store that predates that — or one
/// whose writes happened in a process where the model was never up — is served
/// by this instead. Its own thread and its own SQLite connection, like the
/// autosync loop and for the same reason: `keep_vectors` waits briefly for a
/// write lock, and doing that on a request's thread would be a latency nobody
/// could explain from the outside.
///
/// It never loads the model. The load is the one cost the semantic stage pays in
/// memory, and a session that never searches has no reason to pay it: this waits
/// until a search or a save has brought the model up, then drains what needs a
/// vector. `backfill_step` returns zero both when it is caught up and when the
/// model is not up, so the loop idles in either case and does the work the
/// moment the model appears.
pub(super) fn start_background_backfill(store_config: &StoreConfig) -> Result<BackgroundBackfill> {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    let store_config = store_config.clone();
    let stop = std::sync::Arc::new(AtomicBool::new(false));
    let flag = std::sync::Arc::clone(&stop);
    let handle = std::thread::Builder::new()
        .name("leteo-backfill".to_owned())
        .spawn(move || {
            let store = match Store::open(store_config) {
                Ok(store) => store,
                Err(error) => {
                    tracing::error!(%error, "background backfill could not open the store");
                    return;
                }
            };
            // How long to wait after a step: a full chunk means there is more to
            // do, so it comes back quickly; nothing to do means the store is
            // caught up or the model is not up, and it comes back rarely.
            const BUSY: Duration = Duration::from_secs(1);
            const IDLE: Duration = Duration::from_secs(30);
            while !flag.load(Ordering::Relaxed) {
                let wait = match store.backfill_step(256) {
                    Ok(0) => IDLE,
                    Ok(_) => BUSY,
                    Err(error) => {
                        tracing::debug!(%error, "the background backfill could not keep its vectors");
                        IDLE
                    }
                };
                // Sliced, so a shutdown does not wait out the whole interval.
                let deadline = Instant::now() + wait;
                while Instant::now() < deadline && !flag.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        })
        .context("start the background backfill thread")?;
    Ok(BackgroundBackfill {
        stop,
        handle: Some(handle),
    })
}

/// How many memories this store already holds, or `None` if it cannot be read.
///
/// `None` is not zero and callers must not flatten it into one. A first run has
/// no database and reads as `None`; so does a database another Leteo has open,
/// which on a machine where agents are running is most of the time, and so does
/// one that is damaged. Deciding anything by treating those as "empty" decides
/// it about a store that may hold everything somebody has.
pub(super) fn stored_observations(cli: &Cli) -> Option<i64> {
    store_config(cli)
        .ok()
        .and_then(|config| Store::open(config).ok())
        .and_then(|store| store.stats().ok())
        .map(|stats| stats.total_observations)
}

/// Whether this store is known to hold nothing.
///
/// The question the Engram offer turns on, and it used to be asked wrong — by
/// reading "could not tell" as "nothing there". `Some(0)` is the only answer
/// that means empty: a database another Leteo happens to have open reads
/// exactly like a missing one, and offering to migrate Engram over the top of
/// either is the mistake this guards.
pub(super) fn store_is_known_empty(cli: &Cli) -> bool {
    stored_observations(cli) == Some(0)
}

/// The live memories this store already holds, per recorded stem language code,
/// or `None` when the store could not be read.
///
/// The memory-language warning turns on this, and `None` keeps it: a store
/// nobody could read may hold every memory somebody has, so the wizard warns
/// without a count rather than staying quiet about what it cannot see.
pub(super) fn stored_language_counts(cli: &Cli) -> Option<Vec<(String, i64)>> {
    store_config(cli)
        .ok()
        .and_then(|config| Store::open(config).ok())
        .and_then(|store| store.stem_language_counts().ok())
}

/// Describes an Engram installation worth adopting, when there is one.
///
/// Only offered while this Leteo store is still empty. Once someone has their
/// own memories here, adoption would refuse anyway, and suggesting it would be
/// an invitation to lose them.
pub(super) fn engram_offer(cli: &Cli) -> Option<serde_json::Value> {
    let found = crate::engram::inspect(&crate::engram::default_database()?).ok()?;
    if found.is_empty() {
        return None;
    }
    // Three answers, the same three `adopt` itself insists on: no database
    // here, a database that says it is empty, and a database nobody could
    // read. Only the first two are an invitation. The third used to count as
    // empty, so a store held open by another Leteo — which on a machine with
    // agents running is most of the time — was offered a migration over the
    // top of it. Adoption would refuse, but only after somebody had been told
    // to try.
    let target = store_config(cli).ok()?.database_path;
    if target.is_file() && !store_is_known_empty(cli) {
        return None;
    }
    Some(serde_json::json!({
        "detected": true,
        "database": found.database,
        "observations": found.observations,
        "sessions": found.sessions,
        "prompts": found.prompts,
        "relations": found.relations,
        "adopt_with": "leteo import --from-engram",
        "preview_with": "leteo import --from-engram --dry-run",
    }))
}

/// Installs the semantic model when no verified one is found, for `leteo setup`.
///
/// The same call `leteo model install` makes, for the same reason and with no
/// notion of how the binary got here: an install that came with the model finds
/// it and does nothing, and every other one fetches it. Setup never fails over
/// it -- the stage is optional and search works without it -- but it says what
/// happened and what to run, on stderr, because stdout is JSON something may be
/// reading. Not on a dry run, which must change nothing, and not when the
/// `semantic_search` setting turned the stage off.
pub(super) async fn ensure_model(cli: &Cli, dry_run: bool) {
    let Ok(data_dir) = data_directory(cli) else {
        return;
    };
    if !crate::settings::load(&data_dir).semantic_search() {
        return;
    }
    let explicit = crate::semantic::explicit_dir();
    let status = crate::semantic::status(&data_dir, explicit.as_deref());
    if matches!(status, crate::semantic::Status::Verified(_)) {
        return;
    }
    if dry_run {
        eprintln!(
            "leteo setup: {} (not installing: dry run)",
            status.explain()
        );
        return;
    }
    eprintln!("leteo setup: installing the semantic search model (13 MB)...");
    let base = crate::semantic::install::release_base(None);
    match crate::semantic::install::from_release(&base, &data_dir).await {
        Ok(installed) => eprintln!(
            "leteo setup: installed at {}",
            installed.directory.display()
        ),
        Err(error) => eprintln!(
            "leteo setup: the semantic model was not installed ({error:#}); search works by words only until it is -- run `leteo model install`, or `leteo model install --from <directory>` without a network"
        ),
    }
}

pub(super) fn data_directory(cli: &Cli) -> Result<PathBuf> {
    store_config(cli)?
        .database_path
        .parent()
        .map(Path::to_path_buf)
        .context("the Leteo database path has no parent directory")
}

pub(super) fn store_config(cli: &Cli) -> Result<StoreConfig> {
    let environment = |name: &str| {
        std::env::var_os(name)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    };
    store_config_from(
        cli,
        environment("LETEO_DATABASE"),
        environment("LETEO_DATA_DIR"),
    )
}

/// Where the store lives: anything typed on the command line beats anything
/// inherited from the environment.
///
/// Clap used to fill `cli.database` from `LETEO_DATABASE` itself, which made an
/// inherited variable indistinguishable from a flag, so `--data-dir B` was
/// silently overruled and `leteo --data-dir B stats` reported the contents of
/// the store the variable named, creating nothing in B. The environment is read
/// here instead, after both flags have had their say.
fn store_config_from(
    cli: &Cli,
    env_database: Option<PathBuf>,
    env_data_dir: Option<PathBuf>,
) -> Result<StoreConfig> {
    if let Some(database) = &cli.database {
        return Ok(StoreConfig::new(absolutize(database)?));
    }
    if let Some(data_dir) = &cli.data_dir {
        return Ok(StoreConfig::in_data_dir(absolutize(data_dir)?));
    }
    if let Some(database) = &env_database {
        return Ok(StoreConfig::new(absolutize(database)?));
    }
    let data_dir = match &env_data_dir {
        Some(path) => absolutize(path)?,
        None => crate::paths::home_dir()
            .context("resolve home directory")?
            .join(".leteo"),
    };
    Ok(StoreConfig::in_data_dir(data_dir))
}

pub(super) fn absolutize(path: &PathBuf) -> Result<PathBuf> {
    if path.is_absolute() {
        return Ok(path.clone());
    }
    Ok(std::env::current_dir()?.join(path))
}

pub(super) fn print_json(value: &impl serde::Serialize) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cli_for(database: &std::path::Path) -> Cli {
        Cli {
            data_dir: None,
            database: Some(database.to_path_buf()),
            command: crate::cli::args::Command::Doctor {
                check: None,
                project: None,
                repair: false,
                citations: false,
            },
        }
    }

    #[test]
    fn a_flag_names_the_store_before_the_environment_does() {
        // Under a temporary directory rather than `/flag/dir`: a path with no
        // drive is not absolute on Windows, where it came back as
        // `D:/flag/dir` and the comparison failed on the drive alone.
        let temp = tempfile::tempdir().unwrap();
        let flag_dir = temp.path().join("flag");
        let flag_database = temp.path().join("flag-store.db");
        let env_database = temp.path().join("env-store.db");
        let env_dir = temp.path().join("env");
        let cli = |data_dir: Option<&Path>, database: Option<&Path>| Cli {
            data_dir: data_dir.map(Path::to_path_buf),
            database: database.map(Path::to_path_buf),
            ..cli_for(Path::new("unused"))
        };
        let path = |cli: &Cli, database: Option<&Path>| {
            store_config_from(cli, database.map(Path::to_path_buf), Some(env_dir.clone()))
                .unwrap()
                .database_path
        };

        assert_eq!(
            path(&cli(Some(&flag_dir), None), Some(&env_database)),
            flag_dir.join("leteo.db")
        );
        assert_eq!(
            path(
                &cli(Some(&flag_dir), Some(&flag_database)),
                Some(&env_database)
            ),
            flag_database
        );
        assert_eq!(
            path(&cli(None, None), Some(&env_database)),
            env_database,
            "no flag: the more specific variable wins"
        );
        assert_eq!(path(&cli(None, None), None), env_dir.join("leteo.db"));
    }

    /// A store nobody can read is not an empty store.
    ///
    /// Both decisions this answer feeds got it wrong at once while `None` was
    /// flattened to zero. The setup wizard offered to migrate an Engram
    /// installation over the top of a database it had merely failed to open —
    /// and, because "empty" is also what suppresses it, withheld the warning
    /// that choosing a language leaves everything already saved in whatever
    /// language it was written in.
    ///
    /// It is not a rare state. A database another Leteo has open reads exactly
    /// like this, and on a machine with agents running that is most of the day.
    #[test]
    fn a_store_that_cannot_be_read_is_not_reported_as_empty() {
        let temp = tempfile::tempdir().unwrap();

        // No file at all: a genuine first run, and the only case where "there
        // is nothing here" is the truth.
        let missing = temp.path().join("absent.db");
        assert_eq!(stored_observations(&cli_for(&missing)), Some(0));

        // A file that is not a database. Damaged, half-written, or held by
        // something else — from here they are the same answer: no answer.
        let unreadable = temp.path().join("unreadable.db");
        std::fs::write(&unreadable, b"this is not a SQLite database").unwrap();
        assert_eq!(
            stored_observations(&cli_for(&unreadable)),
            None,
            "an unreadable store has to say so rather than say zero"
        );

        // And the decision both setup steps turn on. Asserting here rather
        // than on `engram_offer`: that one bails early when the machine has no
        // Engram installation worth adopting, so on most machines it would
        // pass without ever reaching the question being asked.
        assert!(
            store_is_known_empty(&cli_for(&missing)),
            "a first run with no database is the one case that is truly empty"
        );
        assert!(
            !store_is_known_empty(&cli_for(&unreadable)),
            "a database nobody could open must not count as an empty one"
        );
    }
}
