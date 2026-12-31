//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{CatalogRetentionError, Node, Result, Walker};
use crate::ast::{Expr, FrameBound, OrderBy, WindowFrame, WindowReference, WindowSpec};

impl<'a> Walker<'a> {
    #[expect(
        clippy::too_many_lines,
        reason = "one dispatch accounts for every retained expression field"
    )]
    pub(super) fn expr(&mut self, expr: &'a Expr) -> Result<()> {
        match expr {
            Expr::Star
            | Expr::Default
            | Expr::InternalColumn(_)
            | Expr::Position(_)
            | Expr::Param(_) => {}
            Expr::QualifiedStar(name) | Expr::Column(name) => self.text(name)?,
            Expr::QualifiedColumn { qualifier, column } => {
                self.text(qualifier)?;
                self.text(column)?;
            }
            Expr::Literal(value) => self.value(value)?,
            Expr::RetainedLiteral(literal) => {
                // The shared constant source already retains its bounded payload owner.
                self.charge(size_of::<crate::ast::RetainedInputLiteral>())?;
                if let Some(ty) = &literal.0.ty {
                    self.node(Node::Type(ty))?;
                }
                if let Some(declaration) = &literal.0.declaration {
                    self.text(declaration)?;
                }
            }
            Expr::TypedLiteral {
                value,
                ty,
                composite_source,
                ..
            } => {
                self.value(value)?;
                self.text(ty)?;
                if let Some(source) = composite_source {
                    self.charge(size_of::<crate::expr::composites::CompositeConstantSource>())?;
                    self.value(&source.value)?;
                    self.buffer::<crate::expr::composites::CompositeTypeDescriptor>(
                        source.descriptors.capacity(),
                    )?;
                    for descriptor in &source.descriptors {
                        self.buffer::<crate::expr::composites::DroppedCompositeAttribute>(
                            descriptor.dropped.capacity(),
                        )?;
                        self.buffer::<crate::expr::composites::CompositeAttribute>(
                            descriptor.attributes.capacity(),
                        )?;
                        for attribute in &descriptor.attributes {
                            self.text(&attribute.name)?;
                            self.node(Node::Type(&attribute.ty))?;
                        }
                    }
                }
            }
            Expr::Func {
                order_syntax: _,
                name,
                binding,
                args,
                distinct: _,
                order_by,
                filter,
            } => {
                self.charge(name.len())?;
                if let Some(binding) = binding {
                    self.node(Node::Binding(binding))?;
                }
                self.children(args, Node::Expr)?;
                self.orders(order_by)?;
                self.optional_boxed_expr(filter.as_deref())?;
            }
            Expr::CompositeRow { items, binding } => {
                self.text(&binding.ty)?;
                self.buffer::<i16>(binding.attributes.capacity())?;
                if let Some(types) = &binding.argument_types {
                    self.children(types, Node::Type)?;
                }
                self.children(items, Node::Expr)?;
            }
            Expr::Array(items) | Expr::Row(items) | Expr::And(items) | Expr::Or(items) => {
                self.children(items, Node::Expr)?;
            }
            Expr::Binary { op: _, lhs, rhs } => {
                self.boxed(lhs.as_ref(), Node::Expr)?;
                self.boxed(rhs.as_ref(), Node::Expr)?;
            }
            Expr::UnaryMinus(expr) | Expr::Not(expr) | Expr::IsNull { expr, negated: _ } => {
                self.boxed(expr.as_ref(), Node::Expr)?;
            }
            Expr::Between { expr, low, high } => {
                self.boxed(expr.as_ref(), Node::Expr)?;
                self.boxed(low.as_ref(), Node::Expr)?;
                self.boxed(high.as_ref(), Node::Expr)?;
            }
            Expr::InList {
                expr,
                list,
                negated: _,
            } => {
                self.boxed(expr.as_ref(), Node::Expr)?;
                self.children(list, Node::Expr)?;
            }
            Expr::WindowCall {
                name,
                args,
                spec,
                filter,
                modifiers: _,
            } => {
                self.charge(name.len())?;
                self.children(args, Node::Expr)?;
                self.optional_boxed_expr(filter.as_deref())?;
                self.charge(size_of::<WindowSpec>())?;
                self.window(spec)?;
            }
            Expr::Case {
                base,
                when,
                else_branch,
            } => {
                self.optional_boxed_expr(base.as_deref())?;
                self.buffer::<(Expr, Expr)>(when.capacity())?;
                for (condition, value) in when {
                    self.node(Node::Expr(condition))?;
                    self.node(Node::Expr(value))?;
                }
                self.optional_boxed_expr(else_branch.as_deref())?;
            }
            Expr::Cast { expr, ty, .. } => {
                self.boxed(expr.as_ref(), Node::Expr)?;
                self.text(ty)?;
            }
            // These shapes cannot be published by defaults::validate_default_expression, constraints::validate_check_expression or generated::prepare_generated_columns.
            Expr::ScalarSubquery(_)
            | Expr::ArraySubquery(_)
            | Expr::QuantifiedSubquery { .. }
            | Expr::Exists {
                body: _,
                negated: _,
            }
            | Expr::InSubquery {
                expr: _,
                body: _,
                negated: _,
            } => {
                return Err(CatalogRetentionError::UnexpectedSubquery);
            }
        }
        Ok(())
    }

    fn orders(&mut self, orders: &'a Vec<OrderBy>) -> Result<()> {
        self.buffer::<OrderBy>(orders.capacity())?;
        for OrderBy {
            expr,
            descending: _,
            nulls: _,
        } in orders
        {
            self.node(Node::Expr(expr))?;
        }
        Ok(())
    }

    fn window(&mut self, window: &'a WindowSpec) -> Result<()> {
        let WindowSpec {
            definition: _,
            raw_definition: _,
            reference,
            partition_by,
            order_by,
            frame,
        } = window;
        if let Some(WindowReference { name, kind: _ }) = reference {
            self.text(name)?;
        }
        self.children(partition_by, Node::Expr)?;
        self.orders(order_by)?;
        if let Some(WindowFrame {
            mode: _,
            start,
            end,
            between: _,
            exclusion: _,
        }) = frame
        {
            for bound in [start, end] {
                match bound {
                    FrameBound::UnboundedPreceding
                    | FrameBound::UnboundedFollowing
                    | FrameBound::CurrentRow => {}
                    FrameBound::Preceding(expr) | FrameBound::Following(expr) => {
                        self.boxed(expr.as_ref(), Node::Expr)?;
                    }
                }
            }
        }
        Ok(())
    }
}
