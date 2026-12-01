//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` 18.4 built-in binary operator signatures from `pg_catalog.pg_operator`.

use std::sync::LazyLock;

type Signature = (
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    i64,
    i64,
);

// Row positions keep both indexes in process-owned fixed storage. The second key preserves declaration order among overloads and selects the first occurrence of an OID.
static BY_NAME: LazyLock<[usize; SIGNATURES.len()]> = LazyLock::new(|| {
    let mut rows = std::array::from_fn(|row| row);
    rows.sort_unstable_by_key(|&row| (SIGNATURES[row].0, row));
    rows
});

static BY_OID: LazyLock<[usize; SIGNATURES.len()]> = LazyLock::new(|| {
    let mut rows = std::array::from_fn(|row| row);
    rows.sort_unstable_by_key(|&row| (SIGNATURES[row].4, row));
    rows
});

pub(super) fn named(name: &str) -> impl ExactSizeIterator<Item = &'static Signature> {
    let rows = if name.len() > OPERATOR_NAME_BYTES {
        &[][..]
    } else {
        let index = &*BY_NAME;
        let start = index.partition_point(|&row| SIGNATURES[row].0 < name);
        let tail = &index[start..];
        &tail[..tail.partition_point(|&row| SIGNATURES[row].0 == name)]
    };
    rows.iter().map(|&row| &SIGNATURES[row])
}

pub(super) fn by_oid(oid: i64) -> Option<&'static Signature> {
    let position = BY_OID.partition_point(|&row| SIGNATURES[row].4 < oid);
    BY_OID
        .get(position)
        .map(|&row| &SIGNATURES[row])
        .filter(|signature| signature.4 == oid)
}

pub(super) const OPERATOR_NAME_BYTES: usize = {
    let mut maximum = 0;
    let mut index = 0;
    while index < SIGNATURES.len() {
        let length = SIGNATURES[index].0.len();
        if length > maximum {
            maximum = length;
        }
        index += 1;
    }
    maximum
};

const fn selected(oid: u32) -> &'static crate::catalog::operators::BuiltinOperator {
    match crate::catalog::operators::builtin_operator(oid) {
        Some(operator) => operator,
        None => panic!("missing bootstrap operator"),
    }
}

pub(super) type PrefixSignature = (&'static str, &'static str, i64, i64);

pub(super) const fn prefix_signatures<const N: usize>(oids: [u32; N]) -> [PrefixSignature; N] {
    let mut signatures = [("", "", 0, 0); N];
    let mut i = 0;
    while i < N {
        let op = selected(oids[i]);
        signatures[i] = (
            op.name,
            op.right.catalog_name(),
            op.oid as i64,
            op.function as i64,
        );
        i += 1;
    }
    signatures
}

const fn binary_signatures<const N: usize>(oids: [u32; N]) -> [Signature; N] {
    let mut signatures = [("", "", "", "", 0, 0); N];
    let mut i = 0;
    while i < N {
        let op = selected(oids[i]);
        signatures[i] = (
            op.name,
            op.left.catalog_name(),
            op.right.catalog_name(),
            op.result.catalog_name(),
            op.oid as i64,
            op.function as i64,
        );
        i += 1;
    }
    signatures
}

pub(super) const UNARY_MINUS: &[PrefixSignature] =
    &prefix_signatures([584, 585, 559, 558, 484, 1336, 1751]);

