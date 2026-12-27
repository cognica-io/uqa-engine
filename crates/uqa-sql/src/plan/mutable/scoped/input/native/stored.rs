//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Apply the catalog's stored relation resolver to fields selected by the scoped traversal.

use super::{
    fields, CatalogWork, Hooks, MutableCommandPlan, MutableQueryPlan, MutableSourcePlan, Produced,
    ProductionControl, Resolver, Result, Scope, SourcePlan, State, Work,
};

impl Hooks for &Resolver<'_> {
    async fn source(
        self,
        input: &mut State<'_>,
        value: &mut MutableSourcePlan,
        scope: &Scope,
        control: &ProductionControl<'_>,
    ) -> Result<bool> {
        fields::source(
            value,
            control,
            &mut Fields {
                input,
                scope,
                resolve: self,
            },
        )
        .await?;
        Ok(!matches!(&**value, SourcePlan::Table { .. }))
    }
    async fn command(
        self,
        input: &mut State<'_>,
        value: &mut MutableCommandPlan,
        scope: &Scope,
        control: &ProductionControl<'_>,
    ) -> Result<bool> {
        fields::command(
            value,
            control,
            &mut Fields {
                input,
                scope,
                resolve: self,
            },
        )
        .await?;
        Ok(true)
    }
    async fn complete(
        self,
        _input: &mut State<'_>,
        value: &mut MutableQueryPlan,
        control: &ProductionControl<'_>,
    ) -> Result<()> {
        value.set_relations_bound_in_place(true, control)
    }
    async fn visible(
        self,
        input: &mut State<'_>,
        scope: &Scope,
        name: Produced<String>,
        control: &ProductionControl<'_>,
    ) -> Result<bool> {
        scope.contains(&name, control, &mut input.work).await
    }
}

struct Fields<'a, 'r> {
    input: &'a mut State<'r>,
    resolve: &'a Resolver<'a>,
    scope: &'a Scope,
}
impl<'r> fields::Input for Fields<'_, 'r> {
    type Work = Work<'r>;
    fn work(&mut self) -> &mut Self::Work {
        &mut self.input.work
    }
    async fn visible(&mut self, name: &str, control: &ProductionControl<'_>) -> Result<bool> {
        self.scope
            .contains(name, control, &mut self.input.work)
            .await
    }
    async fn resolve(
        &mut self,
        name: &str,
        descendants: bool,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<String>> {
        control.check()?;
        CatalogWork::checkpoint(&mut self.input.work).await?;
        control.check()?;
        let (name, temporary) = (self.resolve)(name, descendants, control)?;
        self.input.temporary |= temporary;
        Ok(name)
    }
}
