//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The build owns the toolchain and version. A library has no installation layout until its host supplies one.

use super::{Arc, Value};

include!(concat!(env!("OUT_DIR"), "/build_settings.rs"));

/// Optional installation paths of the embedding application. Unspecified paths appear as SQL NULL.
#[derive(Debug, Default)]
pub struct ServerInstallation {
    pub binaries: Option<String>,
    pub documentation: Option<String>,
    pub html: Option<String>,
    pub includes: Option<String>,
    pub package_includes: Option<String>,
    pub server_includes: Option<String>,
    pub libraries: Option<String>,
    pub package_libraries: Option<String>,
    pub locales: Option<String>,
    pub manuals: Option<String>,
    pub shared: Option<String>,
    pub configuration: Option<String>,
    pub pgxs: Option<String>,
}

type Setting = (&'static str, fn(&ServerInstallation) -> Option<&str>);

const SETTINGS: &[Setting] = &[
    ("BINDIR", |paths| paths.binaries.as_deref()),
    ("DOCDIR", |paths| paths.documentation.as_deref()),
    ("HTMLDIR", |paths| paths.html.as_deref()),
    ("INCLUDEDIR", |paths| paths.includes.as_deref()),
    ("PKGINCLUDEDIR", |paths| paths.package_includes.as_deref()),
    ("INCLUDEDIR-SERVER", |paths| {
        paths.server_includes.as_deref()
    }),
    ("LIBDIR", |paths| paths.libraries.as_deref()),
    ("PKGLIBDIR", |paths| paths.package_libraries.as_deref()),
    ("LOCALEDIR", |paths| paths.locales.as_deref()),
    ("MANDIR", |paths| paths.manuals.as_deref()),
    ("SHAREDIR", |paths| paths.shared.as_deref()),
    ("SYSCONFDIR", |paths| paths.configuration.as_deref()),
    ("PGXS", |paths| paths.pgxs.as_deref()),
    ("CONFIGURE", |_| Some(CONFIGURE)),
    ("CC", |_| Some(CC)),
    ("CPPFLAGS", |_| None),
    ("CFLAGS", |_| Some(CFLAGS)),
    ("CFLAGS_SL", |_| None),
    ("LDFLAGS", |_| None),
    ("LDFLAGS_EX", |_| None),
    ("LDFLAGS_SL", |_| None),
    ("LIBS", |_| Some(LIBS)),
    ("VERSION", |_| {
        Some(concat!("UQA Engine ", env!("CARGO_PKG_VERSION")))
    }),
];

pub(in crate::catalog) const BUILD_ROWS: f64 = SETTINGS.len() as f64;

impl ServerInstallation {
    pub(super) fn rows(&self) -> Arc<[Vec<Value>]> {
        SETTINGS
            .iter()
            .map(|(name, setting)| {
                vec![
                    Value::Str((*name).into()),
                    setting(self).map_or(Value::Null, |s| Value::Str(s.into())),
                ]
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_and_installation_values_are_taken_from_their_own_sources() {
        let layout = ServerInstallation {
            binaries: Some("bin".into()),
            documentation: Some("doc".into()),
            html: Some("html".into()),
            includes: Some("inc".into()),
            package_includes: Some("pinc".into()),
            server_includes: Some("sinc".into()),
            libraries: Some("lib".into()),
            package_libraries: Some("plib".into()),
            locales: Some("loc".into()),
            manuals: Some("man".into()),
            shared: Some("share".into()),
            configuration: Some("etc".into()),
            pgxs: Some("pgxs.mk".into()),
        };
        let expected = [
            ("BINDIR", Some("bin")),
            ("DOCDIR", Some("doc")),
            ("HTMLDIR", Some("html")),
            ("INCLUDEDIR", Some("inc")),
            ("PKGINCLUDEDIR", Some("pinc")),
            ("INCLUDEDIR-SERVER", Some("sinc")),
            ("LIBDIR", Some("lib")),
            ("PKGLIBDIR", Some("plib")),
            ("LOCALEDIR", Some("loc")),
            ("MANDIR", Some("man")),
            ("SHAREDIR", Some("share")),
            ("SYSCONFDIR", Some("etc")),
            ("PGXS", Some("pgxs.mk")),
            ("CONFIGURE", Some(CONFIGURE)),
            ("CC", Some(CC)),
            ("CPPFLAGS", None),
            ("CFLAGS", Some(CFLAGS)),
            ("CFLAGS_SL", None),
            ("LDFLAGS", None),
            ("LDFLAGS_EX", None),
            ("LDFLAGS_SL", None),
            ("LIBS", Some(LIBS)),
            (
                "VERSION",
                Some(concat!("UQA Engine ", env!("CARGO_PKG_VERSION"))),
            ),
        ];
        let rows = layout.rows();
        assert_eq!(rows.len(), expected.len());
        for (row, (key, value)) in rows.iter().zip(expected) {
            assert_eq!(row[0], Value::Str(key.into()));
            assert_eq!(
                row[1],
                value.map_or(Value::Null, |s| Value::Str(s.into())),
                "{key}"
            );
        }
    }
}
