# Rust・Go・TypeScript・Java の修飾名検索テスト

`59a1470` 時点の実装、検証資料、テストを照合した。後から追加した TypeScript のパッケージとパス解決の回帰テストも含む。対象は Tree-sitter による名前解決と Git のスナップショットを使った CLI 検索。対象言語のコンパイラは実行しない。各構文を小さな Git リポジトリで再現し、候補のファイル名と行番号まで比較する。

## 実行と読み方

```sh
cargo test --locked --test tree_sitter
cargo test --locked --test tree_sitter scope_cases
cargo test --locked --test tree_sitter known_gaps
cargo test --locked --example rust_scopes
```

- [既存の CLI テスト](../tests/tree_sitter.rs) は履歴、差分更新、GC、従来の単純名検索も検証する。[Rust の試作](../examples/rust_scopes.rs) では同一ファイル内での候補の一意性も検証する。
- [追加の CLI テスト](../tests/tree_sitter/scope_cases.rs) は通常 SQLite と `--zstd` の両方で実行する。`check(op, symbol, expected)` は期待する出力との完全一致を調べる。空の期待値は、同名の別定義やスコープ外の参照を返していないかの検証にも使う。
- `known_gaps` の付いた13テストに、20件の `gap(reason, op, symbol, current, desired)` がある。`current` は現在の実測出力、`desired` はその制約を解消した場合に期待する出力。通常の CI で **現在の挙動の再現** を検証する。テスト成功時も未解決の差は残っている。将来の機能候補も含み、すべてを現行仕様のバグとみなすものではない。
- 例えば `rust_known_gaps_receiver_inference_and_function_values` の `Job::new()` は Other を返す。v20 では15行目を Other に含め、Job から除外する。両方の検索結果を検証するので片側だけの修正も検出できる。
- 出力が変わると、テストは理由、検索語、圧縮の有無、改善後の期待値を表示して失敗する。改善したら該当の `gap` を `check` に移す。一部だけ改善した場合は、直った行を確認して `current` を更新し、残る差と理由を保つ。既知の差がなくなったケースはテスト名から `known_gaps` を外す。

## Rust

[v41 の要素型推論](rust-projections-v41.md) は `rust_borrow_index_and_standard_wrapper_receivers`、`rust_standard_wrappers_do_not_override_user_types`、`rust_projections_follow_the_declaring_module_and_revision`、`rust_projection_markers_stay_out_of_definition_and_macro_keys`、`rust_globs_do_not_guess_prelude_types` で検証する。

[スコープ解析](tree-sitter-scopes.md)・[モジュール解決](rust-scope-storage.md) と照合した。表のテスト名には `rust_` が付く。試作の3件を除く。

