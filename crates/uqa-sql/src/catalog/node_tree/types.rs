//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Declared result identities shared by stored expression analysis and rendering.

use super::{invalid, list, Field, Node, SQLError};
use pg_query::protobuf::CoercionForm;

impl Field {
    pub(super) fn as_node(&self) -> Result<&Node, SQLError> {
        match self {
            Self::Node(node) => Ok(node),
            _ => Err(invalid("expected an expression node")),
        }
    }
}

/// The analyzed operand and physical attribute selected by a FIELDSELECT node.
pub(super) struct SelectedField<'a> {
    pub input: &'a Node,
    pub number: i16,
    pub result_type: u32,
    pub collation: u32,
    pub input_type: u32,
}

impl<'a> SelectedField<'a> {
    pub fn read(node: &'a Node) -> Result<Self, SQLError> {
        let number = i16::try_from(node.integer("fieldnum")?)
            .ok()
            .filter(|number| *number > 0)
            .ok_or_else(|| invalid("invalid composite field number"))?;
        let input = node.field("arg")?.as_node()?;
        let input_type = result_type(input)?;
        Ok(Self {
            input,
            number,
            result_type: result_type(node)?,
            collation: node.oid("resultcollid")?,
            input_type,
        })
    }

    pub fn anonymous_row(&self) -> bool {
        self.input.kind == "ROWEXPR"
            && i64::from(self.input_type)
                == crate::catalog::type_metadata::pg_type_oid(&crate::ColumnType::Record)
    }
}

pub(super) fn composite_type(
    ty: Option<&crate::ColumnType>,
) -> Option<&crate::ast::CompositeTypeReference> {
    match crate::type_resolution::base_type(ty?) {
        crate::ColumnType::Composite(reference) => Some(reference),
        _ => None,
    }
}

fn scalar_target(node: &Node) -> Result<Option<&Node>, SQLError> {
    use super::select::{target_entries, SubLinkType};
    let (kind, query) = SubLinkType::read(node)?;
    if !matches!(kind, SubLinkType::Scalar | SubLinkType::Array) {
        return Ok(None);
    }
    let mut targets = target_entries(query)?;
    let target = targets
        .next()
        .transpose()?
        .ok_or_else(|| invalid("missing scalar subquery target"))?;
    if targets.next().transpose()?.is_some() {
        return Err(invalid("expected one scalar subquery target"));
    }
    target.field("expr")?.as_node().map(Some)
}

pub(super) fn result_type(node: &Node) -> Result<u32, SQLError> {
    let field = match node.kind.as_str() {
        "SQLVALUEFUNCTION" => "type",
        "VAR" => "vartype",
        "PARAM" => "paramtype",
        "SUBLINK" => {
            let Some(target) = scalar_target(node)? else {
                return Ok(crate::catalog::operators::OperandType::Bool as u32);
            };
            let oid = result_type(target)?;
            if super::select::SubLinkType::read(node)?.0 == super::select::SubLinkType::Array {
                let control = uqa_core::memory::ProductionControl::uncontrolled();
                let ty = crate::expr::type_by_oid_with_control(oid, None, &control)?;
                if matches!(&*ty, crate::ColumnType::Array(_)) {
                    return Ok(oid);
                }
                return u32::try_from(crate::catalog::type_metadata::pg_type_array_oid(&ty))
                    .map_err(|_| invalid("invalid array subquery type"));
            }
            return Ok(oid);
        }
        "CONST" => "consttype",
        "COERCETODOMAINVALUE" | "CASETESTEXPR" => "typeId",
        "ROWEXPR" => "row_typeid",
        "FIELDSELECT" | "RELABELTYPE" | "COERCEVIAIO" | "COERCETODOMAIN" | "ARRAYCOERCEEXPR" => {
            "resulttype"
        }
        "SUBSCRIPTINGREF" => "refrestype",
        "FUNCEXPR" => "funcresulttype",
        "AGGREF" => "aggtype",
        "OPEXPR" | "NULLIFEXPR" => "opresulttype",
        "ARRAYEXPR" => "array_typeid",
        "BOOLEXPR" | "BOOLEANTEST" | "NULLTEST" | "DISTINCTEXPR" | "SCALARARRAYOPEXPR"
        | "ROWCOMPAREEXPR" => return Ok(16),
        "XMLEXPR" => "type",
        "CASEEXPR" => "casetype",
        "COALESCEEXPR" => "coalescetype",
        "MINMAXEXPR" => "minmaxtype",
        "COLLATEEXPR" | "NAMEDARGEXPR" => {
            let Field::Node(inner) = node.field("arg")? else {
                return Err(invalid("invalid collated expression"));
            };
            return result_type(inner);
        }
        _ => return Err(invalid("unknown expression result type")),
    };
    u32::try_from(node.integer(field)?)
        .ok()
        .filter(|oid| *oid != 0)
        .ok_or_else(|| invalid("invalid expression result identity"))
}

