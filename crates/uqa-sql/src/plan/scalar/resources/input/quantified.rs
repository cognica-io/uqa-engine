//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{boxed_from, map_from, Lowering, Work};
use crate::ir::BoundSubqueryTest;
use uqa_core::memory::{Produced, ProductionControl};

impl Lowering<'_> {
    pub(in crate::plan::scalar) async fn quantified_test_from<W: Work>(
        &mut self,
        test: &BoundSubqueryTest,
        work: &mut W,
    ) -> Result<Box<BoundSubqueryTest>, W::Error> {
        Ok(boxed_from!(
            self,
            work,
            BoundSubqueryTest,
            match test {
                BoundSubqueryTest::Comparison {
                    strategy,
                    operators,
                } => BoundSubqueryTest::Comparison {
                    strategy: *strategy,
                    operators: map_from!(self, operators.iter(), work, |id| *id),
                },
                BoundSubqueryTest::Function { operator, binding } => BoundSubqueryTest::Function {
                    operator: *operator,
                    binding: self.binding_from(binding, None, work).await?,
                },
            }
        ))
    }
}

impl BoundSubqueryTest {
    pub(crate) async fn copy_boxed_with_work<W: Work>(
        &self,
        control: &ProductionControl<'_>,
        work: &mut W,
    ) -> Result<Produced<Box<Self>>, W::Error> {
        let mut copying = Lowering {
            control: control
                .budget()
                .map(|_| super::super::Control::from_production(*control)),
            owned_children: None,
        };
        let value = copying.quantified_test_from(self, work).await?;
        Ok(control.finish(value, copying.control.map(|owner| owner.memory))?)
    }
}
