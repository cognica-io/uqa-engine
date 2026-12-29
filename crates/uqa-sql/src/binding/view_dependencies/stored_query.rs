//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Physical view catalogs store lowered query JSON. Project just function resolution fields while consuming the original grammar. Literal values, evaluated rows and unrelated declarations never become call sites.

use super::StoredFunctionSite;
use crate::SQLError;
use uqa_core::{
    json::{decode_json_string_with_work, JSONReadError, JSONReadWork, JSONReader, JSONToken},
    memory::{BudgetedVec, Produced, ProductionControl},
};

mod fields;
mod restore;
pub(crate) use restore::read_stored_query;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    ExpressionPlan,
    Query,
    Relational,
    Block,
    SetOperation,
    Values,
    SourceValues,
    Cast,
    CTE,
    Cycle,
    Source,
    Join,
    Subquery,
    FunctionGroup,
    Scalar,
    Binary,
    IsNull,
    Collated,
    InSubquery,
    QuantifiedSubquery,
    Between,
    InList,
    Case,
    CompositeRow,
    Projection,
    Order,
    ScalarOrder,
    GroupMember,
    WindowDefinition,
    Window,
    Frame,
    FrameBound,
    Call(StoredFunctionSite),
    Binding,
    Selected,
    Builtin,
    Name,
    List(&'static Self),
    Ignored,
}

impl Role {
    fn field(self, key: &str) -> Self {
        use Role::{
            Between, Binary, Binding, Block, Builtin, Call, Case, Collated, CompositeRow, Cycle,
            Frame, FrameBound, FunctionGroup, GroupMember, Ignored, InList, InSubquery, IsNull,
            Join, List, Name, Order, Projection, QuantifiedSubquery, Query, Relational, Scalar,
            ScalarOrder, Selected, SetOperation, Source, Subquery, Values, Window,
            WindowDefinition, CTE,
        };
        match (self, key) {
            (Self::ExpressionPlan, "scalar") => Scalar,
            (Self::ExpressionPlan, "subqueries") => List(&Query),
            (Query, "root") => Relational,
            (Query, "ctes") => List(&CTE),
            (CTE, "query") => Query,
            (CTE, "cycle") => Cycle,
            (SetOperation, key) if restore::Side::parse(key).is_some() => Query,
            (Subquery, "body") => Query,
            (Relational, "QueryBlock") => Block,
            (Relational, "SetOp") => SetOperation,
            (Relational, "Values") => Values,
            (Source, "Values") => Self::SourceValues,
            (Block, "from") => Source,
            (Join, key) if restore::Side::parse(key).is_some() => Source,
            (Block, "projections") => List(&Projection),
            (Block | SetOperation, "order_by") => List(&Order),
            (Call(_) | Window, "order_by") => List(&ScalarOrder),
            (Block, "group_by" | "distinct_on")
            | (Window, "partition_by")
            | (Call(_) | GroupMember, "args")
            | (InList, "list")
            | (CompositeRow, "items") => List(&Scalar),
            (Block, "grouping_sets") | (Values | Self::SourceValues, "rows") | (Case, "when") => {
                List(&List(&Scalar))
            }
            (Block, "where" | "having" | "limit" | "offset")
            | (SetOperation, "limit" | "offset")
            | (Cycle, "mark_value" | "mark_default")
            | (Join, "on")
            | (
                Projection
                | Order
                | ScalarOrder
                | IsNull
                | Collated
                | InSubquery
                | QuantifiedSubquery
                | InList
                | Self::Cast,
                "expr",
            )
            | (Between, "expr" | "low" | "high")
            | (Binary, "lhs" | "rhs")
            | (Case, "base" | "else_branch")
            | (Call(_), "filter")
            | (FrameBound, "Preceding" | "Following") => Scalar,
            (Block, "windows") => List(&WindowDefinition),
            (Block | SetOperation | Values, "subqueries") => List(&Query),
            (Source, "Join") => Join,
            (Source, "Subquery") => Subquery,
            (Source, "Function") => Call(StoredFunctionSite::From),
            (Source, "FunctionGroup") => FunctionGroup,
            (FunctionGroup, "functions") => List(&GroupMember),
            (Scalar, "Func") => Call(StoredFunctionSite::Expression),
            (Scalar, "WindowCall") => Call(StoredFunctionSite::Window),
            (Scalar, "Array" | "Row" | "And" | "Or") => List(&Scalar),
            (Scalar, "UnaryMinus" | "Not") => Scalar,
            (Scalar, "IsNull") => IsNull,
            (Scalar, "Collated") => Collated,
            (Scalar, "InSubquery") => InSubquery,
            (Scalar, "QuantifiedSubquery") => QuantifiedSubquery,
            (Scalar, "Cast") => Self::Cast,
            (Scalar, "Binary") => Binary,
            (Scalar, "Between") => Between,
            (Scalar, "InList") => InList,
            (Scalar, "Case") => Case,
            (Scalar, "CompositeRow") => CompositeRow,
            (Call(_) | GroupMember, "name") => Name,
            (Call(_) | GroupMember, "binding") => Binding,
            (Call(_) | WindowDefinition, "spec") => Window,
            (Window, "frame") => Frame,
            (Frame, "start" | "end") => FrameBound,
            (
                Binding,
                "object_id" | "dispatch" | "resolution_error" | "composite_field" | "assignment",
            ) => Selected,
            (Binding, "builtin") => Builtin,
            _ => Ignored,
        }
    }
}

