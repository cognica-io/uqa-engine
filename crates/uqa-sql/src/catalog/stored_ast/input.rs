//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Independently typed callbacks let native input suspend with the retained catalog owner while ordinary callers keep their original closures.

use super::{Expr, FromClause, SQLError, StoredASTVisitor, Work};
use crate::ast::{FunctionBinding, MergeStmt, Projection};
use std::future::{ready, Future};
use uqa_core::memory::ProductionControl;

pub(crate) trait Actions<W> {
    fn expanded_fields(
        &mut self,
        _item: &mut Expr,
        _row: bool,
    ) -> Result<Option<super::StoredFields>, SQLError> {
        Ok(None)
    }
    fn source(&mut self, _source: &mut FromClause) -> Result<(), SQLError> {
        Ok(())
    }
    fn merge(&mut self, _merge: &mut MergeStmt) -> Result<(), SQLError> {
        Ok(())
    }
    fn projection(&mut self, _projection: &mut Projection) -> Result<(), SQLError> {
        Ok(())
    }
    fn ty(&mut self, _ty: &mut String) {}
    fn relation(&mut self, _name: &mut String) -> Result<(), SQLError> {
        Ok(())
    }

    fn expression(
        &mut self,
        _value: &mut Expr,
        _control: &ProductionControl<'_>,
        _work: &mut W,
    ) -> impl Future<Output = Result<(), SQLError>> + Send {
        ready(Ok(()))
    }
    fn routine(
        &mut self,
        _name: &mut String,
        _binding: Option<&mut Option<FunctionBinding>>,
        _control: &ProductionControl<'_>,
        _work: &mut W,
    ) -> impl Future<Output = Result<(), SQLError>> + Send {
        ready(Ok(()))
    }
}

type SyncCallback<'a, 'f, T> = Option<&'a mut (dyn FnMut(&mut T) -> Result<(), SQLError> + 'f)>;
type SyncTyCallback<'a, 'f> = Option<&'a mut (dyn FnMut(&mut String) + 'f)>;
type SyncRoutineCallback<'a, 'f> = Option<
    &'a mut (dyn FnMut(&mut String, Option<&mut Option<FunctionBinding>>) -> Result<(), SQLError>
                 + 'f),
>;
type SendSyncCallback<'a, T> = Option<&'a mut (dyn FnMut(&mut T) -> Result<(), SQLError> + Send)>;

#[derive(Default)]
pub(crate) struct SyncActions<'a, 'f> {
    pub(crate) source: SyncCallback<'a, 'f, FromClause>,
    pub(crate) merge: SyncCallback<'a, 'f, MergeStmt>,
    pub(crate) projection: SyncCallback<'a, 'f, Projection>,
    pub(crate) ty: SyncTyCallback<'a, 'f>,
    pub(crate) relation: SyncCallback<'a, 'f, String>,
    pub(crate) expression: SyncCallback<'a, 'f, Expr>,
    pub(crate) routine: SyncRoutineCallback<'a, 'f>,
}

impl<W> Actions<W> for SyncActions<'_, '_> {
    fn source(&mut self, source: &mut FromClause) -> Result<(), SQLError> {
        self.source.as_mut().map_or(Ok(()), |visit| visit(source))
    }
    fn merge(&mut self, merge: &mut MergeStmt) -> Result<(), SQLError> {
        self.merge.as_mut().map_or(Ok(()), |visit| visit(merge))
    }
    fn projection(&mut self, projection: &mut Projection) -> Result<(), SQLError> {
        self.projection
            .as_mut()
            .map_or(Ok(()), |visit| visit(projection))
    }
    fn ty(&mut self, ty: &mut String) {
        if let Some(visit) = self.ty.as_mut() {
            visit(ty);
        }
    }
    fn relation(&mut self, name: &mut String) -> Result<(), SQLError> {
        self.relation.as_mut().map_or(Ok(()), |visit| visit(name))
    }
    fn expression(
        &mut self,
        value: &mut Expr,
        _control: &ProductionControl<'_>,
        _work: &mut W,
    ) -> impl Future<Output = Result<(), SQLError>> + Send {
        ready(
            self.expression
                .as_mut()
                .map_or(Ok(()), |visit| visit(value)),
        )
    }
    fn routine(
        &mut self,
        name: &mut String,
        binding: Option<&mut Option<FunctionBinding>>,
        _control: &ProductionControl<'_>,
        _work: &mut W,
    ) -> impl Future<Output = Result<(), SQLError>> + Send {
        ready(
            self.routine
                .as_mut()
                .map_or(Ok(()), |visit| visit(name, binding)),
        )
    }
}