| 観点 | テスト名 | 確認内容 |
|---|---|---|
| 単純名 | `constant_values_and_c_enum_references`、`type_paths_and_function_values` | 定数、型注釈、ジェネリック、関数値、マクロ引数、文字列の除外 |
| 試作 | `modules_receivers_and_forward_references`、`shadowing_starts_after_initialization_and_ends_at_block_exit`、`ambiguous_and_unknown_targets_stay_unresolved` | 前方参照、束縛開始・終了、重複定義や未知の型を一意とみなさないこと |
| 字句スコープ | `qualified_calls_follow_scope_and_revision`、`lexical_paths_forward_calls_and_trait_boundaries` | self、Self、super、クロージャ、構造体リテラル、関連定数、trait 実装と固有メソッドの区別 |
| マクロ引数 | `macro_arguments_resolve_explicit_calls`、`two_part_queries_keep_external_modules_and_macro_imports` | 入れ子、別名、Self、外部モジュール、文字列・コメント・stringify!・マクロ定義の除外 |
| パス | `generic_receivers_and_nested_imports`、`imports_resolve_calls_within_the_selected_crate_and_revision` | 型引数を持つレシーバー、入れ子の use、別名、同じ blob を持つ別クレート |
| 同名候補 | `qualified_names_keep_ambiguous_suffixes_and_require_live_definitions`、`suffix_lookup_keeps_boundaries_and_merges_lines` | 末尾名の境界、複数定義、行の重複、定義削除 |
| 起点と履歴 | `modules_follow_manifest_and_revision_without_checkout`、`parent_changes_and_cfg_paths_survive_gc`、`cargo_targets_respect_discovery_flags_and_explicit_paths` | lib、bin、example、bench、build、検出無効化、mod.rs、path、cfg の複数候補、GC |
| 戻り値 | `local_return_chains_and_type_arguments` | 同一ファイルの関数・固有メソッド、Self、入れ子の型引数、明示的な型引数、await 前の出力型の除外 |
| 非同期の出力 | `async_outputs_require_exactly_one_await`、`async_signatures_follow_revision_without_caller_edits`、`async_generic_output_substitutes_before_projection_across_files` | 同期・非同期の差分、Self、型引数、await と ? の順序 |
| 型エイリアス | `aliases_follow_fixed_arguments_and_preserve_the_declaration`、`generic_aliases_reorder_slots_and_project_awaited_results`、`alias_only_edits_retarget_unchanged_awaited_calls` | 宣言とメソッド、型引数の並べ替え、別名のみの変更 |
| 別名の境界 | `ambiguous_recursive_aliases_do_not_escape_their_module`、`generic_aliases_respect_shadowing_and_explicit_arguments`、`aliases_share_nominal_methods_but_keep_distinct_calls`、`alias_impl_remains_visible_to_callers_using_its_declared_name` | 循環、衝突、別名ごとの参照、マクロ引数、別名上の impl |
| 既知の差 | `known_gaps_receiver_inference_and_function_values` | new の戻り値を検証。未対応は Deref、関数値 |
| 同名型の分離 | `trait_method_on_unrelated_standard_type`、`short_queries_isolate_fixture_only_definitions`、`fixture_filter_rechecks_definition_paths_on_revision_change` | 標準型、テスト専用定義、移動と履歴 |
| パターン分解 | `nested_pattern_projections_preserve_positions_and_scope`、`tuple_return_projection_across_modules`、`constructor_patterns_and_for_bindings_are_branch_local` | タプル、Some、Ok、Err、条件とループ内の有効範囲 |
| クロージャ | `local_callback_signatures_substitute_receiver_types`、`closure_adapters_project_elements_and_shadow_outer_types`、`weak_handle_callback_and_cloned_handle`、`unrelated_closures_and_pattern_variants_do_not_guess` | 関数宣言、標準コンテナ、GPUI、同名の引数と独自型 |
| 変換 | `conversion_signatures_keep_ambiguous_definitions_separate`、`conversion_does_not_override_an_inherent_return`、`conversion_only_delta_rechecks_bare_receivers` | 同じ型を返す変換、固有メソッド優先、差分 |
| 再公開 | `exports_alias_glob_visibility_and_precedence`、`glob_exports_bound_cycles_and_depth`、`export_only_delta_updates_aliases_without_reparsing_callers` | 公開名、循環、競合、可視性、別名のみの変更 |
| 既知の差 | `known_gaps_globs_reexports_and_macro_expansion`、`known_gaps_cfg_attr_and_include` | 通常のワイルドカードインポート、マクロ、cfg_attr、include! |
| trait 実装 | `trait_methods_require_unique_local_owners_and_prefer_inherent`、`local_extension_trait_on_imported_type` | 固有メソッド優先、競合、外部型の拡張 |
| 別ファイルのファクトリ | `identity_factories_across_packages_and_module_exports`、`identity_factory_fallback_rejects_conflicts_and_unrelated_paths` | 同じ型を返す関連関数、別パッケージ、競合 |
| 既知の差 | `trait_dispatch_and_known_gap_cross_file_super` | 別ファイルからの super |

## Go

[Go のパッケージ・レシーバー別検索](go-scopes.md) と照合した。テスト名には `go_` が付く。

