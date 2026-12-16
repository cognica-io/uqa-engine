//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Language identities shared by routine metadata and catalog dependencies.

pub const INTERNAL_LANGUAGE: u32 = 12;
pub const C_LANGUAGE: u32 = 13;
pub const SQL_LANGUAGE: u32 = 14;
pub const PLPGSQL_LANGUAGE: u32 = 13_647;
pub const PLPGSQL_EXTENSION: u32 = 13_643;
pub const PLPGSQL_CALL_HANDLER: u32 = 13_644;
pub const PLPGSQL_INLINE_HANDLER: u32 = 13_645;
pub const PLPGSQL_VALIDATOR: u32 = 13_646;

/// A language selected while parsing a declaration or reading a stored catalog entry.
/// An unknown spelling survives until the declaration's validation step so earlier errors retain precedence.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(from = "String")]
pub enum RoutineLanguage {
    Internal,
    C,
    SQL,
    PLpgSQL,
    Unresolved(String),
}

impl RoutineLanguage {
    /// The planner cost assigned by `CREATE FUNCTION` when COST is omitted.
    #[must_use]
    pub const fn default_cost(&self) -> f32 {
        match self {
            Self::C | Self::Internal => 1.0,
            _ => 100.0,
        }
    }

    const KNOWN: [(u32, &'static str, Self); 4] = [
        (INTERNAL_LANGUAGE, "internal", Self::Internal),
        (C_LANGUAGE, "c", Self::C),
        (SQL_LANGUAGE, "sql", Self::SQL),
        (PLPGSQL_LANGUAGE, "plpgsql", Self::PLpgSQL),
    ];

    fn named(name: &str) -> Option<Self> {
        Self::KNOWN
            .into_iter()
            .find(|entry| entry.1.eq_ignore_ascii_case(name))
            .map(|entry| entry.2)
    }

    pub fn parameter_library(&self) -> Option<&'static str> {
        match self {
            Self::PLpgSQL => language_name(PLPGSQL_LANGUAGE),
            _ => None,
        }
    }

    pub fn from_oid(oid: u32) -> Option<Self> {
        Self::KNOWN
            .into_iter()
            .find(|entry| entry.0 == oid)
            .map(|entry| entry.2)
    }

    pub fn oid(&self) -> Option<u32> {
        Self::KNOWN
            .iter()
            .find(|entry| entry.2 == *self)
            .map(|entry| entry.0)
    }

    pub fn as_str(&self) -> &str {
        if let Self::Unresolved(name) = self {
            return name;
        }
        Self::KNOWN
            .iter()
            .find(|entry| entry.2 == *self)
            .expect("catalog language")
            .1
    }
}

impl From<String> for RoutineLanguage {
    fn from(name: String) -> Self {
        Self::named(&name).unwrap_or(Self::Unresolved(name))
    }
}

impl From<&str> for RoutineLanguage {
    fn from(name: &str) -> Self {
        Self::named(name).unwrap_or_else(|| Self::Unresolved(name.to_owned()))
    }
}

impl std::fmt::Display for RoutineLanguage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl serde::Serialize for RoutineLanguage {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

pub fn language_name(oid: u32) -> Option<&'static str> {
    RoutineLanguage::KNOWN
        .iter()
        .find(|entry| entry.0 == oid)
        .map(|entry| entry.1)
}

pub fn language_oid(name: &str) -> Option<u32> {
    RoutineLanguage::named(name).and_then(|language| language.oid())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bootstrap_language_names_preserve_postgresql_identities() {
        for (oid, name) in [
            (12, "internal"),
            (13, "c"),
            (14, "sql"),
            (13_647, "plpgsql"),
        ] {
            let language = RoutineLanguage::from_oid(oid).unwrap();
            assert_eq!(language.oid(), Some(oid));
            assert_eq!(language.as_str(), name);
            assert_eq!(RoutineLanguage::from(name.to_ascii_uppercase()), language);
            let encoded = serde_json::to_string(&language).unwrap();
            assert_eq!(
                serde_json::from_str::<RoutineLanguage>(&encoded).unwrap(),
                language
            );
            assert_eq!(language_name(oid), Some(name));
            assert_eq!(language_oid(name), Some(oid));
            assert_eq!(language_oid(&name.to_ascii_uppercase()), Some(oid));
        }
        assert_eq!(language_name(0), None);
        assert_eq!(language_oid("missing"), None);
    }
}
