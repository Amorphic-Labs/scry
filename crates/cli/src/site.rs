//! Where one `scry` runs: a user's install, or a worktree while building scry.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use scry_pipeline::{DeletedSessions, Roots};
use scry_store::{DatabaseName, Target, WorktreeSlug};

use crate::config::Config;
use crate::docker::Compose;

/// The resolved install or worktree: its config, folders, databases and compose projects.
#[derive(Debug)]
pub(crate) struct Site {
    worktree: Option<WorktreeSlug>,
    config: Config,
    state_dir: PathBuf,
}

/// The install's compose project: its stores and its collector.
const INSTALL_PROJECT: &str = "scry";

/// The dev stores' compose project, which `just services-up` starts for every worktree.
const DEV_STORES_PROJECT: &str = "scry-dev";

impl Site {
    /// `config` as read from `config.toml`. A worktree takes the dev stores' ports and replaces
    /// every port scry binds with a block derived from its slug.
    pub(crate) fn new(worktree: Option<WorktreeSlug>, config: Config, state_dir: PathBuf) -> Self {
        let config = match &worktree {
            Some(worktree) => config.for_worktree(worktree),
            None => config,
        };
        Self {
            worktree,
            config,
            state_dir,
        }
    }

    /// The config this site runs with: config.toml's, with a worktree's ports derived from its
    /// slug.
    pub(crate) const fn config(&self) -> &Config {
        &self.config
    }

    /// The worktree this site runs as; `None` for the install.
    pub(crate) const fn worktree(&self) -> Option<&WorktreeSlug> {
        self.worktree.as_ref()
    }

    /// Where the harnesses and connectors read their folders: under `home`, unless a variable
    /// `env` reads names one. A worktree reads `<checkout>/.context/roots/<owner>/` instead of
    /// the home folder, so `just dev` never reads the developer's real files unless a variable
    /// names them.
    pub(crate) fn roots(
        &self,
        home: PathBuf,
        checkout: &Path,
        env: fn(&str) -> Option<OsString>,
    ) -> Roots {
        let worktree = self
            .worktree
            .as_ref()
            .map(|_| checkout.join(".context/roots"));
        Roots::new(home, env, worktree)
    }

    /// This site's database name: `scry`, or `scry_wt_<slug>`.
    pub(crate) fn database(&self) -> DatabaseName {
        let target = match &self.worktree {
            Some(worktree) => Target::Worktree(worktree.clone()),
            None => Target::Install,
        };
        DatabaseName::for_target(&target)
    }

    /// A worktree's databases in the dev stores, `scry_wt_<slug>` and its `_test` twin;
    /// `None` for the install, whose data goes with its volumes.
    pub(crate) fn worktree_databases(&self) -> Option<[DatabaseName; 2]> {
        self.worktree.as_ref().map(|w| {
            [Target::Worktree(w.clone()), Target::WorktreeTest(w.clone())]
                .map(|target| DatabaseName::for_target(&target))
        })
    }

    /// The state folder: the install's `secrets.env` and every site's run folder.
    pub(crate) fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    /// The folder for this site's generated compose and collector files.
    pub(crate) fn run_dir(&self) -> PathBuf {
        match &self.worktree {
            Some(worktree) => self.state_dir.join("worktrees").join(worktree.as_str()),
            None => self.state_dir.clone(),
        }
    }

    /// The agent's state folder, which holds its host id and its cursor file.
    pub(crate) fn agent_state_dir(&self) -> PathBuf {
        self.run_dir().join("agent")
    }

    /// The list of deleted sessions, which stays when the stores are deleted or restored.
    pub(crate) fn deleted_sessions_path(&self) -> PathBuf {
        self.run_dir().join("deleted-sessions.jsonl")
    }

    /// The list of deleted sessions as the file holds it now.
    pub(crate) fn deleted_sessions(&self) -> anyhow::Result<DeletedSessions> {
        Ok(DeletedSessions::load(self.deleted_sessions_path())?)
    }

    /// The agent's spool, keyed by its hook port so `scry hook`, which reads no config, finds it.
    pub(crate) fn spool_dir(&self) -> PathBuf {
        scry_agent::spool_dir(&self.state_dir, self.config.agent.hook_port)
    }

    /// This site's stores' `secrets.env`: the install's in the state folder, or for a worktree
    /// the dev stores' in its `dev/` folder, which `just services-up` writes.
    pub(crate) fn secrets_path(&self) -> PathBuf {
        match &self.worktree {
            Some(_) => self.state_dir.join("dev/secrets.env"),
            None => self.state_dir.join("secrets.env"),
        }
    }

    /// The compose project of this site's stores: `scry`, or the dev stores' `scry-dev`.
    pub(crate) fn stores(&self) -> Compose {
        let project = match &self.worktree {
            Some(_) => DEV_STORES_PROJECT,
            None => INSTALL_PROJECT,
        };
        self.compose(project.into())
    }

