//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{Copying, Result, SyntaxCopy};

syntax_struct!(crate::catalog::statistics::StatisticsObject {
    oid,
    owner,
    table_oid,
    temporary,
    target,
    keys,
    samples
});
syntax_struct!(crate::catalog::statistics::StatisticsSamples { local, inherited });
syntax_struct!(crate::catalog::statistics::StatisticsSample {
    ndistinct,
    dependencies,
    mcv,
    expressions
});
syntax_struct!(crate::catalog::statistics::StatisticsKeys {
    columns,
    expressions,
    kinds
});
syntax_enum!(crate::ast::StatisticsKind {
    NDistinct,
    Dependencies,
    MCV
});
syntax_enum!(observe crate::ast::StatisticsSelection {
    Kinds(value0), Unrecognized(value0)
});
syntax_enum!(observe crate::ast::AlterStatisticsAction {
    SetTarget(value0), RenameTo(value0), SetSchema(value0), OwnerTo(value0)
});
syntax_enum!(observe crate::ast::StatisticsStmt {
    Create { name, table, keys, kinds, if_not_exists },
    Alter { name, action, if_exists }, Drop { names, if_exists, cascade }
});
