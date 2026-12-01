//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` 18.4 encoding conversion routines grouped by their C library.

use super::{strict_scalar, BuiltinRoutineCatalogEntry};

const ARGUMENT_TYPES: &[i64] = &[23, 23, 2275, 2281, 23, 16];
const FIRST_OID: i64 = 4302;
const LAST_OID: i64 = 4387;

macro_rules! conversion_libraries {
    ($($library:literal => { $($oid:literal => $name:literal,)+ },)+) => {
        pub(super) const ROUTINES: &[BuiltinRoutineCatalogEntry] = &[
            $($(strict_scalar($oid, $name, ARGUMENT_TYPES, 23, "i", false),)+)+
        ];

        const LIBRARIES: [Option<&str>; (LAST_OID - FIRST_OID + 1) as usize] = {
            let mut libraries = [None; (LAST_OID - FIRST_OID + 1) as usize];
            $($(libraries[($oid - FIRST_OID) as usize] = Some($library);)+)+
            libraries
        };
    };
}

pub(super) const fn library(oid: i64) -> Option<&'static str> {
    match oid {
        FIRST_OID..=LAST_OID => LIBRARIES[(oid - FIRST_OID) as usize],
        _ => None,
    }
}

conversion_libraries! {
    "$libdir/cyrillic_and_mic" => {
        4302 => "koi8r_to_mic",
        4303 => "mic_to_koi8r",
        4304 => "iso_to_mic",
        4305 => "mic_to_iso",
        4306 => "win1251_to_mic",
        4307 => "mic_to_win1251",
        4308 => "win866_to_mic",
        4309 => "mic_to_win866",
        4310 => "koi8r_to_win1251",
        4311 => "win1251_to_koi8r",
        4312 => "koi8r_to_win866",
        4313 => "win866_to_koi8r",
        4314 => "win866_to_win1251",
        4315 => "win1251_to_win866",
        4316 => "iso_to_koi8r",
        4317 => "koi8r_to_iso",
        4318 => "iso_to_win1251",
        4319 => "win1251_to_iso",
        4320 => "iso_to_win866",
        4321 => "win866_to_iso",
    },
    "$libdir/euc2004_sjis2004" => {
        4386 => "euc_jis_2004_to_shift_jis_2004",
        4387 => "shift_jis_2004_to_euc_jis_2004",
    },
    "$libdir/euc_cn_and_mic" => {
        4322 => "euc_cn_to_mic",
        4323 => "mic_to_euc_cn",
    },
    "$libdir/euc_jp_and_sjis" => {
        4324 => "euc_jp_to_sjis",
        4325 => "sjis_to_euc_jp",
        4326 => "euc_jp_to_mic",
        4327 => "sjis_to_mic",
        4328 => "mic_to_euc_jp",
        4329 => "mic_to_sjis",
    },
    "$libdir/euc_kr_and_mic" => {
        4330 => "euc_kr_to_mic",
        4331 => "mic_to_euc_kr",
    },
    "$libdir/euc_tw_and_big5" => {
        4332 => "euc_tw_to_big5",
        4333 => "big5_to_euc_tw",
        4334 => "euc_tw_to_mic",
        4335 => "big5_to_mic",
        4336 => "mic_to_euc_tw",
        4337 => "mic_to_big5",
    },
    "$libdir/latin2_and_win1250" => {
        4338 => "latin2_to_mic",
        4339 => "mic_to_latin2",
        4340 => "win1250_to_mic",
        4341 => "mic_to_win1250",
        4342 => "latin2_to_win1250",
        4343 => "win1250_to_latin2",
    },
    "$libdir/latin_and_mic" => {
        4344 => "latin1_to_mic",
        4345 => "mic_to_latin1",
        4346 => "latin3_to_mic",
        4347 => "mic_to_latin3",
        4348 => "latin4_to_mic",
        4349 => "mic_to_latin4",
    },
    "$libdir/utf8_and_big5" => {
        4352 => "big5_to_utf8",
        4353 => "utf8_to_big5",
    },
    "$libdir/utf8_and_cyrillic" => {
        4354 => "utf8_to_koi8r",
        4355 => "koi8r_to_utf8",
        4356 => "utf8_to_koi8u",
        4357 => "koi8u_to_utf8",
    },
    "$libdir/utf8_and_euc2004" => {
        4382 => "euc_jis_2004_to_utf8",
        4383 => "utf8_to_euc_jis_2004",
    },
    "$libdir/utf8_and_euc_cn" => {
        4360 => "euc_cn_to_utf8",
        4361 => "utf8_to_euc_cn",
    },
    "$libdir/utf8_and_euc_jp" => {
        4362 => "euc_jp_to_utf8",
        4363 => "utf8_to_euc_jp",
    },
    "$libdir/utf8_and_euc_kr" => {
        4364 => "euc_kr_to_utf8",
        4365 => "utf8_to_euc_kr",
    },
    "$libdir/utf8_and_euc_tw" => {
        4366 => "euc_tw_to_utf8",
        4367 => "utf8_to_euc_tw",
    },
    "$libdir/utf8_and_gb18030" => {
        4368 => "gb18030_to_utf8",
        4369 => "utf8_to_gb18030",
    },
    "$libdir/utf8_and_gbk" => {
        4370 => "gbk_to_utf8",
        4371 => "utf8_to_gbk",
    },
    "$libdir/utf8_and_iso8859" => {
        4372 => "utf8_to_iso8859",
        4373 => "iso8859_to_utf8",
    },
    "$libdir/utf8_and_iso8859_1" => {
        4374 => "iso8859_1_to_utf8",
        4375 => "utf8_to_iso8859_1",
    },
    "$libdir/utf8_and_johab" => {
        4376 => "johab_to_utf8",
        4377 => "utf8_to_johab",
    },
    "$libdir/utf8_and_sjis" => {
        4378 => "sjis_to_utf8",
        4379 => "utf8_to_sjis",
    },
    "$libdir/utf8_and_sjis2004" => {
        4384 => "shift_jis_2004_to_utf8",
        4385 => "utf8_to_shift_jis_2004",
    },
    "$libdir/utf8_and_uhc" => {
        4380 => "uhc_to_utf8",
        4381 => "utf8_to_uhc",
    },
    "$libdir/utf8_and_win" => {
        4358 => "utf8_to_win",
        4359 => "win_to_utf8",
    },
}
