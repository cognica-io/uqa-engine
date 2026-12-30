//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! SQL vector-index option aliases, value parsing, and duplicate checks.
use crate::SQLError;

mod diskann;
mod relational;
pub use diskann::{parse_diskann_index_options, DiskANNIndexOptions};
pub use relational::BTreeFillFactor;

#[derive(Default)]
pub struct IVFIndexOptions {
    pub nlist: Option<usize>,
    pub nprobe: Option<usize>,
    pub train_threshold: Option<usize>,
}
#[derive(Default)]
pub struct HNSWIndexOptions {
    pub m: Option<usize>,
    pub ef_construction: Option<usize>,
    pub ef_search: Option<usize>,
    pub rebuild_threshold: Option<usize>,
    pub seed: Option<u64>,
}
/// Physical builder selected from the declared access method of a SQL index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IndexBuilder {
    BTree,
    Hash,
    GIN,
    IVF,
    HNSW,
    DiskANN,
}

impl IndexBuilder {
    pub const fn method(self) -> crate::catalog::access_methods::AccessMethod {
        use crate::catalog::access_methods as methods;
        match self {
            Self::BTree => methods::BTREE,
            Self::Hash => methods::HASH,
            Self::GIN => methods::GIN,
            Self::IVF => methods::IVF,
            Self::HNSW => methods::HNSW,
            Self::DiskANN => methods::DISKANN,
        }
    }

    pub fn resolve(statement: &crate::ast::CreateIndex) -> Result<Self, SQLError> {
        let method =
            crate::catalog::access_methods::resolve_index_method(&statement.access_method)?;
        Self::for_method(method)
    }

    pub fn for_method(
        method: crate::catalog::access_methods::AccessMethod,
    ) -> Result<Self, SQLError> {
        [
            Self::BTree,
            Self::Hash,
            Self::GIN,
            Self::IVF,
            Self::HNSW,
            Self::DiskANN,
        ]
        .into_iter()
        .find(|builder| builder.method().oid == method.oid)
        .ok_or_else(|| {
            SQLError::Unsupported(format!(
                "CREATE INDEX access method `{}` is not supported",
                method.name
            ))
        })
    }
}

/// Return the explicit access method name, preserving an omitted method for callers that serialize declarations.
pub fn index_access_method(statement: &crate::ast::CreateIndex) -> Result<String, SQLError> {
    let builder = IndexBuilder::resolve(statement)?;
    Ok(if statement.access_method.is_empty() {
        String::new()
    } else {
        builder.method().name.into()
    })
}

/// Validate declared options before namespace collisions and physical index work.
pub fn validate_index_options(statement: &crate::ast::CreateIndex) -> Result<(), SQLError> {
    validate_method_options(
        statement,
        crate::catalog::access_methods::resolve_index_method(&statement.access_method)?,
    )
}

pub(super) fn validate_method_options(
    statement: &crate::ast::CreateIndex,
    method: crate::catalog::access_methods::AccessMethod,
) -> Result<(), SQLError> {
    if let Some(namespace) = statement.option_namespaces.first() {
        return Err(SQLError::Routine {
            sqlstate: "22023".into(),
            message: format!("unrecognized parameter namespace \"{namespace}\""),
        });
    }
    // An empty option list needs no option parser. The physical builder is
    // selected by index creation once the key operator classes are known.
    if statement.options.is_empty() {
        return Ok(());
    }
    match IndexBuilder::for_method(method)? {
        builder @ (IndexBuilder::BTree | IndexBuilder::Hash | IndexBuilder::GIN) => {
            relational::validate(&statement.options, builder)
        }
        IndexBuilder::IVF => parse_ivf_index_options(&statement.options).map(|_| ()),
        IndexBuilder::HNSW => parse_hnsw_index_options(&statement.options).map(|_| ()),
        IndexBuilder::DiskANN => parse_diskann_index_options(&statement.options).map(|_| ()),
    }
}
pub fn parse_ivf_index_options(options: &[(String, String)]) -> Result<IVFIndexOptions, SQLError> {
    let mut params = IVFIndexOptions::default();
    let mut seen = std::collections::BTreeSet::new();
    for (key, value) in options {
        if key.eq_ignore_ascii_case("lists") || key.eq_ignore_ascii_case("nlist") {
            claim_index_option(&mut seen, "nlist", "ivf", key)?;
            params.nlist = Some(parse_positive_usize_option("ivf", key, value)?);
        } else if key.eq_ignore_ascii_case("probes") || key.eq_ignore_ascii_case("nprobe") {
            claim_index_option(&mut seen, "nprobe", "ivf", key)?;
            params.nprobe = Some(parse_positive_usize_option("ivf", key, value)?);
        } else if key.eq_ignore_ascii_case("train_threshold")
            || key.eq_ignore_ascii_case("train-threshold")
            || key.eq_ignore_ascii_case("min_train")
        {
            claim_index_option(&mut seen, "train_threshold", "ivf", key)?;
            params.train_threshold = Some(parse_positive_usize_option("ivf", key, value)?);
        } else {
            return Err(SQLError::Unsupported(format!(
                "CREATE INDEX USING ivf option `{key}` is not supported"
            )));
        }
    }
    Ok(params)
}

