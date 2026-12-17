//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{
    AddressForm, KeyValueBatch, ModelChange, ModelEdit, ModelNamespace, ModelRecordKey,
    ModelSection, ModelView, ModelWrite,
};
use crate::{
    model_records::{add_counter, ModelRecordKind},
    mvcc::{SerializableKeySpace, SerializablePredicate, VersionError, VersionResult},
};
use uqa_core::memory::BudgetedMap;

#[derive(Clone, Copy)]
enum Preview<'a> {
    Replacement(Option<&'a [u8]>),
    Counter(i64),
}

impl<'a> ModelEdit<'a> {
    fn kind(self) -> ModelRecordKind {
        match self {
            Self::Replace { .. } => ModelRecordKind::Data,
            Self::Add(_) => ModelRecordKind::Counter,
        }
    }
    fn next(self, current: Option<&[u8]>) -> VersionResult<Preview<'a>> {
        match self {
            Self::Replace {
                expected,
                replacement,
            } => {
                if expected.is_none() && replacement.is_none() {
                    return Err(VersionError::InvalidEncoding("empty model edit"));
                }
                if current != expected {
                    return Err(VersionError::ModelValueConflict);
                }
                Ok(Preview::Replacement(replacement))
            }
            Self::Add(delta) => Ok(Preview::Counter(add_counter(current, delta)?)),
        }
    }
}

impl ModelView<'_> {
    pub fn apply(
        &self,
        namespace: ModelNamespace,
        write: ModelWrite<'_>,
        batch: &mut dyn KeyValueBatch,
    ) -> VersionResult<()> {
        self.control.check()?;
        let ModelWrite::Stage(changes) = write else {
            let prefix = ModelRecordKey::namespace_prefix(namespace, self.control)?;
            let key = self
                .layout
                .address(&prefix, AddressForm::Prefix, self.control)?;
            if batch.serializable_participant().is_some() {
                batch
                    .observe_serializable_write(SerializablePredicate::object(namespace.object))?;
            }
            batch.delete_prefix(&key)?;
            return Ok(());
        };
        // Evaluate in invocation order, including repeated edits to the same
        // logical key. Only the final preview per physical record enters the batch.
        let mut updates = BudgetedMap::new(self.control.memory());
        for &ModelChange { section, key, edit } in changes {
            self.control.check()?;
            let part = ModelSection {
                namespace,
                section,
                kind: edit.kind(),
            };
            let index = (part, key);
            let next = match updates.get(&index) {
                Some(Preview::Counter(value)) => edit.next(Some(&value.to_be_bytes()))?,
                Some(Preview::Replacement(value)) => edit.next(*value)?,
                None => self.initial(part, key, edit)?,
            };
            updates.insert(index, next)?;
        }
        for (&(section, suffix), preview) in &updates {
            self.control.check()?;
            let address = ModelRecordKey::key(section, suffix, self.control)?;
            let key = self
                .layout
                .address(&address, AddressForm::Key, self.control)?;
            if batch.serializable_participant().is_some() {
                batch.observe_serializable_write(SerializablePredicate::point(
                    namespace.object,
                    SerializableKeySpace::Rows,
                    &address,
                ))?;
            }
            match preview {
                Preview::Replacement(None) => batch.delete(&key)?,
                Preview::Replacement(Some(value)) => {
                    let row = self.layout.encode(&address, value, self.control)?;
                    batch.put(&key, &row)?;
                }
                Preview::Counter(value) => {
                    let bytes = value.to_be_bytes();
                    let row = self.layout.encode(&address, &bytes, self.control)?;
                    batch.replace_model_counter(&key, &row)?;
                }
            }
        }
        self.control.check()?;
        Ok(())
    }

    fn initial<'a>(
        &self,
        section: ModelSection,
        suffix: &[u8],
        edit: ModelEdit<'a>,
    ) -> VersionResult<Preview<'a>> {
        let address = ModelRecordKey::key(section, suffix, self.control)?;
        let key = self
            .layout
            .address(&address, AddressForm::Key, self.control)?;
        let mut next = None;
        self.reader
            .visit_value_budgeted(&key, self.control, &mut |value| {
                let decoded = value
                    .map(|row| self.layout.decode(&key, row, self.control))
                    .transpose()
                    .map_err(VersionError::into_storage_error)?;
                next = Some(edit.next(decoded.map(|(_, payload)| payload)));
                Ok(())
            })?;
        next.ok_or(VersionError::InvalidEncoding("model read without result"))?
    }
}
