//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Security labels belong to an object's catalog address and the provider that assigned them.

use super::{
    dependencies::{ObjectAddress, DATABASE_CLASS, RELATION_CLASS, ROLE_CLASS},
    named_definitions::{
        sealed, CapturedDefinitions, DefinitionKey, DefinitionRegistry, StoredDefinition,
    },
};
use crate::{ast::RelationPersistence, plan::copy::SyntaxProduction, SQLError};
use uqa_core::{
    memory::{Budgeted, Produced, ProductionControl},
    CancellationToken,
};

pub type SecurityLabels = DefinitionRegistry<SecurityLabelKey, SecurityLabel>;
pub type CapturedSecurityLabels = CapturedDefinitions<SecurityLabelKey, SecurityLabel>;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct SecurityLabelKey {
    pub object: ObjectAddress,
    pub provider: String,
}

impl SecurityLabelKey {
    /// Labels on roles, databases, tablespaces and subscriptions reside in the shared catalog.
    pub const fn is_shared(&self) -> bool {
        use super::dependencies::{SUBSCRIPTION_CLASS, TABLESPACE_CLASS};
        matches!(
            self.object.class_id,
            DATABASE_CLASS | ROLE_CLASS | TABLESPACE_CLASS | SUBSCRIPTION_CLASS
        )
    }

    pub const fn catalog_relation(&self) -> super::VirtualRelation {
        if self.is_shared() {
            super::VirtualRelation::PgShSecLabel
        } else {
            super::VirtualRelation::PgSecLabel
        }
    }

    pub(crate) fn valid_address(&self) -> bool {
        use super::dependencies::{
            EVENT_TRIGGER_CLASS, LANGUAGE_CLASS, LARGE_OBJECT_CLASS, NAMESPACE_CLASS,
            PROCEDURE_CLASS, PUBLICATION_CLASS, SUBSCRIPTION_CLASS, TABLESPACE_CLASS, TYPE_CLASS,
        };
        matches!(
            self.object.class_id,
            RELATION_CLASS
                | TYPE_CLASS
                | PROCEDURE_CLASS
                | LANGUAGE_CLASS
                | NAMESPACE_CLASS
                | EVENT_TRIGGER_CLASS
                | LARGE_OBJECT_CLASS
                | PUBLICATION_CLASS
                | SUBSCRIPTION_CLASS
                | ROLE_CLASS
                | DATABASE_CLASS
                | TABLESPACE_CLASS
        ) && self.object.object_id != 0
            && (self.object.sub_id == 0
                || (self.object.class_id == RELATION_CLASS
                    && i16::try_from(self.object.sub_id).is_ok()))
            && !self.provider.is_empty()
    }
}