#[derive(Default)]
pub(crate) struct SendSyncActions<'a> {
    pub(crate) source: SendSyncCallback<'a, FromClause>,
    pub(crate) merge: SendSyncCallback<'a, MergeStmt>,
    pub(crate) relation: SendSyncCallback<'a, String>,
    pub(crate) expression: SendSyncCallback<'a, Expr>,
}

impl<W> Actions<W> for SendSyncActions<'_> {
    fn source(&mut self, source: &mut FromClause) -> Result<(), SQLError> {
        self.source.as_mut().map_or(Ok(()), |visit| visit(source))
    }
    fn merge(&mut self, merge: &mut MergeStmt) -> Result<(), SQLError> {
        self.merge.as_mut().map_or(Ok(()), |visit| visit(merge))
    }
    fn relation(&mut self, name: &mut String) -> Result<(), SQLError> {
        self.relation.as_mut().map_or(Ok(()), |visit| visit(name))
    }
    fn expression(
        &mut self,
        value: &mut Expr,
        _control: &ProductionControl<'_>,
        _work: &mut W,
    ) -> impl Future<Output = Result<(), SQLError>> + Send {
        ready(
            self.expression
                .as_mut()
                .map_or(Ok(()), |visit| visit(value)),
        )
    }
}

impl<W, R, F> Actions<W> for StoredASTVisitor<'_, R, F>
where
    R: FnMut(&mut String) -> Result<(), SQLError>,
    F: FnMut(&mut String, Option<&mut Option<FunctionBinding>>) -> Result<(), SQLError>,
{
    fn source(&mut self, source: &mut FromClause) -> Result<(), SQLError> {
        self.source.as_mut().map_or(Ok(()), |visit| visit(source))
    }
    fn merge(&mut self, merge: &mut MergeStmt) -> Result<(), SQLError> {
        self.merge.as_mut().map_or(Ok(()), |visit| visit(merge))
    }
    fn projection(&mut self, projection: &mut Projection) -> Result<(), SQLError> {
        self.projection
            .as_mut()
            .map_or(Ok(()), |visit| visit(projection))
    }
    fn ty(&mut self, ty: &mut String) {
        if let Some(visit) = self.ty.as_mut() {
            visit(ty);
        }
    }
    fn relation(&mut self, name: &mut String) -> Result<(), SQLError> {
        (self.relation)(name)
    }
    fn expression(
        &mut self,
        value: &mut Expr,
        _control: &ProductionControl<'_>,
        _work: &mut W,
    ) -> impl Future<Output = Result<(), SQLError>> + Send {
        ready(
            self.expression
                .as_mut()
                .map_or(Ok(()), |visit| visit(value)),
        )
    }
    fn routine(
        &mut self,
        name: &mut String,
        binding: Option<&mut Option<FunctionBinding>>,
        _control: &ProductionControl<'_>,
        _work: &mut W,
    ) -> impl Future<Output = Result<(), SQLError>> + Send {
        ready((self.routine)(name, binding))
    }
}

pub(super) struct Reader<'a, 'c, A, W> {
    pub(super) actions: &'a mut A,
    pub(super) control: &'a ProductionControl<'c>,
    pub(super) work: &'a mut W,
}

impl<'a, 'c, A, W: Work + Send> Reader<'a, 'c, A, W> {
    pub(super) fn new(
        actions: &'a mut A,
        control: &'a ProductionControl<'c>,
        work: &'a mut W,
    ) -> Self {
        Self {
            actions,
            control,
            work,
        }
    }
    pub(super) async fn checkpoint(&mut self) -> Result<(), SQLError> {
        crate::catalog::work::ReferenceWork {
            control: self.control,
            work: self.work,
        }
        .checkpoint()
        .await
    }
}
