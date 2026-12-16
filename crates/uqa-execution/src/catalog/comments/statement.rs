//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{set, CommentAddress, CommentPublication};
use crate::{
    catalog::{notices::CatalogNotices, object_annotation::ObjectAnnotationContext},
    row_locks::{shared_objects::CatalogTupleKey, RelationLockMode},
};
use uqa_sql::{
    ast::{CatalogObjectTarget, ObjectComment},
    SQLError, SQLNotice,
};

pub struct ObjectCommentContext<'a> {
    pub objects: ObjectAnnotationContext<'a>,
    pub comments: &'a dyn CommentPublication,
    pub notices: &'a dyn CatalogNotices,
}

pub type ObjectCommentWrite<'a> =
    Box<dyn FnOnce(&ObjectCommentContext<'_>) -> Result<(), SQLError> + 'a>;
pub trait ObjectCommentTransactions {
    fn with_object_comment_write(&self, write: ObjectCommentWrite<'_>) -> Result<(), SQLError>;
}

impl ObjectCommentContext<'_> {
    pub fn apply(&self, statement: &ObjectComment) -> Result<(), SQLError> {
        let bound = match self.objects.lock_target(&statement.target) {
            Err(SQLError::Routine { sqlstate, message })
                if sqlstate == "3D000"
                    && matches!(statement.target, CatalogObjectTarget::Database(_)) =>
            {
                self.notices
                    .notice(SQLNotice::warning(message).with_sqlstate(sqlstate));
                return Ok(());
            }
            result => result?,
        };
        let catalog = self.objects.catalog.catalog_read_view();
        bound.require_owner(&catalog, &self.objects.catalog.current_role())?;
        let relation = CommentAddress::from(bound.address).relation();
        let tuple = CatalogTupleKey::object_address(relation, bound.address);
        let mode = if statement
            .description
            .as_deref()
            .is_some_and(|text| !text.is_empty())
        {
            RelationLockMode::Exclusive
        } else {
            RelationLockMode::AccessExclusive
        };
        self.objects
            .shared
            .acquire_shared_catalog(tuple.lock(), mode)?
            .retain();
        self.objects.shared.refresh_shared_catalog()?;
        self.objects.relations.prepare_definition_write()?;
        set(
            self.comments,
            bound.address,
            bound.persistence,
            statement.description.as_deref(),
        )
    }
}
