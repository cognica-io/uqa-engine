//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Check support references before publishing the restored catalog.

use super::{operator_links::Functions, routine_links, CatalogWork, SQLError};
use crate::catalog::CatalogReadView;
use uqa_core::memory::{BudgetedMap, ProductionControl};
use uqa_sql::catalog::{
    access_methods::{AccessMethodOID, BTREE},
    dependencies::OPFAMILY_CLASS,
    index::{
        operator_classes::builtin_operator_classes,
        operator_families::{
            declared::{IndexSupport, Member, MemberTarget, StoredIndexSupport, SupportObject},
            slots::{function_types, Attachment},
            FAMILY_OPERATORS, OPERATOR_FAMILIES, SUPPORT_PROCEDURES,
        },
    },
    oids::schema_oid,
    operators::OperandType,
    PG_CATALOG_SCHEMA,
};

fn invalid(id: u32, part: &str) -> SQLError {
    SQLError::Internal(format!(
        "invalid {part} in stored index support object {id}"
    ))
}

fn family_method(registry: &IndexSupport, oid: u32) -> Option<AccessMethodOID> {
    if let Some(row) = registry.get(&oid) {
        return matches!(row.object, SupportObject::Family(_)).then_some(row.method);
    }
    OPERATOR_FAMILIES
        .iter()
        .find(|f| f.oid == oid)
        .map(|f| AccessMethodOID(f.method))
}

fn check_named(row: &StoredIndexSupport, catalog: &IndexSupport) -> Result<(), SQLError> {
    let Some((kind, named)) = row.object.declaration() else {
        return Ok(());
    };
    let method = row.method.0;
    let id = row.oid.get();
    let matches = |oid, am, name: &str| {
        id == oid
            || (am == method
                && i64::from(named.namespace.get()) == schema_oid(PG_CATALOG_SCHEMA)
                && named.name.as_str() == name)
    };
    let duplicate = if kind.catalog_class() == OPFAMILY_CLASS {
        OPERATOR_FAMILIES
            .iter()
            .any(|f| matches(f.oid, f.method, f.name))
    } else {
        builtin_operator_classes().any(|c| matches(c.oid, c.method, c.name))
    };
    if duplicate || !named.owner.is_valid() {
        return Err(invalid(id, "name or owner"));
    }
    if let SupportObject::Class(c) = row.object {
        let method_info = row
            .method
            .resolve()
            .and_then(|method| method.support_slots())
            .ok_or_else(|| invalid(id, "access method"))?;
        if family_method(catalog, c.family.get()) != Some(row.method)
            || c.key
                .is_some_and(|key| !method_info.storage || key == c.input)
            || (c.is_default
                && builtin_operator_classes()
                    .any(|b| b.method == method && b.input == c.input.get() && b.default))
        {
            return Err(invalid(id, "family, storage or default"));
        }
    }
    Ok(())
}

fn check_parent(
    catalog: &IndexSupport,
    row: &StoredIndexSupport,
    member: Member,
) -> Result<(), SQLError> {
    let id = row.oid.get();
    let s = member.slot;
    if family_method(catalog, s.family.get()) != Some(row.method) {
        return Err(invalid(id, "member family"));
    }
    let Some(class) = member.class else {
        return Ok(());
    };
    let (family, input, method) = if let Some(parent) = catalog.get(&class.get()) {
        let SupportObject::Class(c) = parent.object else {
            return Err(invalid(id, "member owner"));
        };
        (c.family.get(), c.input.get(), parent.method.0)
    } else {
        let Some(c) = builtin_operator_classes().find(|c| c.oid == class.get()) else {
            return Err(invalid(id, "member owner"));
        };
        (c.family, c.input, c.method)
    };
    let attachment = member.attachment(row.method);
    if family != s.family.get()
        || method != row.method.0
        || attachment == Attachment::Family
        || (attachment == Attachment::MatchingClass && input != s.left.get())
    {
        return Err(invalid(id, "member attachment"));
    }
    Ok(())
}