| 観点 | テスト名 | 確認内容 |
|---|---|---|
| 名前解決 | `packages_receivers_and_shadowing` | 同名パッケージ、明示的な別名、ポインター、ジェネリック、new、型不明の局所変数 |
| 履歴 | `module_paths_follow_snapshots_and_interface_receivers` | 入れ子の go.mod、同じ blob、module 行だけの変更、GC と過去リビジョン |
| パス | `vendor_copies_range_and_initializer_scope`、`no_manifest_relative_paths_and_ambiguous_short_names` | vendor、go.mod なし、パッケージ名と型名の衝突、変数コピー、複数の短い変数宣言 |
| スコープ | `control_flow_shadows_and_restores_receivers` | if、range、関数リテラル、switch、組み込み new の遮蔽、単純名での検索 |
| 戻り値 | `local_return_chains_and_type_arguments` | 同一ファイルの関数・メソッド、ポインタ、名前付き戻り値、型引数、複数戻り値を単独の値として使うケースの除外 |
| 戻り値と履歴 | `result_positions_imports_and_field_chains`、`result_type_arguments_keep_caller_and_declaration_packages`、`dot_imported_result_and_ambiguous_candidates`、`imported_result_tracks_declaration_only_changes` | 戻り値位置、宣言元と呼び出し元の型引数、ドット import、宣言だけを変えた差分と GC |
| 埋め込み | `promoted_methods_ambiguity_cycles_and_overrides`、`qualified_direct_methods_keep_competing_parents_and_same_named_types_separate`、`promoted_field_and_interface_result`、`deep_diamond_does_not_select_a_shared_ancestor` | 直接宣言、深さ、経路の競合、循環、昇格したフィールドとインターフェース |
| 型別名 | `file_alias_templates_and_shadowing` | 前方参照、別名の連鎖、ジェネリックなコンテナ、循環、型引数とブロック内の隠蔽 |
| 既知の差 | `known_gaps_receivers_fields_embedding_and_aliases` | メソッド値（同一ファイルの型エイリアス、埋め込みとフィールドは解決済み） |
| 既知の差 | `known_gaps_import_names_and_build_constraints` | 末尾とパッケージ名の不一致、ビルドタグ |
| 呼び出し列の再利用 | `repeated_chains_keep_package_file_and_generic_contexts_separate` | 異なるドット import、同名の型引数、複数ファイルの検索位置 |
| 埋め込み型と変数の初期化 | `embedded_dot_imports_follow_the_declaration_for_calls_and_results`、`imported_package_variables_follow_initializers_and_stop_at_cycles`、`initializer_follows_changes_to_the_imported_factory_only` | 昇格メソッド、別パッケージの変数、循環、シャドーイング、戻り値の変更と履歴 |
| ドット import と関数型 | `dot_imports_resolve_direct_calls_and_receiver_chains_per_file`、`named_and_returned_functions_select_the_right_result_slot`、`dot_imported_factory_tracks_signature_only_changes` | 曖昧な名前、隠蔽、連続呼び出し、複数戻り値、宣言変更と履歴 |
| 添字・range | `index_range_and_comma_ok_keep_key_value_and_bool_distinct`、`named_collection_shapes_and_imported_results`、`collection_shadowing_and_generic_calls`、`named_collection_changes_follow_snapshots_and_gc` | 配列、スライス、マップ、キーと値、名前付き型、スコープ、宣言変更時の差分と GC |
| 既知の差 | `known_gaps_workspace_replacement_and_range_elements` | go.work の replace（range の要素型は解決済み） |

## TypeScript

[TypeScript の修飾名検索](typescript-scopes.md) と照合した。テスト名には `typescript_` が付く。

