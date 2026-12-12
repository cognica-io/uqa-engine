//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::byte_windows::{assert_retirement, read_windowed};
use crate::{
    ast::StatisticsKind,
    catalog::statistics::{
        data, StatisticsKeys, StatisticsObject, StatisticsObjects, StatisticsSample,
        StatisticsSamples,
    },
};
use uqa_core::{
    catalog_role::RoleIdentity,
    memory::{MemoryBudget, ProductionControl},
    CancellationToken, RelationIdentity, Value,
};

fn collected(count: f64) -> StatisticsSample {
    let data = data::ndistinct(
        [(&[1, 2][..], count)].into_iter(),
        ProductionControl::uncontrolled(),
    )
    .unwrap()
    .into_uncontrolled()
    .unwrap();
    StatisticsSample {
        ndistinct: Value::Bytes(data),
        dependencies: Value::Null,
        mcv: Value::Null,
        expressions: Value::Null,
    }
}

#[test]
fn local_and_inherited_samples_use_the_same_durable_and_windowed_definition() {
    let memory = MemoryBudget::new(1 << 20);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&memory, &token, &token);
    let mut original = StatisticsObjects::new();
    let mut disk = StatisticsObjects::with_budget(&memory);
    for (n, local, inherited) in [
        (1, None, None),
        (2, Some(4.), None),
        (3, None, Some(6.)),
        (4, Some(5.), Some(9.)),
    ] {
        let identity = RelationIdentity::new("public", format!("sample{n}"));
        let row = StatisticsObject {
            oid: std::num::NonZeroU32::new(16_400 + n).unwrap(),
            owner: RoleIdentity::BOOTSTRAP,
            table_oid: 16_399,
            temporary: false,
            target: Some(50),
            keys: StatisticsKeys {
                columns: vec![1, 2],
                expressions: vec![],
                kinds: vec![StatisticsKind::NDistinct],
            },
            samples: StatisticsSamples {
                local: local.map(collected),
                inherited: inherited.map(collected),
            },
        };
        let text = row.to_catalog_record().unwrap();
        let name = identity.qualified_name();
        assert_eq!(
            disk.read_catalog_record(&name, &text, &memory, &token, &token)
                .unwrap(),
            row.oid
        );
        original.insert(identity, row).unwrap();
    }
    assert_eq!(original, disk);
    let snapshot = original.capture(&control).unwrap();
    let mut reader = snapshot.image_reader(&memory, &token).unwrap();
    let mut bytes = Vec::new();
    let mut window = [0; 7];
    loop {
        let n = reader.read(&mut window).unwrap();
        if n == 0 {
            break;
        }
        bytes.extend_from_slice(&window[..n]);
    }
    let input = StatisticsObjects::image_input(&memory, &memory, &token).unwrap();
    assert_eq!(read_windowed(input, &bytes, 1, 1), original);
    assert_retirement(&bytes, StatisticsObjects::image_input);
}
