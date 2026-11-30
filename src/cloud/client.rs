use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::memory::normalize;

pub const CLIENT_CONFIG_FILE: &str = "cloud.json";
pub const DEFAULT_POLL_INTERVAL_SECONDS: u64 = 30;

/// Why a configuration file cannot be used.
///
/// Two ways, because `load` has two: a read that failed and a file that could
/// not be parsed. The type exists so `problem` and the servers describe the same
/// failure from one call rather than each reading and parsing the file on its
/// own (#667).
#[derive(Debug)]
pub enum ConfigError {
    Read {
        path: PathBuf,
        error: std::io::Error,
    },
    Parse {
        path: PathBuf,
        error: serde_json::Error,
    },
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Read { path, error } => {
                write!(formatter, "{} could not be read: {error}", path.display())
            }
            Self::Parse { path, error } => {
                write!(formatter, "{} could not be parsed: {error}", path.display())
            }
        }
    }
}

impl std::error::Error for ConfigError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Read { error, .. } => Some(error),
            Self::Parse { error, .. } => Some(error),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ClientConfig {
    pub server: String,
    pub token: String,
    pub projects: Vec<String>,
    pub poll_interval_seconds: Option<u64>,
    pub enabled: bool,
    /// Whether `token` came from `LETEO_CLOUD_TOKEN` rather than from the file.
    ///
    /// The environment is where a person puts a credential they mean to keep
    /// off disk. Loading it into the struct is right — the client has to use
    /// it — but the next `cloud enroll` or `cloud config set` wrote the whole
    /// struct back, so a token left out of `cloud.json` on purpose reappeared
    /// in it. `save` omits a token this flag marks, and `set_token` is the one
    /// thing that clears it.
    #[serde(skip)]
    token_from_environment: bool,
}

impl ClientConfig {
    pub fn path_in(data_directory: impl AsRef<Path>) -> PathBuf {
        data_directory.as_ref().join(CLIENT_CONFIG_FILE)
    }