/// Type modifier of a stored expression, including the argument of a length coercion.
pub(super) fn result_modifier(node: &Node) -> Result<i64, SQLError> {
    match node.kind.as_str() {
        "SQLVALUEFUNCTION" => node.integer("typmod"),
        "VAR" => node.integer("vartypmod"),
        "CONST" => node.integer("consttypmod"),
        "PARAM" => node.integer("paramtypmod"),
        "CASETESTEXPR" | "COERCETODOMAINVALUE" => node.integer("typeMod"),
        "SUBSCRIPTINGREF" => node.integer("reftypmod"),
        "FIELDSELECT" | "RELABELTYPE" | "ARRAYCOERCEEXPR" | "COERCETODOMAIN" => {
            node.integer("resulttypmod")
        }
        "COLLATEEXPR" | "NAMEDARGEXPR" => result_modifier(node.field("arg")?.as_node()?),
        "SUBLINK" => scalar_target(node)?.map_or(Ok(-1), result_modifier),
        "NULLIFEXPR" => list(node, "args")?
            .first()
            .ok_or_else(|| invalid("missing NULLIF argument"))?
            .as_node()
            .and_then(result_modifier),
        "FUNCEXPR" => {
            if !matches!(
                node.native_enum::<CoercionForm>("funcformat")?,
                CoercionForm::CoerceExplicitCast | CoercionForm::CoerceImplicitCast
            ) {
                return Ok(-1);
            }
            let args = list(node, "args")?;
            let [_, Field::Node(modifier), ..] = args else {
                return Ok(-1);
            };
            if args.len() > 3
                || modifier.kind != "CONST"
                || modifier.integer("consttype")?
                    != i64::from(crate::catalog::operators::OperandType::Int4 as u32)
                || modifier.boolean("constisnull")?
            {
                return Ok(-1);
            }
            let Field::Datum { bytes, .. } = modifier.field("constvalue")? else {
                return Err(invalid("cast modifier has no Datum"));
            };
            Ok(i64::from(i32::from_le_bytes(super::values::prefix(bytes)?)))
        }
        "MINMAXEXPR" | "COALESCEEXPR" => common_modifier(
            result_type(node)?,
            list(node, "args")?.iter().map(Field::as_node),
        ),
        "ARRAYEXPR" => {
            let ty = node.integer(if node.boolean("multidims")? {
                "array_typeid"
            } else {
                "element_typeid"
            })?;
            common_modifier(
                u32::try_from(ty).map_err(|_| invalid("invalid array element OID"))?,
                list(node, "elements")?.iter().map(Field::as_node),
            )
        }
        "CASEEXPR" => {
            if node.field("defresult")? == &Field::Null {
                return Ok(-1);
            }
            let results = list(node, "args")?
                .iter()
                .map(|arm| arm.as_node()?.field("result")?.as_node());
            common_modifier(
                result_type(node)?,
                std::iter::once(node.field("defresult")?.as_node()).chain(results),
            )
        }
        _ => Ok(-1),
    }
}

fn common_modifier<'a>(
    oid: u32,
    values: impl Iterator<Item = Result<&'a Node, SQLError>>,
) -> Result<i64, SQLError> {
    let mut common = None;
    for value in values {
        let value = value?;
        let modifier = result_modifier(value)?;
        if modifier < 0
            || result_type(value)? != oid
            || common.is_some_and(|prior| prior != modifier)
        {
            return Ok(-1);
        }
        common = Some(modifier);
    }
    Ok(common.unwrap_or(-1))
}

pub(super) fn implicit_argument(node: &Node) -> Result<Option<&Field>, SQLError> {
    let format = match node.kind.as_str() {
        "FUNCEXPR" => "funcformat",
        "RELABELTYPE" => "relabelformat",
        "COERCEVIAIO" | "ARRAYCOERCEEXPR" => "coerceformat",
        "COERCETODOMAIN" => "coercionformat",
        _ => return Ok(None),
    };
    if node.native_enum::<CoercionForm>(format)? != CoercionForm::CoerceImplicitCast {
        return Ok(None);
    }
    if node.kind == "FUNCEXPR" {
        list(node, "args")?
            .first()
            .map(Some)
            .ok_or_else(|| invalid("cast function has no argument"))
    } else {
        node.field("arg").map(Some)
    }
}

pub(super) fn sql_value(node: &Node) -> Result<crate::ast::SQLValueExpression, SQLError> {
    let corrupt = || invalid("invalid SQL value function");
    let code = u8::try_from(node.integer("op")?).map_err(|_| corrupt())?;
    let modifier = i32::try_from(node.integer("typmod")?).map_err(|_| corrupt())?;
    let value = crate::ast::SQLValueExpression::from_catalog(code, modifier).ok_or_else(corrupt)?;
    if node.integer("type")? != crate::catalog::type_metadata::pg_type_oid(&value.ty()) {
        return Err(corrupt());
    }
    Ok(value)
}
