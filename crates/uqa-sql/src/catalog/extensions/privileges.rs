//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The durable part of `pg_init_privs` belongs to the affected object. A script can grant rights on a pre-existing object without taking ownership of it.

use crate::{
    catalog::{
        dependencies::ObjectAddress,
        named_definitions::{sealed, CapturedDefinitions, DefinitionRegistry, StoredDefinition},
    },
    SQLError,
};
use uqa_core::memory::{Budgeted, Produced, ProductionControl};
pub type InitialPrivileges = DefinitionRegistry<ObjectAddress, ExtensionPrivileges>;
pub type CapturedInitialPrivileges = CapturedDefinitions<ObjectAddress, ExtensionPrivileges>;

impl sealed::Definition for ExtensionPrivileges {}
impl StoredDefinition<ObjectAddress> for ExtensionPrivileges {
    fn is_temporary(&self, _: &ObjectAddress) -> bool {
        false
    }
    fn copy_definition(&self, control: &ProductionControl<'_>) -> Result<Produced<Self>, SQLError> {
        let output = crate::plan::copy::SyntaxProduction::new(*control);
        let acl = crate::catalog::security::capture::acl_entries(&self.acl, &output)?;
        output.finish(Self { acl })
    }
}

impl InitialPrivileges {
    pub fn read_privileges(
        &mut self,
        key: ObjectAddress,
        text: &str,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        use crate::ast::stored_input::{invalid, Input};
        let mut input = Input::new(text, *control);
        let first = input.next()?;
        let values = input.array(first, Input::rights_grant)?;
        input.end()?;
        let (acl, memory) = values
            .into_budgeted()
            .map_err(|_| SQLError::Internal("stored privileges require a memory budget".into()))?
            .into_parts();
        let row = ExtensionPrivileges { acl };
        if !row.valid(key) || self.contains_key(&key) {
            return Err(invalid().into());
        }
        self.insert_image_entry(
            Budgeted::new(key, self.budget().empty_reservation()),
            Budgeted::new(row, memory),
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtensionPrivileges {
    pub acl: crate::catalog::security::default_acl::Entries,
}

impl ExtensionPrivileges {
    pub(crate) fn valid(&self, object: ObjectAddress) -> bool {
        use crate::ast::DefaultACLObject;
        use crate::catalog::dependencies::{
            FOREIGN_SERVER_CLASS, FOREIGN_WRAPPER_CLASS, NAMESPACE_CLASS, PROCEDURE_CLASS,
            RELATION_CLASS, TYPE_CLASS,
        };
        use crate::catalog::security::rights::{ObjectRights, Privilege};
        let rights = match (object.class_id, object.sub_id) {
            (RELATION_CLASS, 0) => ObjectRights(
                DefaultACLObject::Table.rights().0 | DefaultACLObject::Sequence.rights().0,
            ),
            (RELATION_CLASS, 1..) => ObjectRights::of(&[
                Privilege::Select,
                Privilege::Insert,
                Privilege::Update,
                Privilege::References,
            ]),
            (NAMESPACE_CLASS, 0) => DefaultACLObject::Schema.rights(),
            (PROCEDURE_CLASS, 0) => DefaultACLObject::Routine.rights(),
            (TYPE_CLASS | FOREIGN_SERVER_CLASS | FOREIGN_WRAPPER_CLASS, 0) => {
                DefaultACLObject::Type.rights()
            }
            _ => return false,
        };
        object.object_id != 0 && self.acl.iter().all(|entry| rights.admits_entry(entry))
    }
}
