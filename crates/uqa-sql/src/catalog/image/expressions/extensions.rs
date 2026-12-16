//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Only identities and configuration are stored. Scripts stay with the host.

use super::{DefinitionImageReader, Frame};
use crate::{catalog::extensions::CapturedExtensions, SQLError};
use uqa_core::{memory::MemoryBudget, CancellationToken};

impl CapturedExtensions {
    pub fn image_reader<'a>(
        &'a self,
        memory: &'a MemoryBudget,
        cancellation: &'a CancellationToken,
    ) -> Result<DefinitionImageReader<'a>, SQLError> {
        let mut reader = DefinitionImageReader::start(
            Frame::NextExtension,
            super::super::EXTENSIONS,
            self.len(),
            memory,
            cancellation,
        )?;
        reader.extensions = Some(self.iter());
        Ok(reader)
    }
}

impl<'a> DefinitionImageReader<'a> {
    pub(super) fn next_extension(&mut self) -> Result<(), SQLError> {
        if let Some((name, row)) = self.extensions.as_mut().and_then(Iterator::next) {
            self.fields.text(name);
            self.fields.scalar(row.oid.get().to_le_bytes());
            self.fields.identity(row.owner);
            self.fields.scalar(row.namespace.get().to_le_bytes());
            self.fields.flag(row.relocatable);
            self.fields.text(&row.version);
            self.fields.text(&row.package);
            self.fields.text(&row.contract);
            self.fields.count(row.prerequisites.len());
            self.fields.count(row.members.len());
            self.fields.count(row.configuration.len());
            self.push(Frame::NextExtension)?;
            self.push(Frame::ExtensionConfiguration(&row.configuration))?;
            self.push(Frame::ExtensionMembers(&row.members))?;
            self.push(Frame::ExtensionPrerequisites(&row.prerequisites))?;
        }
        Ok(())
    }

    pub(super) fn extension_prerequisites(
        &mut self,
        values: &'a [std::num::NonZeroU32],
    ) -> Result<(), SQLError> {
        if let Some((oid, tail)) = values.split_first() {
            self.fields.scalar(oid.get().to_le_bytes());
            self.push(Frame::ExtensionPrerequisites(tail))?;
        }
        Ok(())
    }
    pub(super) fn extension_members(
        &mut self,
        values: &'a [crate::catalog::dependencies::ObjectAddress],
    ) -> Result<(), SQLError> {
        if let Some((address, tail)) = values.split_first() {
            self.fields.scalar(address.class_id.to_le_bytes());
            self.fields.scalar(address.object_id.to_le_bytes());
            self.push(Frame::ExtensionMembers(tail))?;
        }
        Ok(())
    }
    pub(super) fn next_privileges(&mut self) -> Result<(), SQLError> {
        if let Some((object, row)) = self.initial_privileges.as_mut().and_then(Iterator::next) {
            self.fields.scalar(object.class_id.to_le_bytes());
            self.fields.scalar(object.object_id.to_le_bytes());
            self.fields.scalar(object.sub_id.to_le_bytes());
            self.fields.count(row.acl.len());
            self.push(Frame::NextPrivileges)?;
            self.push(Frame::RightsEntries(&row.acl))?;
        }
        Ok(())
    }

    pub(super) fn rights_entries(
        &mut self,
        values: &'a [uqa_core::catalog_role::BoundACLEntry<
            crate::catalog::security::rights::ObjectRights,
        >],
    ) -> Result<(), SQLError> {
        if let Some((entry, tail)) = values.split_first() {
            self.fields.rights_entry(entry, true);
            self.push(Frame::RightsEntries(tail))?;
        }
        Ok(())
    }

    pub(super) fn extension_configuration(
        &mut self,
        values: &'a [crate::catalog::extensions::ExtensionConfiguration],
    ) -> Result<(), SQLError> {
        if let Some((row, tail)) = values.split_first() {
            self.fields.scalar(row.relation.get().to_le_bytes());
            self.fields.text(&row.condition);
            self.push(Frame::ExtensionConfiguration(tail))?;
        }
        Ok(())
    }
}