impl sealed::Key for SecurityLabelKey {}
impl DefinitionKey for SecurityLabelKey {
    type View = Self;
    fn payload_bytes(&self) -> usize {
        self.provider.capacity()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SecurityLabel {
    pub text: String,
    pub temporary: bool,
}

impl sealed::Definition for SecurityLabel {}
impl StoredDefinition<SecurityLabelKey> for SecurityLabel {
    fn is_temporary(&self, _: &SecurityLabelKey) -> bool {
        self.temporary
    }

    fn copy_definition(&self, control: &ProductionControl<'_>) -> Result<Produced<Self>, SQLError> {
        let output = SyntaxProduction::new(*control);
        let text = output.text(&self.text)?;
        output.finish(Self {
            text,
            temporary: self.temporary,
        })
    }
}

impl SecurityLabels {
    /// SQL NULL removes one provider's row. A provider may assign the empty string as a label.
    pub fn set_label(
        &mut self,
        key: SecurityLabelKey,
        label: Option<&str>,
        persistence: RelationPersistence,
    ) -> Result<(), SQLError> {
        if !key.valid_address() || key.provider.contains('\0') {
            return Err(SQLError::Internal(
                "invalid security label address or provider".into(),
            ));
        }
        if let Some(text) = label {
            if text.contains('\0') {
                return Err(SQLError::Internal("invalid security label text".into()));
            }
            let token = CancellationToken::new();
            let control = ProductionControl::new(self.budget(), &token, &token);
            let key_memory = self.budget().reserve(key.provider.capacity())?;
            let (text, memory) = control
                .copy_text(text)?
                .into_budgeted()
                .unwrap_or_else(|_| unreachable!("native labels use admitted construction"))
                .into_parts();
            self.insert_image_entry(
                Budgeted::new(key, key_memory),
                Budgeted::new(
                    SecurityLabel {
                        text,
                        temporary: persistence == RelationPersistence::Temporary,
                    },
                    memory,
                ),
            )?;
        } else {
            self.remove(&key)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uqa_core::{image_io::ImageDecodeWindow, memory::MemoryBudget};

    fn key(object: ObjectAddress, provider: &str) -> SecurityLabelKey {
        SecurityLabelKey {
            object,
            provider: provider.into(),
        }
    }

    #[test]
    fn captured_labels_keep_original_provider_values_and_exclude_temporary_objects() {
        let memory = MemoryBudget::new(2 << 20);
        let token = CancellationToken::new();
        let control = ProductionControl::new(&memory, &token, &token);
        let table = key(ObjectAddress::whole(RELATION_CLASS, 20001), "first");
        let column = key(ObjectAddress::column(20001, 2), "first");
        let second = key(table.object, "second");
        let role = key(ObjectAddress::whole(ROLE_CLASS, 20002), "first");
        assert!(role.is_shared());
        assert!(!column.is_shared());
        let mut labels = SecurityLabels::with_budget(&memory);
        for (entry, text) in [
            (&table, "original"),
            (&second, ""),
            (&column, "note"),
            (&role, "shared"),
        ] {
            labels
                .set_label(entry.clone(), Some(text), RelationPersistence::Permanent)
                .unwrap();
        }
        let temporary = key(ObjectAddress::whole(RELATION_CLASS, 20003), "first");
        labels
            .set_label(
                temporary.clone(),
                Some("session"),
                RelationPersistence::Temporary,
            )
            .unwrap();
        let parent = labels.capture(&control).unwrap();
        labels
            .set_label(table.clone(), Some("new"), RelationPersistence::Permanent)
            .unwrap();
        labels
            .set_label(column.clone(), None, RelationPersistence::Permanent)
            .unwrap();
        assert_eq!(labels.get(&table).unwrap().text, "new");
        assert!(labels.get(&column).is_none());
        assert_eq!(parent.get(&column).unwrap().text, "note");
        assert_eq!(parent.get(&table).unwrap().text, "original");
        let mut bytes = Vec::new();
        parent.write_image(&mut bytes, &token).unwrap();
        drop(parent);
        let resumed_memory = MemoryBudget::new(2 << 20);
        let direct =
            SecurityLabels::read_image(&mut bytes.as_slice(), &resumed_memory, &token).unwrap();
        let mut decoder =
            SecurityLabels::image_input(&resumed_memory, &resumed_memory, &token).unwrap();
        let mut source = bytes.as_slice();
        let resumed = loop {
            if let Some(result) = decoder
                .advance_with_window(&mut source, 1, ImageDecodeWindow { bytes: 3, steps: 1 })
                .unwrap()
            {
                break result;
            }
        };
        assert_eq!(
            direct.iter().collect::<Vec<_>>(),
            resumed.iter().collect::<Vec<_>>()
        );
        assert_eq!(direct.len(), 4);
        assert_eq!(direct.get(&second).unwrap().text, "");
        assert_eq!(direct.get(&role).unwrap().text, "shared");
        assert!(direct.get(&temporary).is_none());
        assert!(source.is_empty());
        let offset = bytes
            .windows(8)
            .position(|window| window == b"original")
            .unwrap();
        bytes[offset] = 0;
        assert!(
            SecurityLabels::read_image(&mut bytes.as_slice(), &resumed_memory, &token).is_err()
        );
    }
}