| 観点 | テスト名 | 確認内容 |
|---|---|---|
| スコープ | `scopes_and_relative_imports`、`namespace_this_satisfies_and_shadowing` | TSX、型注釈、型専用・別名・namespace import、private、引数プロパティ、export namespace、this、satisfies、非 null 表明、catch とコールバック |
| モジュール | `default_import_and_moved_caller_follow_history`、`module_extensions_and_explicit_reexport_precedence` | index.ts、default、.mjs/.mts、.cjs/.cts、明示的再公開の優先、移動後の相対パス、差分更新と GC |
| 継承と再公開 | `barrels_inheritance_and_overrides`、`star_excludes_default_and_preserves_explicit_default_alias` | 循環、名前衝突、別名、default の除外、多段継承、super、オーバーライド、interface 継承 |
| 戻り値 | `explicit_returns_follow_the_declaring_revision` | 関数・メソッドの型、as、呼び出し元を変更せずに宣言だけ変更 |
| パッケージと別名 | `package_exports_and_local_aliases`、`tsconfig_extends_and_ordered_paths` | exports のルート・サブパス・条件、パッケージをまたぐ継承と再公開、JSONC、extends、baseUrl、paths の優先順位 |
| 設定の境界と履歴 | `workspace_duplicates_cycles_and_path_boundaries`、`workspace_resolution_follows_config_only_deltas` | 同名パッケージ、循環設定、パッケージ外への逸脱、設定だけの差分、過去リビジョンと GC |
| 既知の差 | `known_gaps_inferred_generic_async_and_chained_returns` | 暗黙の戻り値、実引数からの型推論、関数値 |
| 戻り値の連鎖 | `chains_await_and_collections`、`chain_boundaries_and_overrides` | await、コンテナ、8段の上限、同名型、オーバーライド |
| 型引数 | `reexported_return`、`generic_origins_and_inherited_returns`、`deferred_generic_changes_follow_snapshots` | 再公開、継承、型引数の順序と宣言元、差分更新と GC |
| 既知の差 | `known_gaps_inherited_results_and_anonymous_default` | 継承経由の戻り値を検証。匿名 default クラスが未解決 |
| 既知の差 | `known_gaps_overload_selection_and_mixins`、`known_gaps_unexported_namespace_and_static_instance_collision` | オーバーロードの誤検出、Mixin、非公開 namespace。static とインスタンスの同名候補が混在する挙動も確認 |

## Java

| 対象 | テスト（java_ を省略） | 確認する内容 |
|---|---|---|
| 型と import | `package_imports_receivers_and_shadowing` | 完全修飾名、同名型、static import、フィールド、引数、局所変数、var、メソッド参照、オーバーロード |
| 宣言 | `records_nested_types_constants_and_annotations` | record、入れ子、enum、フィールド、アノテーション |
| 履歴 | `import_changes_follow_snapshots` | import 変更前後のコミットを往復 |
| 継承 | `inheritance_overrides_and_cycles` | 多段継承、インターフェース、オーバーライド、super、循環 |
| 戻り値 | `constructor_references_and_factories`、`static_import_record_and_sibling_boundaries` | 匿名クラス、コンストラクタ参照、静的ファクトリ、record、兄弟クラスとの分離 |
| 宣言だけの変更 | `return_types_and_inheritance_follow_declaration_only_changes` | 呼び出し側を再解析せず継承と戻り値の変更に追従、var、差分更新、GC |
| メソッドチェーン | `builders_and_bounded_chains`、`jdk_containers_and_returned_generics` | Builder、8 段と 9 段、var、Map.Entry、List、Optional、Iterator、入れ子の型引数、同名の独自クラスとワイルドカードの除外 |
| ジェネリクス | `generic_returns_and_known_gaps_method_scope` | 複数引数、record、入れ子、raw 型とワイルドカード、メソッド型変数による隠蔽と推論の制約 |
| 継承時の型引数 | `generic_inheritance_remaps_slots_and_stops_at_overrides`、`generic_self_typed_builder_and_recursive_parent` | 型引数の順序変更、インターフェース経由、super、オーバーライド、自己参照する型境界、循環の打ち切り |
| Java v40 | `java_concurrent_wrappers_require_known_types_and_arity`、`java_cast_and_array_receivers_keep_elements_separate`、`java_array_and_future_results_follow_parent_only_changes`、`java_known_gaps_array_dimensions_and_creation` | 並行処理の標準型、同名型、引数個数、キャスト、添字操作、継承した要素型、親だけの履歴変更、GC、多次元配列などの未対応例 |
| Java v39 | `java_overloads_filter_individual_calls_with_missing_external_parent`、`java_overloads_keep_boxing_widening_and_unknown_parameters`、`java_overloads_recheck_unchanged_calls_after_parent_edits` | 引数個数、リテラル、可変長引数、ボクシング、同一行の複数候補、親だけの変更と GC、変数の型による除外は未対応 |
| Java v37 | `java_lambda_argument_slots_respect_arity_and_ambiguity`、`java_inherited_sam_rejects_default_overrides_multiple_parents_and_cycles`、`java_inherited_sam_tracks_parent_only_changes` | 複数のラムダ、引数位置、曖昧なオーバーロード、可変長引数の除外、単一継承・型引数・default・循環、親だけの履歴変更 |
| Java v36 | `java_receiver_chain_limit_keeps_simple_names`、`java_argument_lambdas_resolve_casts_and_reject_ambiguous_overloads`、`java_lambda_parameter_types_follow_the_selected_revision` | 32段と33段の境界、単純名、キャスト、継承、引数数と位置、曖昧な候補、入れ子、宣言だけの履歴変更 |
| Java v35 | `java_static_fields_enum_constants_and_imports_respect_shadowing`、`java_mixed_field_chains_follow_generic_types_across_snapshots`、`java_field_receivers_keep_external_imports_and_super_distinct` | static フィールド、enum、static import、同名変数、継承した型引数、履歴差分、外部型と同名の型 |
| Java v34 | `java_nested_builders_resolve_bounds_and_prefer_concrete_arguments`、`java_lambda_targets_from_returns_fields_and_locals`、`java_lambda_and_bound_signatures_follow_snapshot_changes` | 同名の入れ子型、再帰境界、具体型の優先、複数引数・曖昧なラムダ、宣言だけの履歴変更 |
| Java v33 | `java_enclosing_members_respect_shadowing_and_static_boundaries`、`java_inherited_fields_bind_generic_arguments_across_revisions`、`java_inherited_overloads_use_arity_literals_and_varargs` | 外側の宣言、継承フィールドの型引数と履歴、引数個数・リテラル・可変長引数 |
| 既知の差 | `known_gaps_ambiguous_overloads` | 非リテラル引数で同名メソッドの戻り値が異なるときの推論抑制 |