    pub fn load(path: impl AsRef<Path>) -> std::result::Result<Self, ConfigError> {
        let path = path.as_ref();
        let mut config = match std::fs::read(path) {
            Ok(content) => {
                serde_json::from_slice::<Self>(&content).map_err(|error| ConfigError::Parse {
                    path: path.to_path_buf(),
                    error,
                })?
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(error) => {
                return Err(ConfigError::Read {
                    path: path.to_path_buf(),
                    error,
                });
            }
        };
        config.apply_environment();
        config.normalize();
        Ok(config)
    }

    /// What stops this file being used, if anything, in a sentence somebody can
    /// act on.
    ///
    /// The servers used to propagate the load error, so a typo in an optional
    /// feature's file took away every memory tool: `leteo mcp` exited with a
    /// parse error on standard error, which most hosts hide (#504). They start
    /// without replication now, and this is the reason they can carry to
    /// `doctor` and to the session's opening block.
    ///
    /// A missing file is not a problem — replication simply is not configured.
    /// Neither is a file that parses but is not runnable: that is a complete
    /// configuration with `enabled` false or a field unset, and `doctor` has no
    /// business calling it wrong.
    ///
    /// The answer comes from `load` itself, not from a second read and parse
    /// beside it: the servers turn replication off on a `load` error and log it,
    /// and this sentence is what `doctor` and the opening block carry, so two
    /// paths were two ways for the log and the report to describe different
    /// failures, or for one to fail where the other passed (#667).
    pub fn problem(path: impl AsRef<Path>) -> Option<String> {
        match Self::load(path) {
            Ok(_) => None,
            Err(error) => Some(format!(
                "{error}, so cloud replication is off; fix that file or run `leteo cloud config clear`, and every memory tool works without it"
            )),
        }
    }

    fn apply_environment(&mut self) {
        if self.server.trim().is_empty()
            && let Ok(server) = std::env::var("LETEO_CLOUD_SERVER")
        {
            self.server = server;
        }
        if self.token.trim().is_empty()
            && let Ok(token) = std::env::var("LETEO_CLOUD_TOKEN")
        {
            self.token = token;
            self.token_from_environment = true;
        }
    }

    fn normalize(&mut self) {
        self.server = self.server.trim().to_owned();
        self.token = self.token.trim().to_owned();
        let mut projects: Vec<String> = self
            .projects
            .iter()
            .map(|project| normalize::project(project))
            .filter(|project| !project.is_empty())
            .collect();
        projects.sort();
        projects.dedup();
        self.projects = projects;
    }

    /// The token this configuration runs with, kept out of the file when the
    /// environment supplied it.
    pub fn set_token(&mut self, token: &str) {
        self.token = token.trim().to_owned();
        self.token_from_environment = false;
    }

    pub fn save(&self, path: impl AsRef<Path>) -> Result<()> {
        let path = path.as_ref();
        let mut persisted = self.clone();
        if persisted.token_from_environment {
            persisted.token.clear();
        }
        let mut body =
            serde_json::to_string_pretty(&persisted).context("serialize cloud config")?;
        body.push('\n');
        // This holds the cloud token. Writing it and restricting it afterwards
        // put it on disk world-readable for as long as the two calls were
        // apart, so the mode goes on before the file has the name.
        crate::files::replace_private(path, body.as_bytes())
            .with_context(|| format!("write {}", path.display()))
    }

    pub fn is_runnable(&self) -> bool {
        self.enabled
            && !self.server.is_empty()
            && !self.token.is_empty()
            && !self.projects.is_empty()
    }

    pub fn poll_interval(&self) -> Duration {
        Duration::from_secs(
            self.poll_interval_seconds
                .filter(|seconds| *seconds > 0)
                .unwrap_or(DEFAULT_POLL_INTERVAL_SECONDS),
        )
    }

    pub fn redacted(&self) -> serde_json::Value {
        serde_json::json!({
            "server": self.server,
            "token_configured": !self.token.is_empty(),
            "projects": self.projects,
            "poll_interval_seconds": self.poll_interval().as_secs(),
            "enabled": self.enabled,
            "runnable": self.is_runnable(),
        })
    }

    pub fn require_runnable(&self) -> Result<()> {
        if self.server.is_empty() {
            bail!("no cloud server configured; run: leteo cloud config set --server URL");
        }
        if self.token.is_empty() {
            bail!("no cloud token configured; run: leteo cloud config set --token TOKEN");
        }
        if self.projects.is_empty() {
            bail!("no cloud projects configured; run: leteo cloud enroll --project NAME");
        }
        if !self.enabled {
            bail!("cloud sync is disabled; run: leteo cloud config set --enable");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn missing_configuration_is_an_empty_default() {
        let temp = TempDir::new().unwrap();
        let config = ClientConfig::load(ClientConfig::path_in(temp.path())).unwrap();

        assert_eq!(config, ClientConfig::default());
        assert!(!config.is_runnable());
        assert_eq!(
            config.poll_interval(),
            Duration::from_secs(DEFAULT_POLL_INTERVAL_SECONDS)
        );
        let error = config.require_runnable().unwrap_err().to_string();
        assert!(error.contains("no cloud server configured"));
    }

    #[test]
    fn a_malformed_file_is_named_without_stopping_anything() {
        let temp = TempDir::new().unwrap();
        let path = ClientConfig::path_in(temp.path());
        assert!(
            ClientConfig::problem(&path).is_none(),
            "no file is a feature nobody configured, not a broken one"
        );

        std::fs::write(
            &path,
            r#"{"server":"https://memory.example.com","poll_interval_seconds":"60"}"#,
        )
        .unwrap();
        let problem = ClientConfig::problem(&path).expect("this file cannot be read");
        assert!(problem.contains("could not be parsed"), "{problem}");
        assert!(problem.contains("cloud replication is off"), "{problem}");
        assert!(
            problem.contains(&path.display().to_string()),
            "the file to fix is named: {problem}"
        );
        // The servers degrade; the commands that are about the cloud still
        // refuse, because there is nothing they could do without a file.
        assert!(ClientConfig::load(&path).is_err());

        std::fs::write(&path, r#"{"server":"https://memory.example.com"}"#).unwrap();
        assert!(
            ClientConfig::problem(&path).is_none(),
            "a file that reads is not the doctor's business, however incomplete"
        );

        // The other way `load` fails, and the branch no test reached: the path
        // exists and cannot be read. A directory is the portable shape — a
        // permission bit cannot be arranged on every machine, and Windows says
        // it differently.
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        let problem = ClientConfig::problem(&path).expect("a directory cannot be read as a file");
        assert!(problem.contains("could not be read"), "{problem}");
        assert!(problem.contains("cloud replication is off"), "{problem}");
        assert!(
            problem.contains(&path.display().to_string()),
            "the file to fix is named: {problem}"
        );

        // And a file that is not JSON at all, which the report used to name only
        // through the shared `serde` path.
        std::fs::remove_dir(&path).unwrap();
        std::fs::write(&path, b"{ not json").unwrap();
        let problem = ClientConfig::problem(&path).expect("a syntactically invalid file");
        assert!(problem.contains("could not be parsed"), "{problem}");
        assert!(problem.contains("cloud replication is off"), "{problem}");
    }

    #[test]
    fn configuration_round_trips_and_normalizes_projects() {
        let temp = TempDir::new().unwrap();
        let path = ClientConfig::path_in(temp.path());
        let config = ClientConfig {
            server: "  https://memory.example.com  ".to_owned(),
            token: " token-value ".to_owned(),
            projects: vec![
                "Beta".to_owned(),
                "alpha--one".to_owned(),
                "beta".to_owned(),
                "   ".to_owned(),
            ],
            poll_interval_seconds: Some(15),
            enabled: true,
            token_from_environment: false,
        };
        config.save(&path).unwrap();

        let loaded = ClientConfig::load(&path).unwrap();
        assert_eq!(loaded.server, "https://memory.example.com");
        assert_eq!(loaded.token, "token-value");
        assert_eq!(loaded.projects, ["alpha-one", "beta"]);
        assert_eq!(loaded.poll_interval(), Duration::from_secs(15));
        assert!(loaded.is_runnable());
        loaded.require_runnable().unwrap();

        let redacted = loaded.redacted();
        assert_eq!(redacted["token_configured"], true);
        assert_eq!(redacted["runnable"], true);
        assert!(!redacted.to_string().contains("token-value"));
    }

    #[test]
    fn a_disabled_or_incomplete_configuration_never_runs() {
        let complete = ClientConfig {
            server: "https://memory.example.com".to_owned(),
            token: "token".to_owned(),
            projects: vec!["leteo".to_owned()],
            poll_interval_seconds: None,
            enabled: false,
            token_from_environment: false,
        };
        assert!(!complete.is_runnable());
        assert!(
            complete
                .require_runnable()
                .unwrap_err()
                .to_string()
                .contains("disabled")
        );

        let no_projects = ClientConfig {
            enabled: true,
            projects: Vec::new(),
            ..complete.clone()
        };
        assert!(!no_projects.is_runnable());
        assert!(
            no_projects
                .require_runnable()
                .unwrap_err()
                .to_string()
                .contains("no cloud projects")
        );

        let zero_interval = ClientConfig {
            poll_interval_seconds: Some(0),
            ..complete
        };
        assert_eq!(
            zero_interval.poll_interval(),
            Duration::from_secs(DEFAULT_POLL_INTERVAL_SECONDS),
            "a zero interval would spin"
        );
    }

    #[test]
    fn a_corrupt_configuration_is_reported_instead_of_ignored() {
        let temp = TempDir::new().unwrap();
        let path = ClientConfig::path_in(temp.path());
        std::fs::write(&path, b"{ not json").unwrap();

        let error = ClientConfig::load(&path).unwrap_err().to_string();

        assert!(error.contains("could not be parsed"), "{error}");
    }
}