impl crate::catalog::extensions::CapturedInitialPrivileges {
    pub fn image_reader<'a>(
        &'a self,
        memory: &'a MemoryBudget,
        cancellation: &'a CancellationToken,
    ) -> Result<DefinitionImageReader<'a>, SQLError> {
        let mut reader = DefinitionImageReader::start(
            Frame::NextPrivileges,
            super::super::INITIAL_PRIVILEGES,
            self.len(),
            memory,
            cancellation,
        )?;
        reader.initial_privileges = Some(self.iter());
        Ok(reader)
    }
}

impl crate::catalog::extensions::CapturedModelInstances {
    pub fn image_reader<'a>(
        &'a self,
        memory: &'a MemoryBudget,
        cancellation: &'a CancellationToken,
    ) -> Result<DefinitionImageReader<'a>, SQLError> {
        let mut reader = DefinitionImageReader::start(
            Frame::NextModelInstance,
            super::super::MODEL_INSTANCES,
            self.len(),
            memory,
            cancellation,
        )?;
        reader.model_instances = Some(self.iter());
        Ok(reader)
    }
}

impl<'a> DefinitionImageReader<'a> {
    pub(super) fn next_model_instance(&mut self) -> Result<(), SQLError> {
        if let Some((name, row)) = self.model_instances.as_mut().and_then(Iterator::next) {
            self.fields.text(name);
            self.fields.scalar(row.oid.get().to_le_bytes());
            self.fields.scalar(row.object_id);
            self.fields.scalar(row.schema_generation);
            self.fields.scalar(row.index_generation);
            self.fields.scalar(row.storage_generation);
            self.fields.identity(row.owner);
            self.fields.scalar(row.extension.get().to_le_bytes());
            self.fields.scalar(row.export.get().to_le_bytes());
            self.fields.scalar(row.format.get().to_le_bytes());
            self.fields.text(&row.configuration);
            self.fields.count(row.grants.len());
            self.push(Frame::NextModelInstance)?;
            self.push(Frame::ModelGrants(&row.grants))?;
        }
        Ok(())
    }

    pub(super) fn model_grants(
        &mut self,
        entries: &'a [crate::catalog::extensions::ModelGrant],
    ) -> Result<(), SQLError> {
        if let Some((grant, rest)) = entries.split_first() {
            self.fields.scalar(grant.operation.get().to_le_bytes());
            self.fields.identity(grant.grantee);
            self.fields.identity(grant.grantor);
            self.push(Frame::ModelGrants(rest))?;
        }
        Ok(())
    }
}

impl crate::catalog::extensions::CapturedModelStatistics {
    pub fn image_reader<'a>(
        &'a self,
        memory: &'a MemoryBudget,
        cancellation: &'a CancellationToken,
    ) -> Result<DefinitionImageReader<'a>, SQLError> {
        let mut reader = DefinitionImageReader::start(
            Frame::NextModelStatistics,
            super::super::MODEL_STATISTICS,
            self.len(),
            memory,
            cancellation,
        )?;
        reader.model_statistics = Some(self.iter());
        Ok(reader)
    }
}

impl<'a> DefinitionImageReader<'a> {
    pub(super) fn next_model_statistics(&mut self) -> Result<(), SQLError> {
        if let Some((name, row)) = self.model_statistics.as_mut().and_then(Iterator::next) {
            self.fields.text(name);
            self.fields.scalar(row.oid.get().to_le_bytes());
            self.fields.scalar(row.object_id);
            self.fields.scalar(row.index_generation);
            self.fields.scalar(row.generation);
            self.fields.count(row.sections.len());
            self.push(Frame::NextModelStatistics)?;
            self.push(Frame::ModelSections(&row.sections))?;
        }
        Ok(())
    }

    pub(super) fn model_sections(
        &mut self,
        entries: &'a [crate::catalog::extensions::SectionStatistics],
    ) -> Result<(), SQLError> {
        if let Some((section, rest)) = entries.split_first() {
            self.fields.scalar(section.section.get().to_le_bytes());
            self.fields.scalar(section.records.to_le_bytes());
            self.fields.scalar(section.key_bytes.to_le_bytes());
            self.fields.scalar(section.value_bytes.to_le_bytes());
            self.push(Frame::ModelSections(rest))?;
        }
        Ok(())
    }
}
