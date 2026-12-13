//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Stream one publication member at a time, including its bound filter and attribute vector.

use super::{DefinitionImageReader, Frame};
use crate::{
    catalog::publications::{CapturedPublications, PublishedSchema, PublishedTable},
    SQLError,
};
use uqa_core::{memory::MemoryBudget, CancellationToken};

impl CapturedPublications {
    pub fn image_reader<'a>(
        &'a self,
        memory: &'a MemoryBudget,
        cancellation: &'a CancellationToken,
    ) -> Result<DefinitionImageReader<'a>, SQLError> {
        let mut reader = DefinitionImageReader::start(
            Frame::NextPublication,
            super::super::PUBLICATIONS,
            self.len(),
            memory,
            cancellation,
        )?;
        reader.publications = Some(self.iter());
        Ok(reader)
    }
}

impl<'a> DefinitionImageReader<'a> {
    pub(super) fn next_publication(&mut self) -> Result<(), SQLError> {
        if let Some((name, row)) = self.publications.as_mut().and_then(Iterator::next) {
            self.fields.text(name);
            self.fields.scalar(row.oid.get().to_le_bytes());
            self.fields.identity(row.owner);
            self.fields.flag(row.all_tables);
            for &event in crate::ast::PublishedActions::EVENTS {
                self.fields.flag(row.actions.contains(event));
            }
            self.fields.flag(row.via_root);
            self.fields.flag(row.stored_generated);
            self.fields.count(row.tables.len());
            self.fields.count(row.schemas.len());
            self.push(Frame::NextPublication)?;
            self.push(Frame::PublicationSchemas(&row.schemas))?;
            self.push(Frame::PublicationTables(&row.tables))?;
        }
        Ok(())
    }

    pub(super) fn publication_tables(
        &mut self,
        rows: &'a [PublishedTable],
    ) -> Result<(), SQLError> {
        if let Some((first, rest)) = rows.split_first() {
            self.fields.scalar(first.oid.get().to_le_bytes());
            self.fields.scalar(first.relation.get().to_le_bytes());
            self.fields.count(first.columns.len());
            self.fields.flag(first.filter.is_some());
            self.push(Frame::PublicationTables(rest))?;
            if let Some(expr) = &first.filter {
                self.push(Frame::Node(expr))?;
            }
            self.push(Frame::AttributeNumbers(&first.columns))?;
        }
        Ok(())
    }

    pub(super) fn publication_schemas(
        &mut self,
        rows: &'a [PublishedSchema],
    ) -> Result<(), SQLError> {
        if let Some((first, rest)) = rows.split_first() {
            self.fields.scalar(first.oid.get().to_le_bytes());
            self.fields.scalar(first.namespace.get().to_le_bytes());
            self.push(Frame::PublicationSchemas(rest))?;
        }
        Ok(())
    }
}