pub(super) async fn collect(
    view: &CatalogReadView,
    functions: &mut Functions<'_>,
    control: &ProductionControl<'_>,
    work: &mut (impl CatalogWork + Send),
) -> Result<(), SQLError> {
    let catalog = &view.snapshot().definitions.index_support;
    let mut names = BudgetedMap::new(functions.budget());
    let mut defaults = BudgetedMap::new(functions.budget());
    let mut members = BudgetedMap::new(functions.budget());
    let mut operators = BudgetedMap::new(functions.budget());
    for (&id, row) in catalog.durable_entries() {
        control.check()?;
        work.checkpoint().await?;
        if id != row.oid.get() {
            return Err(invalid(id, "identity"));
        }
        let method = row.method.0;
        if let Some((kind, named)) = row.object.declaration() {
            check_named(row, catalog)?;
            let key = (kind.catalog_class(), method, named.namespace, named.name);
            if names.insert(key, ())?.is_some() {
                return Err(invalid(id, "duplicate name"));
            }
            if let SupportObject::Class(class) = row.object {
                if class.is_default && defaults.insert((method, class.input), ())?.is_some() {
                    return Err(invalid(id, "duplicate default"));
                }
            }
        }
        let SupportObject::Member(member) = row.object else {
            continue;
        };
        let s = member.slot;
        check_parent(catalog, row, member)?;
        let key = (
            member.kind().catalog_class(),
            s.family,
            s.left,
            s.right,
            s.number,
        );
        if members.insert(key, ())?.is_some() {
            return Err(invalid(id, "duplicate member"));
        }
        let same = |oid, family, left, right, number| {
            oid == id
                || (family == s.family.get()
                    && left == s.left.get()
                    && right == s.right.get()
                    && number == s.number)
        };
        match member.target {
            MemberTarget::Function(function) => {
                if SUPPORT_PROCEDURES
                    .iter()
                    .any(|p| same(p.oid, p.family, p.left_type, p.right_type, p.number))
                {
                    return Err(invalid(id, "duplicate function"));
                }
                functions.insert(function.get(), None)?;
            }
            MemberTarget::Operator {
                operator,
                sort_family,
            } => {
                let key = (s.family, operator, sort_family.is_some());
                if operators.insert(key, ())?.is_some()
                    || FAMILY_OPERATORS.iter().any(|op| {
                        same(op.oid, op.family, op.left_type, op.right_type, op.strategy)
                            || (op.family == s.family.get()
                                && op.operator == operator.get()
                                && (op.sort_family != 0) == sort_family.is_some())
                    })
                {
                    return Err(invalid(id, "duplicate operator"));
                }
            }
        }
    }
    Ok(())
}

pub(super) async fn validate(
    view: &CatalogReadView,
    functions: &Functions<'_>,
    control: &ProductionControl<'_>,
    work: &mut (impl CatalogWork + Send),
) -> Result<(), SQLError> {
    let catalog = &view.snapshot().definitions.index_support;
    for (&id, row) in catalog.durable_entries() {
        control.check()?;
        work.checkpoint().await?;
        let SupportObject::Member(member) = row.object else {
            continue;
        };
        let method = row.method.resolve().ok_or_else(|| invalid(id, "method"))?;
        let support = method.support_slots().ok_or_else(|| invalid(id, "slots"))?;
        let s = member.slot;
        support
            .number(member.kind(), i32::from(s.number))
            .map_err(|_| invalid(id, "member number"))?;
        match member.target {
            MemberTarget::Operator {
                operator,
                sort_family,
            } => {
                let op = view
                    .operator_by_oid(operator.get())
                    .ok_or_else(|| invalid(id, "operator"))?;
                if op.left != s.left.get() || op.right != s.right.get() || op.function == 0 {
                    return Err(invalid(id, "operator signature"));
                }
                if let Some(sort) = sort_family {
                    if !support.ordering || family_method(catalog, sort.get()) != Some(BTREE.oid) {
                        return Err(invalid(id, "sort family"));
                    }
                } else if op.result != OperandType::Bool as u32 {
                    return Err(invalid(id, "search result"));
                }
            }
            MemberTarget::Function(function) => {
                let target = routine_links::target(functions, function.get())
                    .ok_or_else(|| invalid(id, "function"))?;
                let signature = target.support_signature(view, control, work).await?;
                let pair = Some([i64::from(s.left.get()), i64::from(s.right.get())]);
                function_types(
                    method,
                    s.number,
                    signature.arguments(),
                    signature.return_type,
                    pair,
                    member.class.and_then(|class| {
                        catalog
                            .classes()
                            .find(|row| row.identity.oid == class.get())
                            .map(|row| i64::from(row.input))
                    }),
                )
                .map_err(|_| invalid(id, "function signature"))?;
            }
        }
    }
    Ok(())
}
