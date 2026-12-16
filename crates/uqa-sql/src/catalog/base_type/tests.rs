//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::catalog::oids::FIRST_NORMAL_OBJECT_ID;

pub(crate) fn definition() -> BaseTypeDefinition {
    let procedure = |offset: u8| TypeProcedure {
        oid: FIRST_NORMAL_OBJECT_ID + u32::from(offset),
        object_id: [offset; 16],
    };
    BaseTypeDefinition {
        array_name: "_s".into(),
        default: Some("α|β".into()),
        metadata: BaseTypeMetadata {
            array_oid: FIRST_NORMAL_OBJECT_ID + 1,
            io: BaseTypeIO {
                input: procedure(2),
                output: procedure(3),
                receive: Some(procedure(4)),
                send: Some(procedure(5)),
            },
            hooks: BaseTypeHooks {
                modifier_input: 0,
                modifier_output: 0,
                analyze: 0,
                subscript: 0,
                element: 0,
            },
            layout: BaseTypeLayout {
                storage: TypeStorage::Extended,
                ..BaseTypeLayout::default()
            },
            category: b'T',
            delimiter: b'|',
            preferred: true,
            collation_oid: 0,
        },
    }
}

#[test]
fn invalid_type_properties_and_partially_vacant_functions_are_rejected() {
    let metadata = definition().metadata;
    assert_eq!(
        BaseTypeMetadata::try_from(TypeFields::from(metadata)).unwrap(),
        metadata
    );
    for (at, bad) in [(2, 2), (3, b'!'), (4, b'!'), (5, 0), (6, 2)] {
        let mut fields = TypeFields::from(metadata);
        fields.attributes[at] = bad;
        assert!(BaseTypeMetadata::try_from(fields).is_err());
    }
    for slot in 0..4 {
        for vacant_id in [false, true] {
            let mut fields = TypeFields::from(metadata);
            let bytes = [
                &mut fields.input,
                &mut fields.output,
                &mut fields.receive,
                &mut fields.send,
            ][slot]
                .as_mut_slice();
            let (oid, identity) = bytes.split_at_mut(size_of::<u32>());
            if vacant_id {
                identity.fill(0);
            } else {
                oid.fill(0);
            }
            assert!(BaseTypeMetadata::try_from(fields).is_err());
        }
    }
}
