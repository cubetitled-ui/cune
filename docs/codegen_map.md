# Map of `compiler/src/llvm_codegen/` (10 submodules, ~15.3k lines total)

`compiler/src/llvm_codegen.rs` was split into cohesive submodules under `compiler/src/llvm_codegen/`. Use `rg -n` inside the target module before reading a narrow `StartLine`..`EndLine` window. Do not read files linearly.

## Submodules

| File | Lines | What lives here |
|---|---:|---|
| `mod.rs` | 1769 | `enum LTy`, `LocalSlot`, `RT_DECLS` (runtime `declare` block, `cune_str_lines*`, math intrinsics), `LlvmCodegen`, `new`, IR/env/TBAA helpers, map fusion, borrow analysis, `emit_program`, `hoist_allocas_to_entry`. |
| `classes.rs` | 845 | `emit_enum_helpers`, `compute_class_needs_gc`, `emit_class_hooks`, `emit_class_debug`, `emit_class_ctor`, `emit_default_value`, `collect_defers`. |
| `functions.rs` | 649 | `emit_extern_fn`, `emit_fn`, `emit_run_defers`, RC/retain/release helpers, `emit_exit_guards_down_to`. |
| `stmts.rs` | 2961 | `emit_stmt` (incl. `Stmt::ForIn` and streaming `lines()` fast path), `load_slot`, `emit_return`, `emit_fail_msg`, len/ASCII hoisting, `emit_bin_val`. |
| `exprs.rs` | 1525 | `emit_expr`, `emit_or_expr`. |
| `closures.rs` | 1116 | Lambda/closure lowering, capture store/release, `emit_try_expr`, `emit_arr_hof_closure`, `emit_arr_reduce`. |
| `calls.rs` | 2623 | `is_owned_temp_arg_ty`, `emit_closure_call`, `emit_call` (methods, builtins, `lines`/`split`/`trim`/`math.*`). |
| `serde.rs` | 1028 | JSON / TOML / CSV read/write helper codegen. |
| `types.rs` | 368 | `infer_raw_lty`, `infer_call_raw_lty`, `infer_lty`. |
| `analysis.rs` | 2408 | `can_reset_str_pool_in_loop`, `expr_str_pool_safe`, concurrency analysis, `lines`/`split` scratch (`scratch_parts_do_not_escape`), `compute_grow_str_vars`, bounds-check elision (BCE), misc helpers. |

## Quick `rg` Commands

- Runtime declarations: `rg -n '^declare .+@cune_' compiler/src/llvm_codegen/mod.rs`
- Method lowering in `emit_call`: `rg -n '"lines"|"split"|"parseInt"' compiler/src/llvm_codegen/calls.rs`
- `ForIn` / loop lowering: `rg -n 'Stmt::ForIn|li_cond|fa_cond' compiler/src/llvm_codegen/stmts.rs`
- Pool/escape analysis: `rg -n 'fn (can_reset_str_pool|expr_str_pool_safe|scratch_parts_do_not_escape)' compiler/src/llvm_codegen/analysis.rs`
- `runtime/src/lib.rs` externs: `rg -n 'pub extern "C" fn cune_str_' runtime/src/lib.rs`
