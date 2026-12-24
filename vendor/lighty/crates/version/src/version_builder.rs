use std::{
    fmt::Debug,
    path::{Path, PathBuf},
    time::Duration,
};

use lighty_core::AppState;
use lighty_loaders::types::VersionInfo;

/// Configures a Minecraft instance: name, loader, versions, and on-disk paths.
///
/// Default directories are derived from the global [`AppState`]:
/// - `game_dirs`   = `AppState::data_dir().join(name)`
/// - `runtime_dir` = alias of `game_dirs` until overridden
/// - `java_dirs`   = `AppState::config_dir().join("jre")`
///
/// Call [`AppState::init`] once at startup before constructing any
/// `VersionBuilder`.
#[derive(Debug, Clone)]
pub struct VersionBuilder<L = ()> {
    pub name: String,
    pub loader: L,
    pub loader_version: String,
    pub minecraft_version: String,
    pub game_dirs: PathBuf,
    pub java_dirs: PathBuf,
    pub runtime_dir: PathBuf,
    pub ttl_override: Option<Duration>,
}

impl<L> VersionBuilder<L> {
    /// Creates a new `VersionBuilder` with default paths derived
    /// from the global [`AppState`].
    ///
    /// Panics if [`AppState::init`] hasn't been called yet.
    ///
    /// # Example
    /// ```rust,no_run
    /// use lighty_core::AppState;
    /// use lighty_loaders::types::Loader;
    /// use lighty_version::VersionBuilder;
    ///
    /// AppState::init("MyLauncher").unwrap();
    /// let builder = VersionBuilder::new("my-instance", Loader::Vanilla, "", "1.21.1");
    /// ```
    pub fn new(
        name: &str,
        loader: L,
        loader_version: &str,
        minecraft_version: &str,
    ) -> Self {
        let game_dirs = AppState::data_dir().join(name);
        let java_dirs = AppState::config_dir().join("jre");
        Self {
            name: name.to_string(),
            loader,
            loader_version: loader_version.to_string(),
            minecraft_version: minecraft_version.to_string(),
            runtime_dir: game_dirs.clone(),
            game_dirs,
            java_dirs,
            ttl_override: None,
        }
    }

    /// Overrides the Java install directory.
    ///
    /// # Example
    /// ```rust,no_run
    /// # use lighty_core::AppState;
    /// # use lighty_loaders::types::Loader;
    /// # use lighty_version::VersionBuilder;
    /// use std::path::PathBuf;
    /// # AppState::init("MyLauncher").unwrap();
    /// let builder = VersionBuilder::new("my-instance", Loader::Vanilla, "", "1.21.1")
    ///     .with_custom_java_dir(PathBuf::from("/opt/java"));
    /// ```
    pub fn with_custom_java_dir(mut self, java_dir: PathBuf) -> Self {
        self.java_dirs = java_dir;
        self
    }

    /// Replaces the loader.
    ///
    /// # Example
    /// ```rust,no_run
    /// # use lighty_core::AppState;
    /// # use lighty_loaders::types::Loader;
    /// # use lighty_version::VersionBuilder;
    /// # AppState::init("MyLauncher").unwrap();
    /// let builder = VersionBuilder::new("my-instance", Loader::Vanilla, "", "1.21.1")
    ///     .with_loader(Loader::Fabric);
    /// ```
    pub fn with_loader(mut self, loader: L) -> Self {
        self.loader = loader;
        self
    }

    /// Replaces the loader version.
    ///
    /// # Example
    /// ```rust,no_run
    /// # use lighty_core::AppState;
    /// # use lighty_loaders::types::Loader;
    /// # use lighty_version::VersionBuilder;
    /// # AppState::init("MyLauncher").unwrap();
    /// let builder = VersionBuilder::new("my-instance", Loader::Fabric, "0.16.0", "1.21.1")
    ///     .with_loader_version("0.17.2");
    /// ```
    pub fn with_loader_version(mut self, version: &str) -> Self {
        self.loader_version = version.to_string();
        self
    }

    /// Replaces the Minecraft version.
    ///
    /// # Example
    /// ```rust,no_run
    /// # use lighty_core::AppState;
    /// # use lighty_loaders::types::Loader;
    /// # use lighty_version::VersionBuilder;
    /// # AppState::init("MyLauncher").unwrap();
    /// let builder = VersionBuilder::new("my-instance", Loader::Vanilla, "", "1.21.1")
    ///     .with_minecraft_version("1.20.4");
    /// ```
    pub fn with_minecraft_version(mut self, version: &str) -> Self {
        self.minecraft_version = version.to_string();
        self
    }

    /// Overrides the TTL applied to every cache associated with this
    /// instance. Default = 24h.
    ///
    /// # Example
    /// ```rust,no_run
    /// # use lighty_core::AppState;
    /// # use lighty_loaders::types::Loader;
    /// # use lighty_version::VersionBuilder;
    /// use std::time::Duration;
    /// # AppState::init("MyLauncher").unwrap();
    /// let builder = VersionBuilder::new("my-instance", Loader::Vanilla, "", "1.21.1")
    ///     .with_ttl_duration(Duration::from_secs(3600));
    /// ```
    pub fn with_ttl_duration(mut self, ttl: Duration) -> Self {
        self.ttl_override = Some(ttl);
        self
    }
}

impl<L: Clone + Send + Sync + Debug> VersionInfo for VersionBuilder<L> {
    type LoaderType = L;

    fn name(&self) -> &str {
        &self.name
    }

    fn loader_version(&self) -> &str {
        &self.loader_version
    }

    fn minecraft_version(&self) -> &str {
        &self.minecraft_version
    }

    fn game_dirs(&self) -> &Path {
        &self.game_dirs
    }

    fn java_dirs(&self) -> &Path {
        &self.java_dirs
    }

    fn loader(&self) -> &Self::LoaderType {
        &self.loader
    }

    fn runtime_dir(&self) -> &Path {
        &self.runtime_dir
    }

    fn set_runtime_dir(&mut self, path: PathBuf) {
        self.runtime_dir = path;
    }

    fn ttl(&self) -> Duration {
        self.ttl_override.unwrap_or(Duration::from_secs(86_400))
    }
}

// Read-only impl on &VersionBuilder: the no-op `set_runtime_dir` default
// applies because we can't mutate through a shared reference.
impl<'b, L: Clone + Send + Sync + Debug> VersionInfo for &'b VersionBuilder<L> {
    type LoaderType = L;

    fn name(&self) -> &str {
        &self.name
    }

    fn loader_version(&self) -> &str {
        &self.loader_version
    }

    fn minecraft_version(&self) -> &str {
        &self.minecraft_version
    }

    fn game_dirs(&self) -> &Path {
        &self.game_dirs
    }

    fn java_dirs(&self) -> &Path {
        &self.java_dirs
    }

    fn loader(&self) -> &Self::LoaderType {
        &self.loader
    }

    fn runtime_dir(&self) -> &Path {
        &self.runtime_dir
    }

    fn ttl(&self) -> Duration {
        self.ttl_override.unwrap_or(Duration::from_secs(86_400))
    }
}

