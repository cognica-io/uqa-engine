//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{Copying, Result, SyntaxCopy};

syntax_struct!(observe crate::ast::EventTriggerFilter { variable, values });
syntax_enum!(observe crate::ast::EventTriggerStmt {
    Create { name, event, filters, function },
    SetEnabled { name, mode },
    Rename { name, new_name },
    Owner { name, owner },
    Drop { names, if_exists, cascade }
});

syntax_struct!(observe crate::ast::CreateRule {
    name,
    table,
    event,
    instead,
    condition,
    actions,
    or_replace
});

syntax_struct!(observe crate::ast::CreateTrigger {
    name,
    table,
    function,
    arguments,
    constraint,
    referenced_table,
    deferrability,
    row,
    timing,
    events,
    update_columns,
    transition_relations,
    when,
    or_replace
});

syntax_struct!(observe crate::ast::DropRule {
    name,
    table,
    if_exists,
    cascade
});

syntax_struct!(observe crate::ast::DropTrigger {
    name,
    table,
    if_exists,
    cascade
});

syntax_enum!(observe crate::ast::EventEnableMode {
    Origin,
    Disabled,
    Replica,
    Always
});

syntax_enum!(observe crate::ast::RowCommand {
    Select,
    Insert,
    Update,
    Delete
});

syntax_enum!(observe crate::ast::TriggerDeferrability {
    NotDeferrable,
    InitiallyImmediate,
    InitiallyDeferred
});

syntax_enum!(observe crate::ast::TriggerEvent {
    Insert,
    Update,
    Delete,
    Truncate
});

syntax_enum!(observe crate::ast::TriggerTiming {
    Before,
    After,
    InsteadOf
});

syntax_struct!(observe crate::ast::TriggerTransitionRelation {
    name,
    is_new,
    is_table
});
