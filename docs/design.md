# Design / 設計

内側の構造(外から見た振る舞いは [README](../README.md)・[spec](spec.md)、列の型は [data-model](data-model.md))。
Internal structure of ember-query. Derived from the code at the time of writing (`src/main.rs`, `src/planner/logical.rs`, `src/executor/mod.rs`).

## 処理の流れ / Data flow

```mermaid
flowchart LR
    CLI["main.rs<br/>--input / --sql / --explain"] --> INF["catalog::infer_schema<br/>(入力 CSV と JOIN 先)"]
    CLI --> PARSE["sql::parse<br/>(pest → SelectStmt)"]
    INF --> PLAN["planner::build<br/>(→ LogicalPlan)"]
    PARSE --> PLAN
    PLAN -->|--explain| EXP["LogicalPlan::explain を表示して終了"]
    PLAN --> BUILD["executor::build_executor<br/>(→ Box&lt;dyn Executor&gt;)"]
    BUILD --> RUN["Executor::next()<br/>RecordBatch を順に取得"]
    RUN --> OUT["display::print_batch<br/>(制御文字は可視表記へ)"]
```

1. 入力 CSV のスキーマを全行から推定する(`catalog.rs`)。JOIN 先 `<表名>.csv` は入力と同じディレクトリから探す(`main.rs`)。
2. SQL を pest 文法(`src/sql/grammar.pest`)で `SelectStmt` に変換する(`src/sql/parser.rs`)。
3. `planner::build` が `LogicalPlan` を組む。`--explain` ならここで表示して終わる。
4. `build_executor` が `LogicalPlan` を同じ形の `Executor` 木に変換する。物理プランは別に持たない(`main.rs` のコメント: "physical = logical for now")。
5. ルートの `next()` を `None` が返るまで呼び、集めた `RecordBatch` を表示する。

## ディレクトリごとの責務 / Responsibilities

| パス | 責務 |
| --- | --- |
| `src/main.rs` | CLI 引数、JOIN 先のスキーマ収集、上の流れの配線。ロジックは持たない。エラーは制御文字を無害化して `Error:` で出す |
| `src/catalog.rs` | CSV のスキーマ推定(`infer_schema`)。Float は有限の十進表記のみ(`parse_finite_float`)。i64 に収まらない整数値を含む列は Float64 にせず Utf8 にする(丸め防止、#206)。`BoundedRead` はレコード長の上限検査に加え、入力バイトを書き換える: 1 列 CSV のデータ部の空行を `""`(NULL 1 行)に置き換える(csv クレートが空行を読み飛ばすため、#201・#204) |
| `src/sql/` | `grammar.pest`・`parser.rs`・`ast.rs`。SQL 長・括弧/NOT/単項マイナスの深さ・式の深さの上限をここで検査する |
| `src/planner/logical.rs` | `LogicalPlan`(Scan / Filter / Project / Limit / Aggregate / Join / Sort)を組み立てるほか、検証(修飾子検査 `check_qualifiers`、GROUP BY 検査)も持つ。ORDER BY は `sort_over_project` が 1 箇所で解決する: SELECT 項目へ別名 → 無別名の列の順に当て、どちらにも無い列は隠し列として足し、キーを内部名 `__ob_i`(i は項目の位置)に書き換える。別名の曖昧さは `alias_item`、列の曖昧さは `unique_column_item` が検査する。`*` を含む場合は位置が無いので出力列名のまま Sort する。executor との依存は双方向: `logical.rs` が `executor::same_column` を使い、`executor/bind.rs` が `planner::logical::contains_agg` を使う |
| `src/planner/physical.rs` | Phase 6 向けの予約(現状どこからも使われない) |
| `src/executor/` | 1 ノード = 1 ファイルの `Executor`(`csv_scan` `filter` `project` `limit` `hash_agg` `join` `sort`)。式評価(`evaluate`)・列解決(`resolve_column`・`same_column`)は `mod.rs`。構築時の束縛は `bind.rs`(`bind_predicate` `bind_projection` `bind_column` `bind_agg_arg` `bind_sort_key`)で、Filter・Project・HashAgg・Join・Sort が構築時に 1 回、列の存在と型を検査する(0 行入力でも検出)。未束縛: 無タグスキーマの修飾子フォールバック(`mod.rs` の `resolve_column`)と、式の中の名前解決(`evaluate` 内でバッチごとに `resolve_column`) |
| `src/display.rs` | 表の整形と、端末出力前の制御文字エスケープ |

## 主要な制約と理由 / Constraints

- **単一スレッド・pull 型**: 各 `Executor` が `next() -> Option<RecordBatch>` を持ち、子から 1 バッチずつ引く([ADR-004](adr/ADR-004-single-thread-first.md))。JOIN は出力を有界バッチで逐次に作る(キー重複でメモリが N×M に膨らまない)。
- **入力は信頼しない**: レコード長 16 MiB・列数 10000 の上限、SQL 長 64 KiB の上限、括弧等の深さ 128・式の深さ 500 の上限(`src/sql/parser.rs` の `MAX_*` 定数)。再帰によるスタック枯渇を避けるため。
- **列名は NFC で照合**: ヘッダと SQL の識別子は Unicode NFC に正規化する。表名はファイル名解決に使うので正規化しない(`main.rs` の `normalization_variant` が不一致時にヒントを出す)。
- **JOIN 先は INNER のみ**: それ以外の種別は黙って INNER にせず拒否する。
- 列は `table.col` の修飾付きで保持し、修飾参照を (表, 列) で解決する(`executor/mod.rs` の `tag_field` / `resolve_column`)。タグ付きスキーマで未知の修飾子は not found になる(無タグでは名前照合にフォールバックする)。
- **`--explain` の ORDER BY ありの形**: `Project -> Sort -> Project`(`LIMIT` があればその上に `Limit`)。下の Project が SELECT 項目と隠し列を内部名 `__ob_i` で出し、Sort が `__ob_i` で並べ、上の Project が元の出力名に戻す(`logical.rs` の `explain_simple_plan_format` テスト)。