pub fn parse_hnsw_index_options(
    options: &[(String, String)],
) -> Result<HNSWIndexOptions, SQLError> {
    let mut params = HNSWIndexOptions::default();
    let mut seen = std::collections::BTreeSet::new();
    for (key, value) in options {
        if key.eq_ignore_ascii_case("m") {
            claim_index_option(&mut seen, "m", "hnsw", key)?;
            params.m = Some(parse_positive_usize_option("hnsw", key, value)?);
        } else if key.eq_ignore_ascii_case("ef_construction")
            || key.eq_ignore_ascii_case("ef-construction")
        {
            claim_index_option(&mut seen, "ef_construction", "hnsw", key)?;
            params.ef_construction = Some(parse_positive_usize_option("hnsw", key, value)?);
        } else if key.eq_ignore_ascii_case("ef_search") || key.eq_ignore_ascii_case("ef-search") {
            claim_index_option(&mut seen, "ef_search", "hnsw", key)?;
            params.ef_search = Some(parse_positive_usize_option("hnsw", key, value)?);
        } else if key.eq_ignore_ascii_case("rebuild_threshold")
            || key.eq_ignore_ascii_case("rebuild-threshold")
        {
            claim_index_option(&mut seen, "rebuild_threshold", "hnsw", key)?;
            params.rebuild_threshold = Some(parse_positive_usize_option("hnsw", key, value)?);
        } else if key.eq_ignore_ascii_case("seed") {
            claim_index_option(&mut seen, "seed", "hnsw", key)?;
            params.seed = Some(value.parse::<u64>().map_err(|_| {
                SQLError::TypeMismatch(format!(
                    "CREATE INDEX USING hnsw option `{key}` must be an unsigned integer"
                ))
            })?);
        } else {
            return Err(SQLError::Unsupported(format!(
                "CREATE INDEX USING hnsw option `{key}` is not supported"
            )));
        }
    }
    Ok(params)
}

fn claim_index_option(
    seen: &mut std::collections::BTreeSet<&'static str>,
    canonical: &'static str,
    access_method: &str,
    source: &str,
) -> Result<(), SQLError> {
    if !seen.insert(canonical) {
        return Err(SQLError::Unsupported(format!(
            "CREATE INDEX USING {access_method} option `{source}` duplicates `{canonical}`"
        )));
    }
    Ok(())
}

fn parse_positive_usize_option(
    access_method: &str,
    key: &str,
    value: &str,
) -> Result<usize, SQLError> {
    let parsed = value.parse::<usize>().map_err(|_| {
        SQLError::TypeMismatch(format!(
            "CREATE INDEX USING {access_method} option `{key}` must be a positive integer"
        ))
    })?;
    if parsed == 0 {
        return Err(SQLError::TypeMismatch(format!(
            "CREATE INDEX USING {access_method} option `{key}` must be a positive integer"
        )));
    }
    Ok(parsed)
}
