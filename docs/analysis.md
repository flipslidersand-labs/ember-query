# 分析: ember-query

- 更新日: 2026-12-27
- 対象: `713d52c`
- 結論: 計算結果の正しさを 387 件のテストで固めている。一番の弱点は、空欄の行を選ぶ `IS NULL` など実データで要る書き方が無く、速さも測っていないこと。

このファイルは、改修の前に読む指針と問題点の一覧です。数字の推移は [metrics.csv](metrics.csv)、リポの概要と現状は [README](../README.md) にあります。コードは動かしていません。書いてあるのは、リポの中身と GitHub の記録から言えることだけです。

## 指針

- SQL の構文を足すときは、`src/sql/grammar.pest`・`src/sql/ast.rs`・`src/sql/parser.rs`・`src/executor/mod.rs` の `evaluate` を 1 組で直す。式の種類を増やしたら、`src/planner/logical.rs` で `Expr` をたどる関数(`check_qualifiers`・`contains_agg`・`check_grouped`)も直す。`_ =>` で受ける関数があり、コンパイラは漏れを全部は教えてくれない。
- パーサーの再帰 1 段あたりのスタックを増やさない。`MAX_EXPR_DEPTH`(500)は実測の限界の約 1.6 倍しか余裕が無い。`src/sql/parser.rs` を触ったら `tests/deep_expr_stack_test.rs` を通し、最後は CI の結果で判断する。#156 では、手元で通ったものが CI で落ちた。
- 列の存在と型の検査は `src/executor/bind.rs` に書き、executor を作るときに 1 回だけ行う。`next()` の中で検査しない。0 行の入力で誤りを見逃す不具合(#196・#211)が、この形で直っている。
- エラー文の `not found` を変えない。`src/executor/join.rs` は、この文字列を見て JOIN の左右を入れ替えるかを決めている。変えるなら、先に文字列ではなく型で見分ける形に直す。
- CSV の値の読み方は `src/catalog.rs` の `parse_cell` と `parse_finite_float` に集める。型の推定(`infer_schema`)と読み込み(`src/executor/csv_scan.rs`)で規則がずれると、推定した型で読めない列が出る。
- 並べ替えは安定ソートのまま使う(`src/executor/sort.rs`)。arrow の `lexsort_to_indices` には替えない。同じ値の行の順序が変わる。
- 結果が変わる修正では、先に落ちるテストを書く。SQL から結果までを見るものは `tests/integration_test.rs`、コマンドの終了コードと出力を見るものは `tests/cli_test.rs`。同じ PR で `CHANGELOG.md` の Unreleased に 1 行足す。

## 観点別の評価

| 観点 | 評価 | 根拠 |
|---|---|---|
| 目的と構成 | 注意 | 構文解析・計画・実行・表示が分かれ、実行は 1 処理 1 ファイルで読みやすい。一方、README は種類を `library` とするが、SQL を渡して結果を受け取る 1 つの関数が無い(R4) |
| 正しさとテスト | 注意 | `#[test]` は 387 個で、無視の印は 0 個。NULL の論理・大きな整数・桁あふれまで見ている。直近の master の CI(2026-12-16)は成功。残りは、パイプ入力(R1)と、書けない条件(R2・R3・R5) |
| 性能 | 注意 | 「軽量分析向け」を掲げるが `benches/` が無く、速さの記録が無い。集計は列単位でなく 1 行ずつキーを作る(`src/executor/hash_agg.rs` の `run`)(R7) |
| 進み方 | 良い | 2026-11-29〜12-27 のマージは 46 本。直近の実行 100 件のうち失敗は 1 件。open の Issue は 9 件で、3 件が `needs-human`。最後のコミットは 2026-12-17 |
| 文書 | 注意 | `docs/design.md` と `CLAUDE.md` は今のコードにおおむね合っている。`docs/spec.md`・`docs/tech-stack.md`・`docs/data-model.md`・`docs/implementation-guide.md` には計画時の内容が残る(R8)。変更履歴は #197 で止まっている(R9) |

## 改善点

### R1 パイプを渡したとき、黙って 0 行にしない

- 優先: 高
- 観点: 正しさとテスト
- 状態: 未着手
- 根拠: 入力ファイルを 2 回開く。1 回目は型の推定(`src/main.rs` の `infer_schema`)、2 回目は読み込み(`src/executor/csv_scan.rs` の `with_table`)。`--input /dev/stdin` にパイプをつなぐと、1 回目で中身を読み切り、2 回目は空になる。列の型は 1 回目の結果を使うので、エラーにならず「0 行」で正常終了するはず。ファイルの種類を確かめる処理は `src/` に無く、パイプのテストも無い。コードを読んだ推定で、実行しての確認は未確認
- 直し方: まず `tests/cli_test.rs` に、パイプを渡すテストを書いて再現させる。次に、`src/catalog.rs` の `open_reader_with_limit` で通常のファイル以外をエラーにし、「ファイルに保存してから渡す」と案内する。README の制約にも 1 行足す。パイプへの対応そのものは別に決める
- 完了条件: パイプを `/dev/stdin` で渡すと 0 以外で終わり、理由が標準エラーに出るテストが通る
- Issue: なし

### R2 `IS NULL` と `IS NOT NULL` を足す

- 優先: 高
- 観点: 正しさとテスト
- 状態: 未着手
- 根拠: CSV の空欄は NULL として読む(`src/catalog.rs` の `parse_cell`)。だが `src/sql/grammar.pest` に `IS` が無く、`x = NULL` は常に NULL になるので、空欄の行を選ぶ方法が無い。`src/`・`tests/`・README・`docs/` を検索しても `IS NULL` は 0 件で、使えないことも書かれていない
- 直し方: `cmp_expr` に後ろに付く形で足し、`UnaryOp` に 2 つ加える。評価は arrow の `is_null` と `is_not_null` を使う。`IS` を予約語の境界つきで定義する。README の対応表も直す
- 完了条件: 空欄を含む CSV で `WHERE x IS NULL` と `WHERE x IS NOT NULL` の件数を足すと全行数になるテストがある。深い式のテストも通る
- Issue: なし

### R3 文字列の中に `'` を書けるようにする

- 優先: 中
- 観点: 正しさとテスト
- 状態: 未着手
- 根拠: `src/sql/grammar.pest` の `string_lit` は、次の `'` までを文字列とする。`'O''Brien'` は途中で切れて構文エラーになり、`'` を含む値と比べる方法が無い。`docs/implementation-guide.md` は `''` の扱いを「難所」に挙げているが、実装は無い
- 直し方: `string_lit` で `''` を文字の一部として受け、`src/sql/parser.rs` の `parse_literal_expr` で `''` を `'` 1 つに直す。`check_limits` の文字列の読み飛ばしは `''` でも正しく進むので、変えない
- 完了条件: `'O''Brien'` が `O'Brien` と一致し、空文字の `''` が今までどおり通るテストがある
- Issue: なし

### R4 ライブラリの入口を 1 つの関数にする

- 優先: 中
- 観点: 目的と構成
- 状態: 未着手
- 根拠: `docs/spec.md` は「プロセス内に埋め込んで使える」ことを目的にする。だが `src/lib.rs` はモジュールを公開するだけで、JOIN 先の CSV を探して型を推定する処理は `src/main.rs` の `run` にある。使う側は同じ手順を書き写すしかない。実際に `tests/` でも 5 か所に写しがある(`integration_test.rs` に 3 つ、`join_names_test.rs` と `deep_expr_stack_test.rs` に 1 つずつ)
- 直し方: `src/lib.rs` に、入力パスと SQL を受けて `RecordBatch` の列を返す関数を置く。`main.rs` の JOIN 先の収集をそこへ移し、`main.rs` は引数と表示だけにする。`--explain` 用に、計画までを返す関数も分ける。エラー文は変えない
- 完了条件: `src/main.rs` から `infer_schema` の呼び出しが消え、`tests/` の 5 か所が新しい関数を使う。README に呼び出し例がある
- Issue: なし

### R5 空白や記号を含む列名を指定できるようにする

- 優先: 中
- 観点: 正しさとテスト
- 状態: 未着手
- 根拠: 列名に使えるのは、文字か `_` で始まり、文字・数字・`_` が続くものだけ(`src/sql/grammar.pest` の `ident`)。`unit price` や `2026_sales` という見出しの列は、`SELECT *` でしか出せない。`"..."` は構文エラーと決めてあり(#191)、意味は空いている
- 直し方: `"..."` を列名・別名として受ける。列は `表.列` という 1 本の文字列で持ち回り、`.` で切っている(`src/executor/mod.rs` の `tagged_hits` など)ので、最初は `.` を含む名前をエラーにする。表名への対応は、ファイル名の扱いが絡むので別の PR にする
- 完了条件: `SELECT "unit price" FROM t WHERE "unit price" > 1` が通るテストと、`"a.b"` が分かるエラーになるテストがある
- Issue: なし

### R6 手元と CI の Rust の版をそろえる

- 優先: 中
- 観点: 正しさとテスト
- 状態: 未着手
- 根拠: `rust-toolchain.toml` も `Cargo.toml` の `rust-version` も無い。CI は `stable` を入れ、2026-12-16 の実行では 1.100.1 だった。#156 では、手元の 1.94.1 で通ったテストが CI の 1.100 で落ち、確かめられずに止まった。`docs/tech-stack.md` は「1.78 以上」と書くが、`src/` は 1.82 で入った `is_none_or` と `repeat_n` を使うので、1.78 では作れない
- 直し方: `rust-toolchain.toml` で版を固定し、`.github/workflows/ci.yml` から同じ版を渡す(ログには `rust-version` という入力が見える。呼び先での受け方は未確認)。`Cargo.toml` に `rust-version` を書く。版を上げるのは専用の PR にする
- 完了条件: CI のログに出る版が `rust-toolchain.toml` と同じになる。版を上げる PR で深い式のテストが走る
- Issue: #156(原因の一部。固定する話は書かれていない)

### R7 速さの基準を 1 本測れるようにする

- 優先: 中
- 観点: 性能
- 状態: 未着手
- 根拠: `criterion` は `Cargo.toml` にあるが、`benches/` が無い。型の推定を速くする #237 は、受入条件に前後の計測を求めているのに、測る道具がリポに無い。入力は毎回 2 度読み、使わない列も型ごとに変換する(`src/executor/csv_scan.rs`)が、どこが遅いかは分からない
- 直し方: `benches/` に、決まった種で作る CSV(例: 10 万行)に対する 4 本を置く。型の推定だけ、絞り込み、`GROUP BY`、JOIN。結果の表を `docs/` に残す。CI の合否には使わない。並列化(Phase 6)はこの後に決める
- 完了条件: `cargo bench` で 4 本の時間が出て、最初の結果が文書にある。#237 の PR がこの数字を使っている
- Issue: #237(計測が要る側)、#159(`criterion` を残すかの判断)

### R8 計画時の文書を、今の実装に合わせる

- 優先: 中
- 観点: 文書
- 状態: 未着手
- 根拠: `docs/tech-stack.md` は arrow 53 と、直接の依存に無い `parquet`・`rayon` を載せる(実際の arrow は 60.2.0)。`docs/spec.md` は JOIN などを「やらないこと」に置いたまま。`docs/data-model.md` の `PhysicalPlan` の定義はコードに無い。`docs/implementation-guide.md` は、存在しない `src/sql/lexer.rs` を挙げる。README の段階は 4 つ、`docs/spec.md` は 6 つで、番号の意味が違う。README は `ON <式>` と書くが、受けるのは `列 = 列` だけ(`src/executor/join.rs` の `extract_eq_columns`)
- 直し方: 段階の表は README の 1 つにし、`docs/spec.md` からはリンクする。`docs/implementation-guide.md` は、残る計画(Parquet・並列)だけにする。型と計画の定義は写さず、`src/` の場所を示す。README の `ON` を `列 = 列` に直し、`FROM` の名前は入力ファイルと照合しないことも書く。Parquet を続けるなら Issue を 1 つ作る(計画中と書いてあるが、open の Issue は無い)
- 完了条件: `docs/` に `lexer.rs` が残らず、`docs/tech-stack.md` の一覧が `Cargo.toml` と一致する。段階の表が 1 か所だけにある
- Issue: #159(`src/planner/physical.rs` と `criterion` の扱い)

### R9 変更履歴を追いつかせ、最初の版を出すか決める

- 優先: 低
- 観点: 進み方
- 状態: 未着手
- 根拠: `CHANGELOG.md` に載る PR は #197 が最後。その後の `fix` の PR のうち、CI と依存を除く 14 本(#203〜#255)が無い。表示幅の上限や、大きな整数を文字列として扱う変更など、使う人に見えるものを含む。タグは 0 個で、版を出す仕組みの PR #177 は 2026-11-23 から下書きのまま。先に人の作業(最初の公開と設定)が要ると書いてある
- 直し方: まず 14 本を Unreleased に足す。次に、`0.1.0` を公開するかを人が決める。公開するなら #177 の手順を進め、しないなら #177 を閉じて、`CLAUDE.md` の「release-please が管理する予定」を消す
- 完了条件: #203〜#255 の利用者に見える修正が `CHANGELOG.md` にある。#177 がマージか close になっている
- Issue: なし(PR #177)