// SQL overload resolution considers these candidates in declaration order.
#[rustfmt::skip]
pub(super) const SIGNATURES: &[Signature] = &binary_signatures([
    // #
    1888, 1876, 1882,
    // &
    1886, 1874, 1880,
    // <<
    1890, 1878, 1884,
    // >>
    1891, 1879, 1885,
    // |
    1887, 1875, 1881,
    // &&
    2750,
    // @>
    2751,
    // <@
    2752,
    // &&
    2866, 2867, 2868,
    // @>
    2869, 2870, 2871,
    // <@
    2872, 2873, 2874,
    // @>
    3246,
    // <@
    3250,
    // &&
    3888,
    // @>
    3889, 3890,
    // <@
    3891, 3892,
    // -|-
    3897, 4179, 4180, 4198,
    // @>
    4539,
    // <@
    4540,
    // ~
    639,
    // !~
    640,
    // ~
    641,
    // !~
    642,
    // ~
    1055,
    // !~
    1056,
    // ~~
    1207,
    // !~~
    1208,
    // ~~
    1209,
    // !~~
    1210,
    // ~~
    1211,
    // !~~
    1212,
    // ~*
    1226,
    // !~*
    1227,
    // ~*
    1228,
    // !~*
    1229,
    // ~*
    1234,
    // !~*
    1235,
    // ~~*
    1625,
    // !~~*
    1626,
    // ~~*
    1627,
    // !~~*
    1628,
    // ~~*
    1629,
    // !~~*
    1630,
    // ~~
    2016,
    // !~~
    2017,
    // ^@
    3877,
    // ||
    349, 374, 375, 654, 1797, 2018, 2779, 2780, 3284, 3633, 3681,
    // #>
    3966, 3213,
    // #>>
    3967, 3206,
    // ->
    3964, 3962, 3212, 3211,
    // ->>
    3965, 3963, 3481, 3477,
    // %
    529, 530, 439, 1762,
    // ^
    965, 1038,
    // *
    4394, 3900, 806, 1518, 589, 1119, 845, 1129, 594, 1584, 916, 526, 544,
    824, 918, 545, 514, 694, 917, 820, 690, 686, 3349, 1583, 843,
    908, 914, 912, 3346, 1760, 738, 733,
    // +
    966, 4392, 3898, 804, 1516, 1100, 1076, 1360, 1361, 586, 1116, 1126, 591,
    2637, 550, 552, 822, 2555, 553, 551, 692, 2638, 818, 688, 684,
    2551, 1337, 1849, 2553, 2554, 2552, 906, 1758, 5026, 735, 736, 5025,
    731, 1363, 1800, 2066, 1327, 1366, 1802,
    // -
    967, 4393, 3899, 805, 1517, 1099, 1101, 1077, 587, 1117, 1127, 592, 2640,
    2639, 554, 556, 823, 557, 555, 693, 819, 689, 685, 1338, 3398,
    3286, 3285, 907, 1759, 737, 5027, 3228, 732, 1801, 1399, 2068, 2067,
    1329, 1328, 1803,
    // /
    807, 1519, 588, 1118, 1128, 593, 527, 546, 825, 547, 528, 695,
    821, 691, 687, 1585, 844, 909, 915, 913, 3347, 3825, 1761, 739,
    734,
    // <
    1072, 3518, 2862, 3884, 1786, 58, 504, 1058, 1957, 631, 1502, 1095,
    2345, 2358, 622, 1122, 1132, 672, 1203, 95, 534, 1864, 535, 97,
    37, 1870, 418, 412, 1332, 3242, 1587, 1222, 3364, 902, 660, 255,
    1754, 609, 645, 793, 3224, 2990, 261, 664, 2799, 1110, 2371, 2062,
    2534, 2384, 2540, 1322, 1552, 3674, 3627, 2974, 1806, 5073,
    // <=
    1074, 3520, 2863, 3885, 1788, 1694, 505, 1059, 1958, 632, 1504, 1096,
    2346, 2359, 624, 1124, 1134, 673, 1204, 522, 540, 1866, 541, 523,
    80, 1872, 420, 414, 1333, 3244, 1588, 1223, 3365, 904, 661, 256,
    1755, 611, 647, 795, 3226, 2992, 262, 665, 2801, 1111, 2372, 2063,
    2535, 2385, 2541, 1323, 1553, 3675, 3628, 2976, 1808, 5075,
    // <>
    1071, 3517, 2861, 3883, 1785, 85, 1057, 1956, 630, 1501, 1094, 2350,
    2363, 621, 1121, 1131, 671, 1202, 519, 538, 1863, 539, 518, 36,
    1869, 417, 411, 1331, 3241, 1586, 1221, 3363, 901, 643, 259, 1753,
    608, 644, 3223, 713, 2989, 265, 531, 402, 1109, 2376, 2061, 2539,
    2389, 2545, 1321, 1551, 3677, 3630, 2973, 1805, 3316, 3315, 5072,
    // =
    974, 1070, 3516, 2860, 3882, 1784, 91, 503, 1054, 1955, 92, 385,
    1500, 1093, 2347, 2360, 620, 1120, 1130, 670, 1201, 94, 532, 1862,
    533, 96, 15, 1868, 416, 410, 1330, 3240, 1616, 1535, 1220, 3362,
    900, 93, 254, 1752, 607, 649, 792, 3222, 2988, 260, 98, 387,
    1108, 2373, 2060, 2536, 2386, 2542, 1320, 1550, 3676, 3629, 2972, 1804,
    353, 352, 5068,
    // >
    1073, 3519, 2865, 3887, 1787, 59, 502, 1060, 1959, 633, 1503, 1097,
    2349, 2362, 623, 1123, 1133, 674, 1205, 520, 536, 1865, 537, 521,
    76, 1871, 419, 413, 1334, 3243, 1589, 1224, 3366, 903, 662, 258,
    1756, 610, 646, 794, 3225, 2991, 264, 666, 2800, 1112, 2375, 2064,
    2538, 2388, 2544, 1324, 1554, 3679, 3632, 2975, 1807, 5074,
    // >=
    1075, 3521, 2864, 3886, 1789, 1695, 501, 1061, 1960, 634, 1505, 1098,
    2348, 2361, 625, 1125, 1135, 675, 1206, 524, 542, 1867, 543, 525,
    82, 1873, 430, 415, 1335, 3245, 1590, 1225, 3367, 905, 663, 257,
    1757, 612, 648, 796, 3227, 2993, 263, 667, 2802, 1113, 2374, 2065,
    2537, 2387, 2543, 1325, 1555, 3678, 3631, 2977, 1809, 5076,
]);
