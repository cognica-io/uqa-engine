//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Select storage for a relation at creation in the order `PostgreSQL` applies explicit clauses, partition inheritance and session settings.

use crate::{
    ast::{ColumnDef, RelationPersistence, RelationPlacement},
    catalog::{
        access_methods::{table_access_method, AccessMethodOid},
        tablespaces::{tablespace, Tablespace, DEFAULT_TABLESPACE, GLOBAL_TABLESPACE},
    },
    type_resolution::FunctionTypeResolver,
    SQLError,
};

/// The two session settings used when a relation's declaration leaves storage unspecified.
pub struct RelationPlacementDefaults {
    pub tablespace: String,
    pub access_method: String,
}

impl RelationPlacementDefaults {
    /// Select the tablespace before merging the row definition. A session's regular default applies to permanent and unlogged relations.
    pub fn select_tablespace(
        &self,
        declaration: &RelationPlacement,
        persistence: RelationPersistence,
        partitioned: bool,
        can_create: impl FnOnce(Tablespace) -> bool,
    ) -> Result<(), SQLError> {
        let selected = match declaration.tablespace.as_deref() {
            Some(name) => Some(tablespace(name).ok_or_else(|| SQLError::Routine {
                sqlstate: "42704".into(),
                message: format!("tablespace \"{name}\" does not exist"),
            })?),
            None if persistence == RelationPersistence::Temporary => None,
            None => tablespace(&self.tablespace),
        };
        let Some(space) = selected else {
            return Ok(());
        };
        if space.oid == DEFAULT_TABLESPACE {
            return if partitioned {
                Err(SQLError::Routine {
                    sqlstate: "0A000".into(),
                    message: "cannot specify default tablespace for partitioned relations".into(),
                })
            } else {
                Ok(())
            };
        }
        if !can_create(space) {
            return Err(SQLError::Routine {
                sqlstate: "42501".into(),
                message: format!("permission denied for tablespace {}", space.name),
            });
        }
        if space.oid == GLOBAL_TABLESPACE {
            return Err(SQLError::Routine {
                sqlstate: "22023".into(),
                message: "only shared relations can be placed in pg_global tablespace".into(),
            });
        }
        Ok(())
    }
}

/// `DefineRelation` builds the row descriptor and resolves its access method before `heap_create_with_catalog` checks attribute names and pseudo-types.
pub(super) fn finish_descriptor(
    types: &dyn FunctionTypeResolver,
    columns: &[ColumnDef],
    declaration: &RelationPlacement,
    partitioned: bool,
    parent: Option<AccessMethodOid>,
    default_method: &str,
) -> Result<Option<AccessMethodOid>, SQLError> {
    for column in columns {
        types.require_type_usage(&column.ty)?;
    }
    let name = declaration
        .access_method
        .as_deref()
        .or_else(|| (parent.is_none() && !partitioned).then_some(default_method));
    let method = match name {
        Some(name) => Some(table_access_method(name)?.ok_or_else(|| SQLError::Routine {
            sqlstate: "42704".into(),
            message: format!("access method \"{name}\" does not exist"),
        })?),
        None => parent,
    };
    super::validate_relation_column_names_and_types(columns)?;
    Ok(method)
}
