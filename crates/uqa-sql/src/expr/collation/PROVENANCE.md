# SQL collation data and comparison

SQL's collation element, decomposition, contraction and weight comparison code derives from ICU4X `icu_collator` 2.0.0. It reads the dependency's public data structures. Core's `ProductionSmallVec` admits growing buffers against the statement memory budget, and input traversal and comparison poll cancellation. Equal combining classes retain their input order during normalization. PostgreSQL's deterministic byte comparison breaks a tie after tertiary weights. [ICU4X license](LICENSE-ICU) · [ICU data notices](../../../THIRD-PARTY/ICU-COLLATION-NOTICE.txt)

## ICU 76.1 data

The root collation defines a compression flag for each of the 256 primary lead bytes. SQL reads these flags before locale-specific script reordering. To reproduce the table, run `python3 scripts/icu-collation-data/root_weights.py ucadata-unihan.icu crates/uqa-sql/src/expr/collation/icu76-primary-compression.bin` from the repository root. Its SHA-256 is `5a0e887c66d1d78269a0bfcf8308ec5cdf51b61b7959cb6f5fb2dfdbe392e8a3`. [ICU 76.1 Unihan root data](https://github.com/unicode-org/icu/blob/release-76-1/icu4c/source/data/in/coll/ucadata-unihan.icu) · [ICU collation data format](https://github.com/unicode-org/icu/blob/release-76-1/icu4c/source/i18n/collationdatareader.h)

PostgreSQL 18.4 hashes the original bytes under a deterministic collation and the complete ICU sort key, including its terminating zero, under a nondeterministic ICU collation. The key writer consumes the same admitted collation elements and locale settings as SQL comparison. The byte fixture in `key/icu76.json` records the output of ICU4C 76.1's public `ucol_getSortKey` on UTF-16 inputs with explicit lengths. It covers sixteen locale and strength settings, canonical equivalents, supplementary characters, long common-weight runs, numeric text and the U+FFFE separator. [PostgreSQL text hashing](https://github.com/postgres/postgres/blob/REL_18_4/src/backend/access/hash/hashfunc.c) · [ICU 76.1 sort keys](https://github.com/unicode-org/icu/blob/release-76-1/icu4c/source/i18n/collationkeys.cpp) · [ICU identical-level encoding](https://github.com/unicode-org/icu/blob/release-76-1/icu4c/source/i18n/bocsu.cpp)

The packaged collation tables come from the official ICU 76.1 `icuexportdata_release-76-1.zip`, SHA-256 `3d966342251393c53141fa6a5537ef7024b1f2ff1fe18a3f1c6e51aced67a11f`. The importer selects `CollationRootHan::Unihan` to reproduce PostgreSQL's radical-stroke primary order, and packages the root, Jamo, diacritic, tailoring, script reordering and variable-weight tables used by the installed locales. Per-scalar canonical decompositions use ICU4X Unicode 16 data. [ICU 76.1 export](https://github.com/unicode-org/icu/releases/download/release-76-1/icuexportdata_release-76-1.zip)

The installed PostgreSQL catalog names resolve to 102 ICU sort resources. ICU4C's `ucol_getLocaleByType` and `ucol_getFunctionalEquivalent` identify the actual tailoring. The collation data locale in the catalog inventory selects its ICU4X resource ID. For example, `az-Cyrl` selects `az`, `en-US-u-va-posix` selects `en-US-posix`, and Chinese pinyin and stroke defaults select `und-Hans` and `und-Hant`. The profiles record the data requested by the ICU4X provider and ICU4C's collation attributes. All installed locales use tertiary strength. ICU enables normalization checking for 67 installed names. Canadian French compares secondary weights backwards within each U+FFFE-delimited segment. Danish and Maltese use uppercase-first precedence, Thai shifts punctuation, and Lithuanian applies its dot-above contraction.

Custom collation declarations also accept legacy ICU locale names and keyword aliases. The locale importer reads the identifiers from CLDR 46.1 and obtains their language tags, collator locale and version through ICU4C 76.1. The 1,201 alias records have SHA-256 `514ee0bc629104fb8e478cbac4fa6150057b614f93d1b0fa4c4d2fbabb24039f`. The 35 locale records with distinct collation-type selections have SHA-256 `564cf1457aba2692cf8d758e861ad4ac2f9b7ea3737f1a156c3aad66e9756336`. [CLDR 46.1 source archive](https://unicode.org/Public/cldr/46.1/core.zip) · [Importer](../../../../../scripts/icu-collation-data/locale_names.py)

Run the importer from the repository root with the downloaded source archive. It verifies the archive checksum before creating the output.

```sh
cargo run --locked --manifest-path scripts/icu-collation-data/Cargo.toml -- icuexportdata_release-76-1.zip /tmp/icu76.postcard
cmp /tmp/icu76.postcard crates/uqa-sql/src/expr/collation/icu76.postcard
```

The 1,212,283-byte output has SHA-256 `cca3ecd25f957d24c20a13d3b429941b60d821ef3b0847c72313342abdc79a7a`. PostgreSQL 18.4 independently ordered 84 distinct strings under all 870 installed names. The expected fixture groups locales with the same order and covers supplementary Han, non-FCD combining marks, case, punctuation, script order, Jamo, kana and contraction prefixes. The ordered PostgreSQL transcript has SHA-256 `8d4d380b6214faf407024545ecb1ddb5626e430ea70b6f947cbfee208e52b991`. [Installed locale reference](pg18-icu-orders.json)

A separate PostgreSQL 18.4 fixture records 7,921 pairwise root comparisons and three normalization-option probes with ICU 76.1, deterministic `und` and stored and actual version `153.128`. The original capture had SHA-256 `225ba8ef9a0e0f0dd911c7125b6212d0a82f2b652662398e9e52b82b797ae771`. [Root reference](postgresql.json)

Upstream source references include [ICU4X 2.0.0 source archive](https://static.crates.io/crates/icu_collator/icu_collator-2.0.0.crate), [PostgreSQL 18 ICU locale construction](https://github.com/postgres/postgres/blob/REL_18_STABLE/src/backend/utils/adt/pg_locale_icu.c), [ICU 76.1 iterator selection](https://github.com/unicode-org/icu/blob/release-76-1/icu4c/source/i18n/rulebasedcollator.cpp), and [ICU 76.1 contraction mapping](https://github.com/unicode-org/icu/blob/release-76-1/icu4c/source/i18n/collationiterator.cpp).

## Source identities

The installed ICU collation inventory comes from PostgreSQL 18.4 on Debian with ICU 76.1. The 870 rows in `pg18_icu_locales.tsv` include each catalog OID, SQL name, locale, version and ICU data locale. The first four fields retain SHA-256 `6b126c50b32e969b763fe4dea85ab87bca3f9392267f749f495b091bcaba04a8` when emitted as tab-separated rows with LF. The complete file has SHA-256 `e31a4a453572c3dbfa379d1f83270c8b6bad75812012941f3e75fbfcefe4d903`. The catalog reference also checks the ordered SQL result's MD5 digest `db3b737ee1a0f3e91686d4b2d07979c8`.

- ICU4X 2.0.0 `elements.rs`: SHA-256 `af22a6a234b0424758a584b8b6eaf9bc4bf584726efc8b05bb3dcc1ad6b62331`.
- ICU4X 2.0.0 `provider.rs`: SHA-256 `813fae36f817f4f3c7d246302f0a19144df72c83e0d2caba72c632dd2e79533a`.
