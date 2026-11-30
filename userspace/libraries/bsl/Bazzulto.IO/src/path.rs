//! Path strings: split and join without touching the filesystem.
//!
//! Works on `/`-separated POSIX paths. Bazzulto canonical paths
//! (`//home:user/`) are only understood by `crate::create_dir_all`.

use alloc::string::String;

/// An owned path string.
///
/// Thread safety: plain value. Stability: stable.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Path(String);

impl Path {
    /// Wrap `path` (no normalization). Stability: stable.
    pub fn new(path: &str) -> Self {
        Path(String::from(path))
    }

    /// The path as text. Stability: stable.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Text after the last `/` (all of `path` without one; empty after a
    /// trailing `/`). Stability: stable.
    pub fn file_name_of(path: &str) -> &str {
        path.rsplit('/').next().unwrap_or(path)
    }

    /// Text after the last `.` of `name`; `None` for dotfiles (`.profile`)
    /// and names without a dot. Stability: stable.
    pub fn extension_of(name: &str) -> Option<&str> {
        match name.rfind('.') {
            Some(0) | None => None,
            Some(dot) => Some(&name[dot + 1..]),
        }
    }

    /// Last component; see [`Path::file_name_of`]. Stability: stable.
    pub fn file_name(&self) -> &str {
        Self::file_name_of(&self.0)
    }

    /// Parent directory (trailing `/`s ignored): `"/"` for a top-level path,
    /// `None` for `/` itself and for paths without a `/`.
    ///
    /// Stability: stable.
    pub fn parent(&self) -> Option<Path> {
        let trimmed = self.0.trim_end_matches('/');
        let slash = trimmed.rfind('/')?;
        Some(Path::new(if slash == 0 { "/" } else { &trimmed[..slash] }))
    }

    /// This path followed by `/` and `component` (leading `/`s of
    /// `component` are dropped, so the result stays under this path).
    ///
    /// Stability: stable.
    pub fn join(&self, component: &str) -> Path {
        let mut joined = self.0.clone();
        if !joined.ends_with('/') {
            joined.push('/');
        }
        joined.push_str(component.trim_start_matches('/'));
        Path(joined)
    }

    /// Extension of the last component; see [`Path::extension_of`].
    ///
    /// Stability: stable.
    pub fn extension(&self) -> Option<&str> {
        Self::extension_of(self.file_name())
    }

    /// Whether the path text ends with `suffix`. Stability: stable.
    pub fn ends_with(&self, suffix: &str) -> bool {
        self.0.ends_with(suffix)
    }
}

impl core::fmt::Display for Path {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter.write_str(&self.0)
    }
}
