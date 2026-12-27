//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Routine type references, polymorphic signatures, and declaration validation.

use crate::{
    ast::{
        AlterRoutineStmt, ColumnDef, ColumnType, CreateFunction, ExpressionPseudoType,
        FunctionReturns, RoutineColumnTypeReference,
    },
    type_resolution::canonical_routine_type_name,
    SQLError,
};

mod validation;
pub use validation::validate_routine_declaration_from_input;
mod captured;
mod parameters;
pub(super) use captured::validate_language as validate_routine_language;
pub use captured::{
    catalog_variadic_array, validate_captured_declaration, CapturedDeclarationCheck,
    CapturedDeclarationStep, CapturedVariadicArgument,
};

mod shells;
pub use shells::RoutineShellTypes;

/// `PostgreSQL` identifies a trigger handler by its result type, including a declaration that retains the `SETOF` flag.
pub fn routine_returns_trigger(definition: &CreateFunction) -> bool {
    crate::catalog::work::inline(routine_returns_trigger_with_work(
        definition,
        &uqa_core::memory::ProductionControl::uncontrolled(),
        &mut (),
    ))
    .expect("ordinary trigger type normalization cannot be cancelled or limited")
}

pub(crate) async fn routine_returns_trigger_with_work(
    definition: &CreateFunction,
    control: &uqa_core::memory::ProductionControl<'_>,
    work: &mut (impl crate::catalog::work::Work + Send),
) -> Result<bool, SQLError> {
    Ok(
        trigger_handler_type_with_work(definition, control, work).await?
            == Some(ExpressionPseudoType::Trigger),
    )
}

