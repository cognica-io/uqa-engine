//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Includes resolve against the calling file inside a host-supplied snapshot. SQL never opens a path.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Component, Path, PathBuf},
};

/// `PostgreSQL`'s common `CONF_FILE_MAX_DEPTH` for server settings and authentication files.
const MAX_DEPTH: usize = 10;

#[derive(Clone, Copy)]
pub(super) enum Include {
    File,
    Optional,
    Directory,
}

impl Include {
    pub(super) fn parse(word: &str) -> Option<Self> {
        match word {
            "include" => Some(Self::File),
            "include_if_exists" => Some(Self::Optional),
            "include_dir" => Some(Self::Directory),
            _ => None,
        }
    }
}

/// Named roots and their included files as observed by the host. An absent root has no records.
/// Paths are logical file names. No directory traversal or disk I/O is performed.
#[derive(Default)]
pub struct ServerConfigurationFiles {
    pub settings: Option<PathBuf>,
    pub overrides: Option<PathBuf>,
    pub hba: Option<PathBuf>,
    pub ident: Option<PathBuf>,
    pub ssl_enabled: bool,
    files: BTreeMap<PathBuf, String>,
    directories: BTreeSet<PathBuf>,
}

pub(super) struct Source<'a> {
    pub path: &'a Path,
    pub text: &'a str,
    depth: usize,
}

/// File names in `PostgreSQL` catalogs and diagnostics always use forward slashes.
pub(super) fn file_name(path: &Path) -> String {
    let name = path.to_string_lossy();
    if std::path::MAIN_SEPARATOR == '/' {
        name.into_owned()
    } else {
        name.replace(std::path::MAIN_SEPARATOR, "/")
    }
}

impl Source<'_> {
    pub(super) fn name(&self) -> String {
        file_name(self.path)
    }
}

pub(super) struct IncludeError {
    path: PathBuf,
    failure: Failure,
}

enum Failure {
    Depth,
    File,
    Directory,
}

impl IncludeError {
    pub fn settings(&self) -> String {
        match self.failure {
            Failure::Depth => "nesting depth exceeded".into(),
            Failure::File => format!("could not open file \"{}\"", file_name(&self.path)),
            Failure::Directory => format!("could not open directory \"{}\"", file_name(&self.path)),
        }
    }

    pub fn authentication(&self) -> String {
        match self.failure {
            Failure::Depth => format!(
                "could not open file \"{}\": maximum nesting depth exceeded",
                file_name(&self.path)
            ),
            Failure::File => format!("{}: No such file or directory", self.settings()),
            Failure::Directory => self.settings(),
        }
    }
}

fn normalize(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir if normalized.file_name().is_some() => {
                normalized.pop();
            }
            Component::ParentDir if normalized.has_root() => {}
            _ => normalized.push(part),
        }
    }
    normalized
}

impl ServerConfigurationFiles {
    /// Register a directory, including an empty one, for `include_dir` expansion.
    pub fn add_directory(&mut self, path: impl AsRef<Path>) {
        self.directories
            .extend(normalize(path.as_ref()).ancestors().map(Path::to_owned));
    }

    /// Insert or replace a file in this snapshot.
    pub fn insert(&mut self, path: impl AsRef<Path>, contents: impl Into<String>) {
        let path = normalize(path.as_ref());
        if let Some(parent) = path.parent() {
            self.add_directory(parent);
        }
        self.files.insert(path, contents.into());
    }

    fn open(&self, path: &Path, depth: usize) -> Option<Source<'_>> {
        self.files
            .get_key_value(path)
            .map(|(path, text)| Source { path, text, depth })
    }

    pub(super) fn root(&self, path: Option<&Path>) -> Result<Option<Source<'_>>, std::io::Error> {
        path.map(|name| {
            self.open(&normalize(name), 0).ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!("configuration snapshot has no file \"{}\"", file_name(name)),
                )
            })
        })
        .transpose()
    }

    pub(super) fn include(
        &self,
        parent: &Source<'_>,
        kind: Include,
        name: &str,
    ) -> Result<Vec<Source<'_>>, IncludeError> {
        let path = normalize(&parent.path.with_file_name(name));
        let depth = parent.depth + 1;
        if depth > MAX_DEPTH {
            return Err(IncludeError {
                path,
                failure: Failure::Depth,
            });
        }
        match kind {
            Include::Directory => {
                if !self.directories.contains(&path) {
                    return Err(IncludeError {
                        path,
                        failure: Failure::Directory,
                    });
                }
                Ok(self
                    .files
                    .iter()
                    .filter(|(p, _)| {
                        p.parent() == Some(path.as_path())
                            && p.file_name().is_some_and(|n| {
                                !n.as_encoded_bytes().starts_with(b".")
                                    && n.as_encoded_bytes().ends_with(b".conf")
                            })
                    })
                    .map(|(path, text)| Source { path, text, depth })
                    .collect())
            }
            Include::File | Include::Optional => match self.open(&path, depth) {
                Some(child) => Ok(vec![child]),
                None if matches!(kind, Include::Optional) => Ok(Vec::new()),
                None => Err(IncludeError {
                    path,
                    failure: Failure::File,
                }),
            },
        }
    }
}
