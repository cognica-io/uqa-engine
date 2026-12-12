//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Retain the table OID, bound expressions and original key numbers in the same catalog generation.

use super::{DefinitionImageReader, Frame};
use crate::{catalog::statistics::CapturedStatisticsObjects, SQLError};
use uqa_core::{memory::MemoryBudget, CancellationToken};

impl CapturedStatisticsObjects {
    pub fn image_reader<'a>(
        &'a self,
        memory: &'a MemoryBudget,
        cancellation: &'a CancellationToken,
    ) -> Result<DefinitionImageReader<'a>, SQLError> {
        let mut reader = DefinitionImageReader::start(
            Frame::NextStatisticsObject,
            super::super::STATISTICS_OBJECTS,
            self.len(),
            memory,
            cancellation,
        )?;
        reader.statistics = Some(self.iter());
        Ok(reader)
    }
}

impl DefinitionImageReader<'_> {
    pub(super) fn next_statistics_object(&mut self) -> Result<(), SQLError> {
        if let Some((key, row)) = self.statistics.as_mut().and_then(Iterator::next) {
            self.fields.text(&key.schema);
            self.fields.text(&key.name);
            self.fields.scalar(row.oid.get().to_le_bytes());
            self.fields.identity(row.owner);
            self.fields.scalar(row.table_oid.to_le_bytes());
            self.fields.flag(row.target.is_some());
            if let Some(value) = row.target {
                self.fields.scalar(value.to_le_bytes());
            }
            self.fields.count(row.keys.columns.len());
            self.fields.count(row.keys.expressions.len());
            for kind in crate::ast::StatisticsKind::ALL {
                self.fields.flag(row.keys.kinds.contains(&kind));
            }
            self.fields.flag(row.samples.local.is_some());
            self.fields.flag(row.samples.inherited.is_some());
            self.push(Frame::NextStatisticsObject)?;
            for (_, sample) in row.samples.iter().rev() {
                for field in sample.fields().into_iter().rev() {
                    self.push(Frame::Value(field))?;
                }
            }
            self.push(Frame::Nodes(&row.keys.expressions))?;
            self.push(Frame::AttributeNumbers(&row.keys.columns))?;
        }
        Ok(())
    }
}