/// The PL/pgSQL entry point selected by the catalog result type, before compiling a deferred body.
pub fn trigger_handler_type(
    definition: &CreateFunction,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<Option<ExpressionPseudoType>, SQLError> {
    crate::catalog::work::inline(trigger_handler_type_with_work(definition, control, &mut ()))
}

async fn trigger_handler_type_with_work(
    definition: &CreateFunction,
    control: &uqa_core::memory::ProductionControl<'_>,
    work: &mut (impl crate::catalog::work::Work + Send),
) -> Result<Option<ExpressionPseudoType>, SQLError> {
    let (FunctionReturns::Scalar { type_name } | FunctionReturns::SetOf { type_name }) =
        &definition.returns
    else {
        return Ok(None);
    };
    control.check()?;
    // Registration stores user-defined types by object identity and bootstrap pseudo-types by
    // catalog name. Parsed declarations can still carry the qualified or quoted identifier.
    let Some(result) = crate::catalog::work::reference(type_name, control, work).await? else {
        return Ok(None);
    };
    if result.schema.is_some_and(|schema| {
        schema != uqa_core::RelationName::decoded(crate::catalog::PG_CATALOG_SCHEMA)
    }) {
        return Ok(None);
    }
    Ok(ExpressionPseudoType::from_identifier(result.name).filter(|ty| ty.is_trigger_handler()))
}

pub trait RoutineTypeCatalog {
    /// Resolve explicit procedural collations under the routine's effective namespace.
    fn routine_collation_catalog(
        &self,
    ) -> Option<&dyn crate::type_resolution::FunctionTypeResolver> {
        None
    }

    /// Type conversions visible in the same retained statement catalog.
    fn routine_cast_catalog(&self) -> Option<&dyn crate::expr::SQLValueCatalog> {
        None
    }

    /// The registered transform for this type in this language, if present in the current catalog.
    fn transform_oid(
        &self,
        _key: crate::catalog::transforms::TransformKey,
    ) -> Option<std::num::NonZeroU32> {
        None
    }

    /// Whether this particular domain currently enforces a CHECK or NOT NULL. A catalog without a constraint view leaves its coercions executable.
    fn domain_has_constraints_with_control(
        &self,
        _oid: u32,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<bool>, SQLError> {
        control.check()?;
        Ok(None)
    }

    /// Resolve an undefined type without inventing a value layout.
    fn shell_type_oid(&self, _name: &str) -> Result<Option<u32>, SQLError> {
        Ok(None)
    }
    fn require_type_oid_usage(&self, _oid: u32) -> Result<(), SQLError> {
        Err(SQLError::Internal(
            "routine catalog cannot check an undefined type's USAGE".into(),
        ))
    }
    fn try_describe_table(&self, reference: &str) -> Result<Option<Vec<ColumnDef>>, String>;
    fn resolve_catalog_column_type(&self, name: &str) -> Option<ColumnType>;
    fn resolve_catalog_column_type_with_control(
        &self,
        name: &str,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<uqa_core::memory::Produced<ColumnType>>, SQLError> {
        control.check()?;
        self.resolve_catalog_column_type(name)
            .map(|ty| {
                if control.budget().is_none() {
                    Ok(control.finish(ty, None)?)
                } else {
                    ty.clone_with_control(control).map_err(Into::into)
                }
            })
            .transpose()
    }
    fn resolve_catalog_column_type_name(&self, name: &str) -> Result<ColumnType, SQLError>;
    /// An external catalog may return owned metadata; native catalogs override this to admit the selected projection before allocation.
    fn resolve_catalog_column_type_name_with_control(
        &self,
        name: &str,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<uqa_core::memory::Produced<ColumnType>, SQLError> {
        control.check()?;
        let ty = self.resolve_catalog_column_type_name(name)?;
        if control.budget().is_none() {
            Ok(control.finish(ty, None)?)
        } else {
            ty.clone_with_control(control).map_err(Into::into)
        }
    }
    fn resolve_catalog_user_type_by_oid(&self, oid: u32) -> Option<ColumnType>;
    /// `USAGE` on a type a routine declares, as [`crate::FunctionTypeResolver::require_type_usage`] requires it.
    fn require_type_usage(&self, ty: &ColumnType) -> Result<(), SQLError>;
    /// The name `PostgreSQL`'s `format_type_be` gives a type in messages.
    fn format_type(&self, ty: &ColumnType) -> Result<String, SQLError>;
    fn format_type_with_control(
        &self,
        ty: &ColumnType,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<uqa_core::memory::Produced<String>, SQLError> {
        control.check()?;
        let name = self.format_type(ty)?;
        if control.budget().is_none() {
            Ok(control.finish(name, None)?)
        } else {
            control.copy_text(&name).map_err(Into::into)
        }
    }
    /// Render a carried record field's type identity in a runtime diagnostic.
    fn format_type_oid(&self, oid: u32) -> Result<String, SQLError> {
        match self.resolve_catalog_user_type_by_oid(oid) {
            Some(ty) => self.format_type(&ty),
            None => Ok(crate::catalog::type_metadata::catalog_type_name(i64::from(oid)).into()),
        }
    }
    /// Live composite attributes used to validate a SQL routine's returned row.
    fn composite_types(&self) -> Option<&dyn crate::expr::composites::CompositeTypeCatalog> {
        None
    }
}

/// Catalog result identity of a validated declaration, independent of whether `RETURNS` was written. Procedures expose `record` for any output parameters; functions use the declared or inferred scalar/record type.
#[must_use]
pub fn result_type_name(def: &CreateFunction) -> &str {
    let mut outputs = def.output_params();
    if def.is_procedure {
        return if outputs.next().is_none() {
            "void"
        } else {
            "record"
        };
    }
    match &def.returns {
        FunctionReturns::Scalar { type_name } | FunctionReturns::SetOf { type_name } => type_name,
        FunctionReturns::Table | FunctionReturns::None => match (outputs.next(), outputs.next()) {
            (Some(output), None) => &output.type_name,
            (None, None) => "void",
            _ => "record",
        },
    }
}

/// Resolve the declared argument and result types, as `interpret_function_parameter_list` and `compute_return_type` do. Each argument in order requires `USAGE` on its type, a missing one named as written and unquoted; then no input may follow a VARIADIC argument, nor an output in a procedure, a VARIADIC argument must be an array, a name may not repeat within one direction, only inputs may have defaults, and after one every input needs one, as every procedure output does not. The result type follows, a missing one quoted.
pub fn resolve_routine_type_references(
    context: &super::compilation::RoutineCompilationContext<'_>,
    def: &mut CreateFunction,
    create_shell: impl FnOnce(&str) -> Result<u32, SQLError>,
) -> Result<RoutineShellTypes, SQLError> {
    let catalog = context.types;
    let mut shells = RoutineShellTypes::default();
    resolve_parameter_type_references(context, def, &mut shells)?;
    let written = def.return_written_type.take();
    match &mut def.returns {
        FunctionReturns::Scalar { type_name } | FunctionReturns::SetOf { type_name } => {
            if let Some(oid) = shells.result(
                context,
                &def.language,
                type_name,
                def.return_type_reference.as_ref(),
            )? {
                *type_name = shells::identity(oid);
            } else {
                *type_name = resolve_used_routine_type(
                    catalog,
                    type_name,
                    DeclarationSite::Signature,
                    def.return_type_reference.as_ref(),
                    MissingRoutineType::Result(written.as_deref()),
                )
                .or_else(|error| {
                    if def.language != crate::catalog::languages::RoutineLanguage::C
                        || def.return_type_reference.is_some()
                        || error.sqlstate() != Some("42704")
                    {
                        return Err(error);
                    }
                    shells.create_result(context, type_name, written.as_deref(), create_shell)
                })?;
            }
        }
        FunctionReturns::None | FunctionReturns::Table => {}
    }
    def.return_type_reference = None;
    Ok(shells)
}

/// Bind ordered argument types and defaults before inspecting the declared result.
fn resolve_parameter_type_references(
    context: &super::compilation::RoutineCompilationContext<'_>,
    def: &mut CreateFunction,
    shells: &mut RoutineShellTypes,
) -> Result<(), SQLError> {
    let catalog = context.types;
    let mut layout = parameters::ParameterLayout::default();
    for index in 0..def.params.len() {
        let (previous, rest) = def.params.split_at_mut(index);
        let parameter = &mut rest[0];
        let written = parameter.written_type.take();
        let shell_oid = shells.argument(
            context,
            &def.language,
            &parameter.type_name,
            parameter.type_reference.as_ref(),
            parameter.mode,
        )?;
        if let Some(oid) = shell_oid {
            parameter.type_name = shells::identity(oid);
        } else {
            parameter.type_name = resolve_used_routine_type(
                catalog,
                &parameter.type_name,
                DeclarationSite::Signature,
                parameter.type_reference.as_ref(),
                MissingRoutineType::Parameter(written.as_deref()),
            )?;
        }
        parameter.type_reference = None;
        layout.visit(
            previous,
            parameter,
            def.is_procedure,
            || {
                captured::variadic_array(
                    catalog,
                    &parameter.type_name,
                    &uqa_core::memory::ProductionControl::uncontrolled(),
                )
            },
            &uqa_core::memory::ProductionControl::uncontrolled(),
        )?;
        if let Some(default) = &mut parameter.default {
            parameter.default_type = super::defaults::analyze_parameter_default(
                context,
                default,
                &parameter.type_name,
                shell_oid,
            )?;
        }
    }
    Ok(())
}

/// How a missing declared type is reported: `interpret_function_parameter_list` names an argument's type unquoted, `compute_return_type` quotes the result type, each as the statement wrote it.
#[derive(Clone, Copy)]
enum MissingRoutineType<'a> {
    Parameter(Option<&'a str>),
    Result(Option<&'a str>),
}

impl MissingRoutineType<'_> {
    /// The error for the missing type `type_name`, spelled as written when the statement's spelling is known.
    fn error(self, type_name: &str) -> SQLError {
        let (written, quoted) = match self {
            Self::Parameter(written) => (written, false),
            Self::Result(written) => (written, true),
        };
        let name = written.map_or_else(|| type_name.to_string(), str::to_string);
        SQLError::Routine {
            sqlstate: "42704".into(),
            message: if quoted {
                format!("type \"{name}\" does not exist")
            } else {
                format!("type {name} does not exist")
            },
        }
    }
}

pub fn resolve_alter_routine_identity_types(
    catalog: &dyn RoutineTypeCatalog,
    stmt: &AlterRoutineStmt,
) -> Result<Option<Vec<String>>, SQLError> {
    resolve_routine_identity_types(
        catalog,
        stmt.arg_types.as_deref(),
        &stmt.arg_type_references,
        "ALTER routine",
    )
}

pub fn resolve_routine_identity_types(
    catalog: &dyn RoutineTypeCatalog,
    types: Option<&[String]>,
    references: &[Option<RoutineColumnTypeReference>],
    context: &str,
) -> Result<Option<Vec<String>>, SQLError> {
    let Some(types) = types else {
        if !references.is_empty() {
            return Err(SQLError::Internal(format!(
                "{context} omitted its identity types but retained type references"
            )));
        }
        return Ok(None);
    };
    if !references.is_empty() && references.len() != types.len() {
        return Err(SQLError::Internal(format!(
            "{context} has {} identity types but {} type references",
            types.len(),
            references.len()
        )));
    }
    types
        .iter()
        .enumerate()
        .map(|(index, type_name)| {
            if references.get(index).and_then(Option::as_ref).is_none() {
                if let Some(oid) = catalog.shell_type_oid(type_name)? {
                    return Ok(shells::identity(oid));
                }
            }
            resolve_routine_type_name_with_reference(
                catalog,
                type_name,
                DeclarationSite::Signature,
                references.get(index).and_then(Option::as_ref),
            )
            .map(|resolved| canonical_routine_type_name(&resolved))
        })
        .collect::<Result<Vec<_>, _>>()
        .map(Some)
}

use crate::catalog::type_metadata::RoutinePseudoType;

#[derive(Clone, Copy)]
enum DeclarationSite {
    Signature,
    Variable,
}
impl DeclarationSite {
    fn accepts(self, ty: RoutinePseudoType) -> bool {
        match self {
            Self::Signature => true,
            Self::Variable => {
                ty == RoutinePseudoType::Record
                    || crate::catalog::type_metadata::routine_family(ty).is_some()
            }
        }
    }
}

/// A declared routine type: a pseudo-type by name, or a catalog type.
enum DeclaredRoutineType {
    Pseudo(String),
    Catalog(ColumnType),
}

impl DeclaredRoutineType {
    /// A user-defined type is recorded by identity, so the signature survives renames and does not depend on the search path.
    fn into_catalog_name(self) -> String {
        match self {
            Self::Pseudo(name) => name,
            Self::Catalog(ty) => ty.catalog_name(),
        }
    }
}

/// Resolve a declared argument or result type and require `USAGE` on it. Pseudo-types keep their default privileges.
fn resolve_used_routine_type(
    catalog: &dyn RoutineTypeCatalog,
    type_name: &str,
    site: DeclarationSite,
    structured_reference: Option<&RoutineColumnTypeReference>,
    missing: MissingRoutineType<'_>,
) -> Result<String, SQLError> {
    let declared = resolve_declared_routine_type(
        catalog,
        type_name,
        site,
        structured_reference,
        Some(missing),
    )?;
    if let DeclaredRoutineType::Catalog(ty) = &declared {
        catalog.require_type_usage(ty)?;
    }
    Ok(declared.into_catalog_name())
}

fn resolve_routine_type_name_with_reference(
    catalog: &dyn RoutineTypeCatalog,
    type_name: &str,
    site: DeclarationSite,
    structured_reference: Option<&RoutineColumnTypeReference>,
) -> Result<String, SQLError> {
    resolve_declared_routine_type(catalog, type_name, site, structured_reference, None)
        .map(DeclaredRoutineType::into_catalog_name)
}

fn resolve_declared_routine_type(
    catalog: &dyn RoutineTypeCatalog,
    type_name: &str,
    site: DeclarationSite,
    structured_reference: Option<&RoutineColumnTypeReference>,
    missing: Option<MissingRoutineType<'_>>,
) -> Result<DeclaredRoutineType, SQLError> {
    let mut base = type_name.trim();
    let mut array_dimensions = 0usize;
    while let Some(element) = base.strip_suffix("[]") {
        base = element.trim_end();
        array_dimensions += 1;
    }
    let resolved = if let Some(reference) = structured_reference {
        let table = reference.relation_reference();
        let columns = catalog
            .try_describe_table(&table)
            .map_err(|error| {
                SQLError::Internal(format!(
                    "resolve routine type reference `{type_name}`: {error}"
                ))
            })?
            .ok_or_else(|| SQLError::UnknownTable(table.clone()))?;
        columns
            .into_iter()
            .find(|definition| definition.name == reference.column)
            .map(|definition| definition.ty)
            .ok_or_else(|| SQLError::UnknownColumn(reference.type_reference()))?
    } else if crate::ast::UserTypeIdentity::parse(type_name).is_none()
        && crate::parse_regtype_name(type_name)?.is_some_and(|parsed| parsed.has_type_modifiers)
    {
        // Validate the whole declared type before recording its signature. A routine stores the type identity without a length, precision or scale.
        let ty = catalog
            .resolve_catalog_column_type_name(type_name)
            .map_err(|error| match missing {
                Some(missing) if error.sqlstate() == Some("42704") => missing.error(type_name),
                _ => error,
            })?;
        return Ok(DeclaredRoutineType::Catalog(ty.without_type_modifiers()));
    } else {
        let canonical = canonical_routine_type_name(base);
        let selected = catalog.resolve_catalog_column_type(base);
        if RoutinePseudoType::resolve(&canonical).is_some_and(|ty| site.accepts(ty))
            && selected.as_ref().is_none_or(|ty| {
                crate::catalog::type_metadata::pg_type_oid(ty)
                    == crate::catalog::type_metadata::routine_type_oid(&canonical)
            })
        {
            if array_dimensions != 0 {
                return Err(SQLError::Routine {
                    sqlstate: "42704".into(),
                    message: format!("type `{type_name}` does not exist"),
                });
            }
            return Ok(DeclaredRoutineType::Pseudo(canonical));
        }
        match (selected, missing) {
            (Some(ty), _) => ty,
            (None, Some(missing)) => return Err(missing.error(type_name)),
            (None, None) => catalog.resolve_catalog_column_type_name(base)?,
        }
    };
    let mut resolved = resolved;
    for _ in 0..array_dimensions {
        resolved = ColumnType::Array(Box::new(resolved));
    }
    Ok(DeclaredRoutineType::Catalog(resolved))
}

pub fn resolve_plpgsql_datum_types(
    catalog: &dyn RoutineTypeCatalog,
    function: &mut crate::plpgsql::PLpgSQLFunction,
) -> Result<(), SQLError> {
    for datum in &mut function.datums {
        let crate::plpgsql::PLpgSQLDatum::Var(variable) = datum else {
            continue;
        };
        let declared = variable
            .type_oid
            .filter(|_| variable.type_reference.is_none())
            .and_then(|oid| catalog.resolve_catalog_user_type_by_oid(oid));
        // A compiled type OID continues to identify a renamed user type.
        variable.type_name = match &declared {
            Some(ty) => ty.catalog_name(),
            None => resolve_routine_type_name_with_reference(
                catalog,
                &variable.type_name,
                DeclarationSite::Variable,
                variable.type_reference.as_ref(),
            )?,
        };
        variable.type_reference = None;
        if let crate::plpgsql::VariableCollation::Declared(name) = &variable.collation {
            let ty = declared.or_else(|| catalog.resolve_catalog_column_type(&variable.type_name));
            let oid = crate::catalog::collations::expression::select(
                name,
                None,
                ty.as_ref(),
                catalog.routine_collation_catalog(),
            )?;
            variable.collation = crate::plpgsql::VariableCollation::Bound(oid);
        }
    }
    Ok(())
}

pub(super) fn validate_routine_declaration(def: &CreateFunction) -> Result<(), SQLError> {
    validation::validate_inline(def)
}

pub(super) fn signature_dependencies(
    context: &super::compilation::RoutineCompilationContext<'_>,
    definition: &CreateFunction,
) -> Result<crate::catalog::regrole_dependencies::StoredRegroleConstants, SQLError> {
    let roles = crate::catalog::work::inline(validation::signature(
        context.types,
        context.regroles,
        definition,
        &uqa_core::memory::ProductionControl::uncontrolled(),
        &mut (),
    ))?;
    Ok(roles
        .into_uncontrolled()
        .expect("ordinary routine signature"))
}

/// Validate a restored declaration against the destination catalog in declaration order, retaining the parameter role inputs for its subsequent body checks.
pub async fn validate_stored_routine_signature_from<C>(
    catalog: &C,
    definition: &CreateFunction,
    control: &uqa_core::memory::ProductionControl<'_>,
    input: &mut uqa_core::image_io::AsyncImageInput<'_>,
) -> Result<
    uqa_core::memory::Produced<crate::catalog::regrole_dependencies::StoredRegroleConstants>,
    SQLError,
>
where
    C: RoutineTypeCatalog + crate::catalog::regrole_dependencies::StoredRegroleResolver + Sync,
{
    validation::signature(catalog, catalog, definition, control, input).await
}

pub(super) fn routine_definition_error(message: impl Into<String>) -> SQLError {
    SQLError::Routine {
        sqlstate: "42P13".into(),
        message: message.into(),
    }
}
