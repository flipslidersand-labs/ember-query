# CLAUDE.md

Rust 製の小さなベクトル化 SQL エンジン(CSV 入力)。構造は [docs/design.md](docs/design.md)、仕様は [README](README.md)。

## コマンド

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test                      # 単体 + tests/ の E2E
cargo run -- --input tests/fixtures/orders.csv --sql "SELECT region, COUNT(*) FROM orders GROUP BY region"
```

CI は qa-workflows の reusable(`.github/workflows/ci.yml`)・`audit.yml`(cargo audit)・`gitleaks.yml`。

## 罠

- **パーサの再帰はスタックに余裕が無い**: `src/sql/parser.rs` の式深さ上限(`MAX_EXPR_DEPTH` = 500)は、2MB スレッドで約 795 項で overflow、余裕は約 1.6 倍(PR #169)。再帰 1 段あたりのフレームを増やすと、CI の計装ビルド(`cargo llvm-cov`)で `moderate_nesting_still_parses` が abort しうる(#156 の試行)。ローカルの rustc では再現しないことがあるので、パーサ変更は CI で確認する。
- `src/executor/sort.rs` は同値行の順序を保つため安定ソート(`sort_by`)を使う。arrow の `lexsort_to_indices` は同値行の順序が変わるので使わない(#136)。
- エラー文言はテストが検査している。変えるときはテストも合わせる。
- 端末に出す文字列(セル・列名・エラー・`--explain`)は `display::escape_control` を通す。
- JOIN 先は `<表名>.csv`(入力と同じディレクトリ)。表名は NFC 正規化しない。
- `src/planner/physical.rs` と `criterion` は Phase 6 の予定として文書にあるため、未使用でも消さない(#159 で保留判断)。

## 規約

- コミット: Conventional Commits(`feat(scope): 件名`)。Issue は footer の `Closes #N` / `Refs #N`。
- `CHANGELOG.md` は release-please(#177)が管理する予定。手で書くときは Unreleased に追記する。