    /// The compose project of this site's collector: `scry`, or `scry-wt-<slug>`.
    pub(crate) fn collector(&self) -> Compose {
        let project = match &self.worktree {
            Some(worktree) => format!("scry-wt-{}", worktree.as_str()).into(),
            None => INSTALL_PROJECT.into(),
        };
        self.compose(project)
    }

    fn compose(&self, project: Box<str>) -> Compose {
        Compose::new(
            self.run_dir().join("compose.yaml"),
            project,
            self.config.stores,
        )
    }
}

#[cfg(test)]
mod tests {
    use scry_pipeline::RootSpec;
    use scry_schema::{ExtId, HarnessKind};

    use super::*;
    use crate::config::StoresConfig;
    use crate::docker::Volume;

    #[test]
    fn a_worktree_site_resolves_no_root_under_home() {
        let home = PathBuf::from("/users/someone");
        let checkout = Path::new("/work/scry");
        let root = RootSpec {
            env: "SCRY_TEST_ROOT".into(),
            default: PathBuf::from(".claude"),
        };
        let owner = ExtId::from(&HarnessKind::ClaudeCode);
        let worktree: WorktreeSlug = "feat-cli".parse().expect("valid slug");
        let site = Site::new(Some(worktree), Config::default(), PathBuf::from("/state"));
        let roots = site.roots(home.clone(), checkout, |_| None);
        let resolved = roots.resolve(&owner, &root);
        assert_eq!(resolved, checkout.join(".context/roots/claude-code"));
        assert!(!resolved.starts_with(&home));

        let set = |_: &str| Some(OsString::from("/srv/claude"));
        let roots = site.roots(home.clone(), checkout, set);
        assert_eq!(roots.resolve(&owner, &root), PathBuf::from("/srv/claude"));

        let install = Site::new(None, Config::default(), PathBuf::from("/state"));
        let roots = install.roots(home.clone(), checkout, |_| None);
        assert_eq!(roots.resolve(&owner, &root), home.join(".claude"));
    }

    #[test]
    fn a_worktree_keeps_its_files_and_databases_apart() {
        let state = PathBuf::from("/state/scry");
        let install = Site::new(None, Config::default(), state.clone());
        assert_eq!(install.run_dir(), state);
        assert_eq!(install.database().as_str(), "scry");
        assert_eq!(install.worktree_databases(), None);
        assert!(install.worktree().is_none());
        let install_project = |run: &Path| {
            Compose::new(
                run.join("compose.yaml"),
                "scry".into(),
                Config::default().stores,
            )
        };
        assert_eq!(install.stores(), install_project(&state));
        assert_eq!(install.collector(), install_project(&state));
        assert_eq!(
            install.stores().volume(Volume::PostgresData),
            "scry_postgres-data"
        );

        let worktree: WorktreeSlug = "feat-cli".parse().expect("valid slug");
        let site = Site::new(Some(worktree.clone()), Config::default(), state.clone());
        assert_eq!(site.run_dir(), state.join("worktrees/feat-cli"));
        assert_eq!(
            site.agent_state_dir(),
            state.join("worktrees/feat-cli/agent")
        );
        assert_eq!(site.secrets_path(), state.join("dev/secrets.env"));
        assert_eq!(site.database().as_str(), "scry_wt_feat_cli");
        let databases = site.worktree_databases().expect("a worktree's databases");
        assert_eq!(
            databases.each_ref().map(DatabaseName::as_str),
            ["scry_wt_feat_cli", "scry_wt_feat_cli_test"]
        );
        assert_eq!(site.worktree(), Some(&worktree));
        assert_eq!(site.config(), &Config::default().for_worktree(&worktree));
        assert_eq!(site.config().agent.otlp_grpc_port, 21_180);
        // A worktree's `scry down` acts on its collector's project, never the stores'.
        let run = state.join("worktrees/feat-cli");
        assert_eq!(
            site.collector(),
            Compose::new(
                run.join("compose.yaml"),
                "scry-wt-feat-cli".into(),
                StoresConfig::DEV,
            )
        );
    }

    #[test]
    fn a_worktree_never_reaches_the_install_stores() {
        let state = PathBuf::from("/state/scry");
        let install = Site::new(None, Config::default(), state.clone());
        let worktree: WorktreeSlug = "feat-cli".parse().expect("valid slug");
        let site = Site::new(Some(worktree), Config::default(), state.clone());
        assert_eq!(
            site.stores(),
            Compose::new(
                state.join("worktrees/feat-cli/compose.yaml"),
                "scry-dev".into(),
                StoresConfig::DEV,
            )
        );
        for volume in Volume::STORES {
            assert_ne!(
                site.stores().volume(volume),
                install.stores().volume(volume)
            );
        }
        assert_eq!(
            site.stores().volume(Volume::PostgresData),
            "scry-dev_postgres-data"
        );
        assert_ne!(site.secrets_path(), install.secrets_path());
    }
}
