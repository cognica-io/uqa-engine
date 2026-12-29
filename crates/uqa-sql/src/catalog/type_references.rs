//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Native type references resolve against admitted identities without rebinding names.

use super::{
    composite_type::StoredComposite,
    domain::StoredDomain,
    enum_type::StoredEnum,
    range_type::StoredRange,
    relation_oids::RelationCatalogOids,
    shell_type::StoredShellType,
    type_definitions::TypeDefinitions,
    type_metadata,
    work::{inline, retire_entries, Work},
};
use crate::{
    ast::{ColumnType, RangeAlignment, UserTypeIdentity, UserTypeKind},
    SQLError,
};
mod expressions;

use uqa_core::{
    memory::{BudgetedMap, MemoryBudget, ProductionControl},
    CancellationToken,
};

/// The original selected type registries; relation owners supply their row-type identities separately.
pub struct TypeReferenceInput<'a> {
    pub domains: &'a TypeDefinitions<StoredDomain>,
    pub enums: &'a TypeDefinitions<StoredEnum>,
    pub composites: &'a TypeDefinitions<StoredComposite>,
    pub ranges: &'a TypeDefinitions<StoredRange>,
    pub shells: &'a TypeDefinitions<StoredShellType>,
}

struct Claim<'a> {
    kind: Option<UserTypeKind>,
    defined: bool,
    array: u32,
    relation: u32,
    domain: Option<&'a StoredDomain>,
    base: Option<&'a StoredShellType>,
    alignment: Option<RangeAlignment>,
}

impl Claim<'_> {
    fn new(kind: Option<UserTypeKind>, array: u32) -> Self {
        Self {
            kind,
            defined: true,
            array,
            relation: 0,
            domain: None,
            base: None,
            alignment: None,
        }
    }
}

/// Complete OID claims are installed before references are checked, allowing forward references while rejecting cross-family collisions. All payloads remain borrowed.
pub struct TypeReferences<'a> {
    claims: BudgetedMap<u32, Claim<'a>>,
    memory: &'a MemoryBudget,
    cancellation: &'a CancellationToken,
}

impl<'a> TypeReferences<'a> {
    pub fn new(
        input: TypeReferenceInput<'a>,
        rows: impl Iterator<Item = RelationCatalogOids>,
        memory: &'a MemoryBudget,
        cancellation: &'a CancellationToken,
    ) -> Result<Self, SQLError> {
        inline(Self::new_with_work(
            input,
            rows,
            memory,
            cancellation,
            &mut (),
        ))
    }

    /// Build the complete type identity index in declaration order on the invoking catalog work channel.
    pub async fn new_with_work(
        input: TypeReferenceInput<'a>,
        rows: impl Iterator<Item = RelationCatalogOids>,
        memory: &'a MemoryBudget,
        cancellation: &'a CancellationToken,
        work: &mut (impl Work + Send),
    ) -> Result<Self, SQLError> {
        let mut result = Self {
            claims: BudgetedMap::new(memory),
            memory,
            cancellation,
        };
        cancellation.check()?;
        for domain in input.domains.values() {
            let array = u32::try_from(type_metadata::pg_domain_array_oid(
                domain.oid,
                domain.array_oid,
            ))
            .map_err(|_| invalid("domain array identity"))?;
            let mut claim = Claim::new(Some(UserTypeKind::Domain), array);
            claim.domain = Some(domain);
            result.insert(domain.oid, claim, work).await?;
        }
        for definition in input.enums.values() {
            result
                .insert(
                    definition.oid,
                    Claim::new(Some(UserTypeKind::Enum), definition.array_oid),
                    work,
                )
                .await?;
        }
        for definition in input.composites.values() {
            let mut claim = Claim::new(Some(UserTypeKind::Composite), definition.array_oid);
            claim.relation = definition.relation_oid;
            result.insert(definition.oid, claim, work).await?;
        }
        for definition in input.ranges.values() {
            for (oid, array, kind) in [
                (definition.oid, definition.array_oid, UserTypeKind::Range),
                (
                    definition.multirange.oid,
                    definition.multirange.array_oid,
                    UserTypeKind::Multirange,
                ),
            ] {
                let mut claim = Claim::new(Some(kind), array);
                claim.alignment = Some(result.endpoint_alignment(&definition.subtype, work).await?);
                result.insert(oid, claim, work).await?;
            }
        }
        for definition in input.shells.values() {
            let claim = if let Some(array_oid) = definition.array_oid() {
                let mut base = Claim::new(Some(UserTypeKind::Base), array_oid);
                base.base = Some(definition);
                base
            } else {
                let mut shell = Claim::new(Some(UserTypeKind::Shell), 0);
                shell.defined = false;
                shell
            };
            result.insert(definition.oid, claim, work).await?;
        }
        for row in rows {
            cancellation.check()?;
            let Some(oid) = row.row_type else {
                return Err(invalid("relation has no row type"));
            };
            let mut claim = Claim::new(Some(UserTypeKind::Composite), row.array_type.unwrap_or(0));
            claim.relation = row.relation;
            result.insert(oid, claim, work).await?;
        }
        Ok(result)
    }

