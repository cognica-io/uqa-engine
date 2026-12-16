//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind the input, key and family before publishing the class with its members.

use super::{error, oid, Changes, Kind, Lookup, SupportObject, TypeSupportContext};
use uqa_sql::{
    ast::IndexSupportAction as Action,
    catalog::{
        access_methods::AccessMethod,
        index::operator_families::{
            declared::{Class, NamedSupport, StoredName},
            slots::MethodSlots,
        },
    },
    SQLError,
};

pub(super) fn slots(method: &AccessMethod) -> Result<MethodSlots, SQLError> {
    method.support_slots().ok_or_else(|| {
        error(
            "0A000",
            format!(
                "access method \"{}\" does not define operator class support",
                method.name
            ),
        )
    })
}

pub(super) fn identifier(name: &str) -> Result<StoredName, SQLError> {
    StoredName::new(name)
        .ok_or_else(|| error("42602", format!("invalid catalog identifier \"{name}\"")))
}

impl TypeSupportContext<'_> {
    pub(super) fn create_index_support(
        &self,
        target: &Lookup<'_>,
        action: &Action,
        changes: &mut Changes<'_>,
    ) -> Result<(), SQLError> {
        let view = self.catalog.catalog_read_view();
        let (namespace, temporary) = target.creation_namespace(self, &view)?;
        self.require_support_admin(target.kind, "create")?;
        let owner = self.types.creation.bind_owner()?;
        let declaration = NamedSupport {
            name: identifier(&target.name)?,
            namespace,
            owner: owner.identity(),
        };
        let found = target
            .in_namespace(&changes.next, i64::from(namespace.get()))
            .is_some();
        match action {
            Action::CreateFamily => {
                if found {
                    return Err(target.duplicate(None));
                }
                changes.create(
                    self,
                    target.method.oid,
                    SupportObject::Family(declaration),
                    temporary,
                )?;
            }
            Action::CreateClass(spec) => {
                let method = target.method;
                let input = self.operator_type(&spec.input, true)?;
                let family = if let Some(name) = &spec.family {
                    let family =
                        Lookup::new(Kind::Family, method, name)?.resolve(&self.catalog, &view)?;
                    oid(family.oid)?
                } else {
                    let lookup = Lookup {
                        kind: Kind::Family,
                        method,
                        schema: target.schema.clone(),
                        name: target.name.clone(),
                    };
                    if let Some(identity) =
                        lookup.in_namespace(&changes.next, i64::from(namespace.get()))
                    {
                        oid(identity.oid)?
                    } else {
                        changes.create(
                            self,
                            method.oid,
                            SupportObject::Family(declaration),
                            temporary,
                        )?
                    }
                };
                let members = self.prepare_members(method, family, Some(input), &spec.members)?;
                if found {
                    return Err(target.duplicate(None));
                }
                if spec.is_default {
                    if let Some(existing) = changes.next.classes().find(|row| {
                        row.default
                            && row.input == input.get()
                            && row.identity.method == method.oid.0
                    }) {
                        let ty = &spec.input.written;
                        return Err(SQLError::Diagnostic {
                            sqlstate: "42710".into(),
                            message: format!(
                                "could not make operator class \"{}\" be default for type {ty}",
                                target.name
                            ),
                            detail: Some(format!(
                                "Operator class \"{}\" already is the default.",
                                existing.identity.name
                            )),
                            hint: None,
                        });
                    }
                }
                let temporary = temporary
                    || members.requires_temporary_class()
                    || self.session_type(input)?
                    || members
                        .key
                        .map(|key| self.session_type(key))
                        .transpose()?
                        .unwrap_or(false);
                let class = Class {
                    declaration,
                    input,
                    family,
                    key: members.key,
                    is_default: spec.is_default,
                };
                let class_oid =
                    changes.create(self, method.oid, SupportObject::Class(class), temporary)?;
                self.install_members(changes, Some(class_oid), members)?;
            }
            _ => unreachable!("only creation commands"),
        }
        self.types.creation.retain_owner(&owner)?;
        Ok(())
    }
}
