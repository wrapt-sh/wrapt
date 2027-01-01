//! The screens of a package: `web/plugin-web.json`, which `wrapt-plugin-web build` writes, and the
//! files it names.

use std::path::Path;

use serde::{Deserialize, Serialize};

/// The folder of a package with the built screens.
pub const FOLDER: &str = "web";
/// The description of the screens in a package.
pub const FILE: &str = "web/plugin-web.json";

/// What a package says about its screens. In the package the paths are relative to [`FOLDER`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "utoipa", schema(as = PluginWeb))]
pub struct WebFile {
    /// The version of the SDK for screens they were built with. The app compares it with its own.
    pub sdk: String,
    /// The JavaScript module that the app loads.
    pub entry: String,
    /// What `entry` imports at once.
    #[serde(default)]
    pub preload: Vec<String>,
    /// The style sheets.
    #[serde(default)]
    pub styles: Vec<String>,
    /// The plugin's parts of the menu, known before any of its code runs.
    pub modules: Vec<WebModule>,
}

/// A module of a plugin, as the app shows it when its code did not load.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "utoipa", schema(as = PluginWebModule))]
pub struct WebModule {
    /// Its id.
    pub id: String,
    /// Its name in the menu.
    pub label: String,
    /// The name of its icon.
    pub icon: String,
    /// The path its pages begin with, such as `/counters`.
    pub base_path: String,
    /// Its place in the menu.
    pub nav: WebNav,
    /// The key prefixes of its records.
    #[serde(default)]
    pub prefixes: Vec<String>,
}

/// The place of a module in the menu.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "utoipa", schema(as = PluginWebNav))]
pub struct WebNav {
    /// `top`, `tab` or `hidden`.
    pub placement: String,
    /// The lowest comes first.
    #[cfg_attr(feature = "utoipa", schema(value_type = f64))]
    pub order: serde_json::Number,
    /// The module that a `tab` belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
}

impl WebFile {
    /// Reads the text of [`FILE`].
    ///
    /// # Errors
    /// What is wrong with it, in one line.
    pub fn parse(text: &str) -> Result<Self, String> {
        let web: Self = serde_json::from_str(text).map_err(|e| format!("{FILE}: {e}"))?;
        for file in web.files() {
            if crate::package::safe_path(file).is_none() {
                return Err(format!("{FILE}: {file:?} is not a path in {FOLDER}/"));
            }
        }
        for module in &web.modules {
            if address(&module.base_path).is_none() {
                return Err(format!(
                    "{FILE}: the path {:?} of {} does not begin with / and a name",
                    module.base_path, module.id
                ));
            }
        }
        Ok(web)
    }

    fn files(&self) -> impl Iterator<Item = &String> {
        std::iter::once(&self.entry)
            .chain(&self.preload)
            .chain(&self.styles)
    }

    /// The files it names that are not in the package folder `dir`.
    #[must_use]
    pub fn missing(&self, dir: &Path) -> Vec<&str> {
        let folder = dir.join(FOLDER);
        self.files()
            .filter(|file| !folder.join(file).is_file())
            .map(String::as_str)
            .collect()
    }

    /// The first part of each module's path: no project may have one of them as its address.
    #[must_use]
    pub fn addresses(&self) -> Vec<&str> {
        self.modules
            .iter()
            .filter_map(|module| address(&module.base_path))
            .collect()
    }

    /// The same with `folder`, which ends with a slash, put before each file.
    #[must_use]
    pub fn served_at(&self, folder: &str) -> Self {
        let at = |file: &String| format!("{folder}{file}");
        Self {
            entry: at(&self.entry),
            preload: self.preload.iter().map(at).collect(),
            styles: self.styles.iter().map(at).collect(),
            ..self.clone()
        }
    }
}

fn address(path: &str) -> Option<&str> {
    path.strip_prefix('/')?
        .split('/')
        .next()
        .filter(|name| !name.is_empty())
}