    async fn insert(
        &mut self,
        oid: u32,
        claim: Claim<'a>,
        work: &mut (impl Work + Send),
    ) -> Result<(), SQLError> {
        self.checkpoint(work).await?;
        let array = claim.array;
        self.insert_one(oid, claim)?;
        if array != 0 {
            self.insert_one(array, Claim::new(None, 0))?;
        }
        Ok(())
    }

    fn insert_one(&mut self, oid: u32, claim: Claim<'a>) -> Result<(), SQLError> {
        self.cancellation.check()?;
        if oid == 0
            || type_metadata::builtin_scalar_type(oid).is_some()
            || type_metadata::builtin_array_element(oid).is_some()
            || type_metadata::routine_pseudo_type_name(i64::from(oid)).is_some()
            || super::is_system_catalog_type_oid(oid)
            || self.claims.insert(oid, claim)?.is_some()
        {
            return Err(invalid("duplicate or reserved type OID"));
        }
        Ok(())
    }

    fn control(&self) -> ProductionControl<'a> {
        ProductionControl::new(self.memory, self.cancellation, self.cancellation)
    }

    /// A cast may also involve a domain. Its OID remains visible even though coercion uses the base type.
    pub fn accepts_declared_cast(&self, oid: u32) -> bool {
        self.claims.get(&oid).is_some_and(|claim| claim.defined)
    }

    /// Only scalar base types with a defined physical representation can share storage.
    pub fn binary_cast_type(
        &self,
        oid: u32,
        control: &ProductionControl<'_>,
    ) -> Result<uqa_core::memory::Produced<ColumnType>, SQLError> {
        if let Some(base) = self.claims.get(&oid).and_then(|claim| claim.base) {
            return Ok(base.column_type_with_control(control)?);
        }
        type_metadata::builtin_routine_type_with_control(oid, control)?
            .ok_or_else(|| invalid("invalid binary cast endpoint"))
    }

    /// A stored declaration or generated array can own a transform once it is defined. A domain can own an array type but cannot itself own a transform.
    pub fn accepts_declared_transform(&self, oid: u32) -> bool {
        self.claims
            .get(&oid)
            .is_some_and(|claim| claim.defined && claim.kind != Some(UserTypeKind::Domain))
    }

    pub async fn checkpoint(&self, work: &mut (impl Work + Send)) -> Result<(), SQLError> {
        self.cancellation.check()?;
        work.checkpoint().await?;
        self.cancellation.check()?;
        Ok(())
    }

    /// Release the index one claim at a time when all selected declarations have been accepted.
    pub async fn retire(self, work: &mut (impl Work + Send)) -> Result<(), SQLError> {
        let control = self.control();
        retire_entries(self.claims.into_entries(), &control, work).await
    }

    fn composite_oids(&self, oid: u32) -> Result<(u32, u32), SQLError> {
        self.cancellation.check()?;
        if let Some(definition) = super::composite_type::age_composites().find(|ty| ty.oid == oid) {
            return Ok((definition.array_oid, definition.relation_oid));
        }
        let claim = self.claim(oid, UserTypeKind::Composite)?;
        Ok((claim.array, claim.relation))
    }

    fn claim(&self, oid: u32, kind: UserTypeKind) -> Result<&Claim<'a>, SQLError> {
        self.cancellation.check()?;
        self.claims
            .get(&oid)
            .filter(|claim| claim.kind == Some(kind))
            .ok_or_else(|| invalid("missing type or different type kind"))
    }

    /// Stored names representing a bound user type resolve by kind and OID, independently of display names or search paths. Ordinary builtin and pseudo-type spellings retain their existing declaration validation.
    pub fn stored_name(&self, name: &str) -> Result<(), SQLError> {
        inline(self.stored_name_with_work(name, &mut ()))
    }

    pub async fn stored_name_with_work(
        &self,
        name: &str,
        work: &mut (impl Work + Send),
    ) -> Result<(), SQLError> {
        let control = self.control();
        let Some(identity) = UserTypeIdentity::parse_stored(name, &control, work, || {
            invalid("malformed stored type identity")
        })
        .await?
        else {
            return Ok(());
        };
        if identity.kind == UserTypeKind::Shell && identity.dimensions != 0 {
            return Err(invalid("array of an undefined type"));
        }
        if identity.kind == UserTypeKind::Domain
            && super::system_catalog_domain_with_control(identity.oid, &control)?.is_some()
        {
            return Ok(());
        }
        if identity.kind == UserTypeKind::Composite {
            self.composite_oids(identity.oid)?;
        } else {
            self.claim(identity.oid, identity.kind)?;
        }
        Ok(())
    }

    /// Check the physical identity fields carried with a concrete type, including nested arrays and domain bases. Reference names are descriptive and never replace the selected OID.
    pub fn column_type(&self, ty: &ColumnType) -> Result<(), SQLError> {
        inline(self.column_type_with_work(ty, &mut ()))
    }

    pub async fn column_type_with_work(
        &self,
        mut ty: &ColumnType,
        work: &mut (impl Work + Send),
    ) -> Result<(), SQLError> {
        loop {
            self.checkpoint(work).await?;
            match ty {
                ColumnType::Named(_) => return Err(invalid("unresolved column type")),
                ColumnType::Array(element) => ty = element,
                ColumnType::Domain {
                    oid,
                    array_oid,
                    collation_oid,
                    base,
                    ..
                } => {
                    if let Some(expected) =
                        super::system_catalog_domain_with_control(*oid, &self.control())?
                    {
                        let ColumnType::Domain {
                            array_oid: expected_array,
                            collation_oid: expected_collation,
                            base: expected_base,
                            ..
                        } = &*expected
                        else {
                            unreachable!("catalog domain projection");
                        };
                        self.domain_base(
                            (*oid, *array_oid, *collation_oid, base),
                            (*expected_array, *expected_collation, expected_base),
                            work,
                        )
                        .await?;
                    } else {
                        let definition = self
                            .claim(*oid, UserTypeKind::Domain)?
                            .domain
                            .expect("domain claim");
                        self.domain_base(
                            (*oid, *array_oid, *collation_oid, base),
                            (
                                definition.array_oid,
                                definition.definition.collation_oid,
                                &definition.definition.base,
                            ),
                            work,
                        )
                        .await?;
                    }
                    ty = base;
                }
                ColumnType::Base(reference) => {
                    let definition = self
                        .claim(reference.oid, UserTypeKind::Base)?
                        .base
                        .expect("base type claim");
                    if reference.object_id != definition.object_id
                        || definition
                            .definition
                            .as_ref()
                            .is_none_or(|base| base.metadata != reference.metadata)
                    {
                        return Err(invalid("base type incarnation or support metadata"));
                    }
                    return Ok(());
                }
                ColumnType::Enum(reference) => {
                    if self.claim(reference.oid, UserTypeKind::Enum)?.array != reference.array_oid {
                        return Err(invalid("enum array identity"));
                    }
                    return Ok(());
                }
                ColumnType::Composite(reference) => {
                    if self.composite_oids(reference.oid)?
                        != (reference.array_oid, reference.relation_oid)
                    {
                        return Err(invalid("composite relation or array identity"));
                    }
                    return Ok(());
                }
                ColumnType::DeclaredRange(reference)
                | ColumnType::DeclaredMultirange(reference) => {
                    let kind = if matches!(ty, ColumnType::DeclaredRange(_)) {
                        UserTypeKind::Range
                    } else {
                        UserTypeKind::Multirange
                    };
                    let claim = self.claim(reference.oid, kind)?;
                    if claim.array != reference.array_oid
                        || claim.alignment != Some(reference.alignment)
                    {
                        return Err(invalid("range array identity or alignment"));
                    }
                    return Ok(());
                }
                _ => return Ok(()),
            }
        }
    }

    async fn domain_base(
        &self,
        (oid, array, collation, base): (u32, Option<u32>, Option<u32>, &ColumnType),
        (expected_array, expected_collation, expected_base): (
            Option<u32>,
            Option<u32>,
            &ColumnType,
        ),
        work: &mut (impl Work + Send),
    ) -> Result<(), SQLError> {
        self.cancellation.check()?;
        if type_metadata::pg_domain_array_oid(oid, array)
            != type_metadata::pg_domain_array_oid(oid, expected_array)
            || collation != expected_collation
            || self.physical_identity(base, work).await?
                != self.physical_identity(expected_base, work).await?
        {
            return Err(invalid("domain base or physical identity"));
        }
        Ok(())
    }

    async fn physical_identity(
        &self,
        mut ty: &ColumnType,
        work: &mut (impl Work + Send),
    ) -> Result<(i64, i64), SQLError> {
        let array = matches!(ty, ColumnType::Array(_));
        while let ColumnType::Array(element) = ty {
            self.checkpoint(work).await?;
            ty = element;
        }
        if matches!(ty, ColumnType::Named(_)) {
            return Err(invalid("unresolved domain base"));
        }
        let oid = if array {
            type_metadata::pg_type_array_oid(ty)
        } else {
            type_metadata::pg_type_oid(ty)
        };
        Ok((oid, type_metadata::pg_type_modifier(ty)))
    }

    async fn endpoint_alignment(
        &self,
        mut ty: &ColumnType,
        work: &mut (impl Work + Send),
    ) -> Result<RangeAlignment, SQLError> {
        while let ColumnType::Domain { base, .. } = ty {
            self.checkpoint(work).await?;
            ty = base;
        }
        if matches!(ty, ColumnType::Named(_)) {
            return Err(invalid("unresolved range endpoint"));
        }
        Ok(RangeAlignment::for_endpoint(ty))
    }
}

fn invalid(reason: &'static str) -> SQLError {
    SQLError::Internal(format!("invalid native type reference: {reason}"))
}

mod membership;
pub use membership::TypeMembership;

#[cfg(test)]
mod tests;