/// Named keys and positional fields select the same role in both readers.
struct Container {
    role: Role,
    field: Role,
    next: Option<usize>,
    side: Option<restore::Side>,
}

impl Container {
    fn new(role: Role, array: bool) -> Self {
        Self {
            role,
            field: Role::Ignored,
            next: array.then_some(0),
            side: None,
        }
    }

    fn select(&mut self, key: &str) {
        self.field = self.role.field(key);
        if matches!(self.role, Role::Join | Role::SetOperation) {
            self.side = restore::Side::parse(key);
        }
    }

    fn value(&mut self) -> Role {
        if let Some(index) = &mut self.next {
            let position = *index;
            *index += 1;
            if let Role::List(element) = self.role {
                return *element;
            }
            let Some(name) = self.role.fields().get(position) else {
                return Role::Ignored;
            };
            self.select(name);
        }
        self.field
    }
}

struct Frame {
    input: Container,
    name: Option<Produced<String>>,
    selected: bool,
}

impl Frame {
    fn new(role: Role, array: bool) -> Self {
        Self {
            input: Container::new(role, array),
            name: None,
            selected: false,
        }
    }
}

fn json_error(error: JSONReadError) -> SQLError {
    match error {
        JSONReadError::Memory(error) => error.into(),
        JSONReadError::Cancelled(error) => error.into(),
        _ => SQLError::Internal("invalid stored query representation".into()),
    }
}

/// Observe runtime function lookups in the existing durable lowered-query representation. The physical reader and SQL scratch share the caller's byte/poll and allocation controls. Object field order is immaterial. No query, application callback or SQL literal is evaluated.
pub async fn visit_stored_query_json_runtime_calls<W: JSONReadWork<Error = JSONReadError>>(
    bytes: &[u8],
    control: &ProductionControl<'_>,
    work: &mut W,
    visit: &mut (impl FnMut(&str, StoredFunctionSite) -> Result<(), SQLError> + Send),
) -> Result<(), SQLError> {
    visit_json_runtime_calls(bytes, Role::Query, control, work, visit).await
}

pub(crate) async fn visit_expression_plan_json_runtime_calls<
    W: JSONReadWork<Error = JSONReadError>,
>(
    bytes: &[u8],
    control: &ProductionControl<'_>,
    work: &mut W,
    visit: &mut (impl FnMut(&str, StoredFunctionSite) -> Result<(), SQLError> + Send),
) -> Result<(), SQLError> {
    visit_json_runtime_calls(bytes, Role::ExpressionPlan, control, work, visit).await
}

async fn visit_json_runtime_calls<W: JSONReadWork<Error = JSONReadError>>(
    bytes: &[u8],
    root: Role,
    control: &ProductionControl<'_>,
    work: &mut W,
    visit: &mut (impl FnMut(&str, StoredFunctionSite) -> Result<(), SQLError> + Send),
) -> Result<(), SQLError> {
    let mut input = JSONReader::from_slice_with_control(bytes, control);
    let mut frames = BudgetedVec::<Frame>::new(control.budget().expect("admitted stored query"));
    let mut ignored = 0usize;
    while let Some(event) = input.next_event_with_work(work).await.map_err(json_error)? {
        work.checkpoint().await.map_err(json_error)?;
        if ignored != 0 {
            match event.token {
                JSONToken::StartArray | JSONToken::StartObject => ignored += 1,
                JSONToken::EndArray | JSONToken::EndObject => ignored -= 1,
                _ => (),
            }
            continue;
        }
        match event.token {
            JSONToken::Key(key) => {
                let frame = frames.last_mut().expect("JSON object");
                let key = decode_json_string_with_work(key, control, work)
                    .await
                    .map_err(json_error)?;
                frame.input.select(&key);
            }
            JSONToken::EndArray | JSONToken::EndObject => {
                let frame = frames.pop().expect("JSON container");
                if frame.input.role == Role::Binding && frame.selected {
                    frames.last_mut().expect("call owning binding").selected = true;
                }
                let site = match frame.input.role {
                    Role::Call(site) => Some(site),
                    Role::GroupMember => Some(StoredFunctionSite::From),
                    _ => None,
                };
                if let Some(site) = site {
                    if !frame.selected {
                        let name = frame
                            .name
                            .ok_or_else(|| json_error(JSONReadError::InvalidJSON))?;
                        visit(&name, site)?;
                    }
                }
            }
            token => {
                let mut parent = frames.last_mut();
                let field = parent
                    .as_deref_mut()
                    .map_or(root, |frame| frame.input.value());
                if let Some(frame) = parent {
                    if field == Role::Selected && !matches!(token, JSONToken::Null)
                        || field == Role::Builtin && matches!(token, JSONToken::Bool(true))
                    {
                        frame.selected = true;
                    }
                    if field == Role::Name {
                        if let JSONToken::String(name) = token {
                            frame.name = Some(
                                decode_json_string_with_work(name, control, work)
                                    .await
                                    .map_err(json_error)?,
                            );
                        }
                    }
                }
                if matches!(token, JSONToken::StartArray | JSONToken::StartObject) {
                    match field {
                        Role::Ignored | Role::Selected => ignored = 1,
                        _ => frames
                            .push(Frame::new(field, matches!(token, JSONToken::StartArray)))?,
                    }
                }
            }
        }
    }
    Ok(())
}
