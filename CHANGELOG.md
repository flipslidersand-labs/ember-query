# Changelog

All notable changes are documented here. Format: [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).
No git tag or release exists yet (`Cargo.toml` version `0.1.0`), so everything is under Unreleased.
Entries are derived from merged PRs; CI, tests-only, dependency-bump and merge-queue promotion PRs are omitted.

## [Unreleased]

### Added
- `INNER JOIN ... ON` and `ORDER BY` ([#2](https://github.com/flipslidersand-labs/ember-query/pull/2)).
- Table aliases without `AS` ([#89](https://github.com/flipslidersand-labs/ember-query/pull/89)); qualified columns (`t.col`) resolved by (table, column) ([#83](https://github.com/flipslidersand-labs/ember-query/pull/83), [#91](https://github.com/flipslidersand-labs/ember-query/pull/91), [#93](https://github.com/flipslidersand-labs/ember-query/pull/93)).
- Unicode (XID) identifiers and keyword boundaries ([#100](https://github.com/flipslidersand-labs/ember-query/pull/100)); full-width space (U+3000) treated as SQL whitespace ([#115](https://github.com/flipslidersand-labs/ember-query/pull/115)); CSV headers and SQL column identifiers normalized to NFC ([#117](https://github.com/flipslidersand-labs/ember-query/pull/117)), with a hint on NFC/NFD table-file mismatch ([#120](https://github.com/flipslidersand-labs/ember-query/pull/120)).
- Three-valued (Kleene) `AND`/`OR`, `NULL` literal in boolean context ([#76](https://github.com/flipslidersand-labs/ember-query/pull/76), [#81](https://github.com/flipslidersand-labs/ember-query/pull/81)).
- Rejection of over-deep expressions and oversized SQL before parsing ([#57](https://github.com/flipslidersand-labs/ember-query/pull/57)).
- Unsupported JOIN kinds are rejected instead of running as INNER ([#113](https://github.com/flipslidersand-labs/ember-query/pull/113)); JOIN column-not-found errors list both schemas ([#114](https://github.com/flipslidersand-labs/ember-query/pull/114)).

- CSV input limits: a record (including quoted newlines) is capped at 16 MiB and a header at 10000 columns; control characters in terminal output are escaped ([#150](https://github.com/flipslidersand-labs/ember-query/pull/150)), and a quote opens a field only at its start ([#161](https://github.com/flipslidersand-labs/ember-query/pull/161)).
- Expression depth limit now counts binary-operator chains and parentheses together, and full-width spaces no longer bypass the nesting check ([#137](https://github.com/flipslidersand-labs/ember-query/pull/137), [#148](https://github.com/flipslidersand-labs/ember-query/pull/148)).

### Changed
- Schema inference scans all rows ([#107](https://github.com/flipslidersand-labs/ember-query/pull/107)).
- Duplicate or empty CSV header names are errors ([#99](https://github.com/flipslidersand-labs/ember-query/pull/99)); Bool accepts only `true`/`false` ([#29](https://github.com/flipslidersand-labs/ember-query/pull/29)); short records are padded with `NULL` ([#25](https://github.com/flipslidersand-labs/ember-query/pull/25)).
- `SUM`/`MIN`/`MAX` preserve type; `SUM`/`AVG` on non-numeric is a type error ([#60](https://github.com/flipslidersand-labs/ember-query/pull/60)); aggregate NULL semantics follow SQL ([#16](https://github.com/flipslidersand-labs/ember-query/pull/16)); mixed Int64/Float64 arithmetic yields Float64 ([#14](https://github.com/flipslidersand-labs/ember-query/pull/14)); Float division by zero is an error like Int ([#84](https://github.com/flipslidersand-labs/ember-query/pull/84)).
- `ORDER BY`: Boolean keys supported, `NULLS LAST`, total order for NaN ([#46](https://github.com/flipslidersand-labs/ember-query/pull/46)); `MIN`/`MAX` of Float with NaN is row-order independent ([#98](https://github.com/flipslidersand-labs/ember-query/pull/98)).
- `arrow` 53.4.1 → 60.1.0 ([#68](https://github.com/flipslidersand-labs/ember-query/pull/68)).
- JOIN produces its output incrementally in bounded batches instead of building all rows first ([#152](https://github.com/flipslidersand-labs/ember-query/pull/152)); an Int64 and a Float64 JOIN key are compared after promotion to Float64 ([#140](https://github.com/flipslidersand-labs/ember-query/pull/140)).
- Schema inference no longer treats `nan`/`inf`/`infinity` strings as Float64 ([#127](https://github.com/flipslidersand-labs/ember-query/pull/127)).
- Double-quoted `"..."` is now a syntax error instead of being read as a string literal ([#192](https://github.com/flipslidersand-labs/ember-query/pull/192)); at most 32 JOINs per query, more is a syntax error ([#195](https://github.com/flipslidersand-labs/ember-query/pull/195)).
- A JOIN `ON` whose left/right key types differ (other than Int64/Float64) is a type error instead of matching nothing; a header-only or all-empty CSV key column is inferred as Utf8, so joining it to an Int64 column now errors ([#193](https://github.com/flipslidersand-labs/ember-query/pull/193)).

### Fixed
- Aggregate queries dropped SELECT items and ordering ([#74](https://github.com/flipslidersand-labs/ember-query/pull/74)); `ORDER BY` alias in aggregate queries ([#88](https://github.com/flipslidersand-labs/ember-query/pull/88)).
- Unary minus was discarded ([#77](https://github.com/flipslidersand-labs/ember-query/pull/77)); `i64::MIN` negation now reports integer overflow ([#48](https://github.com/flipslidersand-labs/ember-query/pull/48)).
- `ORDER BY` direction misdetected for column names ending in `desc` ([#47](https://github.com/flipslidersand-labs/ember-query/pull/47)); `ORDER BY` right after `WHERE` ([#28](https://github.com/flipslidersand-labs/ember-query/pull/28)).
- `WHERE NULL` now yields 0 rows ([#85](https://github.com/flipslidersand-labs/ember-query/pull/85)).
- Table layout broke beyond 1024 rows ([#73](https://github.com/flipslidersand-labs/ember-query/pull/73)); full-width characters misaligned columns ([#90](https://github.com/flipslidersand-labs/ember-query/pull/90)).
- JOIN: NULL / mistyped keys no longer match ([#62](https://github.com/flipslidersand-labs/ember-query/pull/62)); unique `right_` column names for 3+ table self-joins ([#112](https://github.com/flipslidersand-labs/ember-query/pull/112)); schema-inference errors propagate ([#59](https://github.com/flipslidersand-labs/ember-query/pull/59)).
- `ORDER BY` aliases of computed expressions, ambiguous column names and same-column spellings ([#141](https://github.com/flipslidersand-labs/ember-query/pull/141), [#147](https://github.com/flipslidersand-labs/ember-query/pull/147), [#170](https://github.com/flipslidersand-labs/ember-query/pull/170)); JOIN errors are final once the output has started ([#170](https://github.com/flipslidersand-labs/ember-query/pull/170)).
- Four small aggregate/predicate issues from a bug review: empty-input validation, Int `AVG` precision, all-NULL predicates, Float ÷ 0 ([#151](https://github.com/flipslidersand-labs/ember-query/pull/151)).
- Float64 `GROUP BY` keys keep their type in output ([#24](https://github.com/flipslidersand-labs/ember-query/pull/24)).
- `WHERE` on a 0-row input now validates the predicate, so an unknown column is an error instead of silently returning 0 ([#197](https://github.com/flipslidersand-labs/ember-query/pull/197)); on a header-only CSV all columns are Utf8, so `WHERE id = 1` is a type error.
