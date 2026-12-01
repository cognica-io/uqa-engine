//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Encoding IDs, display names and aliases used by the `PostgreSQL` 18 conversion catalog.

macro_rules! encodings {
    ($($id:literal => $name:literal [$($alias:literal),+]),+ $(,)?) => {
        pub(crate) fn encoding_name(id: i64) -> &'static str {
            match id {
                $($id => $name,)+
                _ => "",
            }
        }

        fn normalized_encoding_id(name: &[u8]) -> i64 {
            match name {
                $($($alias)|+ => $id,)+
                _ => -1,
            }
        }
    };
}

encodings! {
    0 => "SQL_ASCII" [b"sqlascii"],
    1 => "EUC_JP" [b"eucjp"],
    2 => "EUC_CN" [b"euccn"],
    3 => "EUC_KR" [b"euckr"],
    4 => "EUC_TW" [b"euctw"],
    5 => "EUC_JIS_2004" [b"eucjis2004"],
    6 => "UTF8" [b"unicode", b"utf8"],
    7 => "MULE_INTERNAL" [b"muleinternal"],
    8 => "LATIN1" [b"iso88591", b"latin1"],
    9 => "LATIN2" [b"iso88592", b"latin2"],
    10 => "LATIN3" [b"iso88593", b"latin3"],
    11 => "LATIN4" [b"iso88594", b"latin4"],
    12 => "LATIN5" [b"iso88599", b"latin5"],
    13 => "LATIN6" [b"iso885910", b"latin6"],
    14 => "LATIN7" [b"iso885913", b"latin7"],
    15 => "LATIN8" [b"iso885914", b"latin8"],
    16 => "LATIN9" [b"iso885915", b"latin9"],
    17 => "LATIN10" [b"iso885916", b"latin10"],
    18 => "WIN1256" [b"win1256", b"windows1256"],
    19 => "WIN1258" [b"abc", b"tcvn", b"tcvn5712", b"vscii", b"win1258", b"windows1258"],
    20 => "WIN866" [b"alt", b"win866", b"windows866"],
    21 => "WIN874" [b"win874", b"windows874"],
    22 => "KOI8R" [b"koi8", b"koi8r"],
    23 => "WIN1251" [b"win", b"win1251", b"windows1251"],
    24 => "WIN1252" [b"win1252", b"windows1252"],
    25 => "ISO_8859_5" [b"iso88595"],
    26 => "ISO_8859_6" [b"iso88596"],
    27 => "ISO_8859_7" [b"iso88597"],
    28 => "ISO_8859_8" [b"iso88598"],
    29 => "WIN1250" [b"win1250", b"windows1250"],
    30 => "WIN1253" [b"win1253", b"windows1253"],
    31 => "WIN1254" [b"win1254", b"windows1254"],
    32 => "WIN1255" [b"win1255", b"windows1255"],
    33 => "WIN1257" [b"win1257", b"windows1257"],
    34 => "KOI8U" [b"koi8u"],
    35 => "SJIS" [b"mskanji", b"shiftjis", b"sjis", b"win932", b"windows932"],
    36 => "BIG5" [b"big5", b"win950", b"windows950"],
    37 => "GBK" [b"gbk", b"win936", b"windows936"],
    38 => "UHC" [b"uhc", b"win949", b"windows949"],
    39 => "GB18030" [b"gb18030"],
    40 => "JOHAB" [b"johab"],
    41 => "SHIFT_JIS_2004" [b"shiftjis2004"],
}

pub(crate) fn encoding_id(name: &str) -> i64 {
    // The SQL argument is a PostgreSQL name, which holds at most 63 bytes.
    let mut normalized = [0u8; crate::catalog::name::MAX_BYTES];
    if name.len() > normalized.len() {
        return -1;
    }
    let mut len = 0;
    for byte in name.bytes().filter(u8::is_ascii_alphanumeric) {
        normalized[len] = byte.to_ascii_lowercase();
        len += 1;
    }
    normalized_encoding_id(&normalized[..len])
}