## 言語をまたぐ境界と未検証範囲

`typed_interface_calls_stay_on_the_declared_interface` では Go・TypeScript・Java のインターフェース経由の呼び出しが宣言側に残り、具象型の検索に混入しないことを確認する。同じリポジトリで Go・TypeScript・Python・Java の `Job.Run` が合流し、パッケージや定義ファイル指定で分離できることも検証する。

今回の対象は過去の実装と資料に登場した主要な構文の代表例。コンパイラとの全件照合、外部依存のバージョン選択、生成コード、すべてのビルド設定や構文の組み合わせ、再帰深度の上限、実リポジトリの性能値はこのテスト群では検証していない。

## Python の戻り値と型引数

`python_return_chains_across_modules` は別モジュールの宣言、await、添字、反復、8段の上限を検証する。`python_generic_returns_keep_argument_origins` は Generic、クラスの型パラメーター、同名型、親の型引数の並べ替えを扱う。宣言だけの変更と過去の検索は `python_return_types_self_and_await_follow_revision` で検証する。

## v22 のファイル間解決

- `rust_parent_glob_respects_shadowing_and_macro_arguments` は親の宣言、子の同名定義、マクロ引数、stringify の除外を検証する。
- `go_cross_file_returns_are_package_local` は同名パッケージ、外部テストパッケージ、型引数を扱う。
- `rust_cross_file_returns_follow_crate_and_type_arguments` は別名、super、crate、型引数、別クレートの除外を検証する。
- `cross_file_results_follow_declaration_only_deltas` は両言語で宣言ファイルだけを変更し、差分更新と GC 後の旧コミットを検証する。

## v42 の TS・JS・Python

`cargo test projection_` でコールバックの引数位置・明示型・JSDoc、Mapping.get の既定値、cast の別名と隠蔽を確認する。別ファイルの戻り値だけが変わるケースは通常・zstd の双方で旧リビジョンおよび GC 後も検証する。[評価と制限](cross-language-v42.md)も参照。

## v48 の共通化

[JS・TS の定数とフィールド、JS・TS・Python の Union 型の対応範囲と回帰テスト](cross-language-v48.md)を参照。
