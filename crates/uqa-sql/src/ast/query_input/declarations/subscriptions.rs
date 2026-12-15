//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{invalid, Input, InputError, JsonToken, Native, Parts, Stored, Values};
use crate::ast::{
    SubscriptionAction, SubscriptionOptions, SubscriptionSlot, SubscriptionStmt, SubscriptionStream,
};

stored_enum!(SubscriptionStream { Off, On, Parallel });

stored_enum!(SubscriptionSlot {
None,
Named(value),
});

stored_struct!(SubscriptionOptions {
    slot: optional,
    binary: optional,
    streaming: optional,
    two_phase: optional,
    disable_on_error: optional,
    password_required: optional,
    run_as_owner: optional,
    failover: optional,
    synchronous_commit: optional,
    origin: optional,
});

stored_enum!(SubscriptionAction {
Create { connection: required, publications: required, connect: required, enabled: required, create_slot: required, copy_data: required, options: required, },
InvalidOptions {refresh:required,error:required,},
Options(value),
Connection(value),
Publications { action: required, publications: required, refresh: required, copy_data: required, },
Refresh { copy_data: required, },
Enabled(value),
Skip(value),
Rename(value),
Owner(value),
Drop { if_exists: required, cascade: required, },
});

stored_struct!(SubscriptionStmt {
    name: required,
    action: required,
});

use crate::catalog::subscriptions::{
    StoredSubscription, SubscriptionRelation, SubscriptionRelationState, SubscriptionTwoPhase,
};

stored_enum!(SubscriptionRelationState {
    Initialize,
    Copying,
    FinishedCopy,
    Synchronized,
    Ready,
});

stored_struct!(SubscriptionRelation {
    relation: required,
    state: required,
    lsn: required,
});

stored_enum!(SubscriptionTwoPhase {
    Disabled,
    Pending,
    Enabled,
});

stored_struct!(StoredSubscription {
    oid: required,
    owner: required,
    skip_lsn: required,
    enabled: required,
    binary: required,
    streaming: required,
    two_phase: required,
    disable_on_error: required,
    password_required: required,
    run_as_owner: required,
    failover: required,
    connection: required,
    slot_name: optional,
    slot_name_from_subscription: required,
    synchronous_commit: required,
    publications: required,
    origin: required,
    relations: required,
});
