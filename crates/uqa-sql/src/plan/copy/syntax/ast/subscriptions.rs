//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{Copying, Result, SyntaxCopy};

syntax_enum!(observe crate::ast::SubscriptionStream {
Off,
On,
Parallel
});

syntax_enum!(observe crate::ast::SubscriptionSlot {
None,
Named(value0)
});

syntax_struct!(observe crate::ast::SubscriptionOptions {
slot,
binary,
streaming,
two_phase,
disable_on_error,
password_required,
run_as_owner,
failover,
synchronous_commit,
origin
});

syntax_enum!(observe crate::ast::SubscriptionAction {
Create { connection, publications, connect, enabled, create_slot, copy_data, options },
InvalidOptions {refresh,error},
Options(value0),
Connection(value0),
Publications { action, publications, refresh, copy_data },
Refresh { copy_data },
Enabled(value0),
Skip(value0),
Rename(value0),
Owner(value0),
Drop { if_exists, cascade }
});

syntax_struct!(observe crate::ast::SubscriptionStmt {
name,
action
});

syntax_enum!(crate::catalog::subscriptions::SubscriptionTwoPhase {
    Disabled,
    Pending,
    Enabled
});

syntax_enum!(crate::catalog::subscriptions::SubscriptionRelationState {
    Initialize,
    Copying,
    FinishedCopy,
    Synchronized,
    Ready
});

syntax_struct!(crate::catalog::subscriptions::SubscriptionRelation {
    relation,
    state,
    lsn
});

syntax_struct!(crate::catalog::subscriptions::StoredSubscription {
    oid,
    owner,
    skip_lsn,
    enabled,
    binary,
    streaming,
    two_phase,
    disable_on_error,
    password_required,
    run_as_owner,
    failover,
    connection,
    slot_name,
    slot_name_from_subscription,
    synchronous_commit,
    publications,
    origin,
    relations
});
