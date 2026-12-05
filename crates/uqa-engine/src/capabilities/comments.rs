//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Retain description generations in the owning catalog transaction.

use crate::Engine;
use uqa_execution::catalog::{
    comments::{
        CommentPublication, CommentRegistry, ObjectCommentContext, ObjectCommentTransactions,
        ObjectCommentWrite,
    },
    object_annotation::ObjectAnnotationContext,
};

impl CommentPublication for Engine {
    fn comments(&self) -> Box<dyn std::ops::Deref<Target = CommentRegistry> + '_> {
        Box::new(self.durable.comments.read())
    }
    fn comments_write(&self) -> Box<dyn std::ops::DerefMut<Target = CommentRegistry> + '_> {
        Box::new(self.durable.comments.write())
    }
    fn comment_catalog(&self) -> Option<&dyn uqa_storage::CatalogFacade> {
        self.storage.catalog.as_deref()
    }
    fn comments_changed(&self) {
        self.note_catalog_registry_changed();
    }
}

impl ObjectCommentTransactions for Engine {
    fn with_object_comment_write(
        &self,
        write: ObjectCommentWrite<'_>,
    ) -> Result<(), uqa_sql::SQLError> {
        self.with_implicit_definition_transaction(|engine| {
            let catalog = engine.catalog_execution();
            write(&ObjectCommentContext {
                objects: ObjectAnnotationContext {
                    catalog: &catalog,
                    relations: engine,
                    shared: engine,
                    names: engine,
                    types: engine,
                    command: uqa_execution::catalog::object_annotation::AnnotationCommand::Comment,
                },
                comments: engine,
                notices: engine,
            })
        })
    }
}
