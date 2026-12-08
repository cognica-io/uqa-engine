//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{Copying, Result, SyntaxCopy};

syntax_struct!(observe crate::ast::CompositeAttributeAddition {
    attribute,
    declaration
});

syntax_struct!(observe crate::ast::CompositeAttributeDefinition {
    name,
    ty,
    collation,
    setof
});

syntax_struct!(observe crate::ast::CompositeAttributeRemoval {
    name,
    if_exists,
    cascade
});

native_struct!(crate::ast::CompositeRowBinding {
    ty,
    attributes,
    layout,
    argument_types
});

syntax_struct!(crate::ast::CompositeRowLayout { width, implicit });

syntax_struct!(observe crate::ast::CreateCompositeType { name, attributes });
