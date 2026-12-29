# Memory model

Status: working model for cune v1. The normative language surface is in
[`CUNE_LANGUAGE.md`](CUNE_LANGUAGE.md); this document records the ownership
invariants and the checks that support them.

## Short version

cune uses reference counting for ordinary heap objects and a local incremental
cycle collector for reference cycles. There is no global stop-the-world
collection and no tracing of the program stack.

- values are copied between tasks;
- mutable objects belong to one task;
- arrays, sets and maps are reference collections and participate in the
  ownership graph;
- cycles are broken by the cycle collector when they become unreachable.

## Object header

Every heap object starts with a 24-byte header:

| Field | Meaning |
| :--- | :--- |
| `rc` | total number of strong references |
| `icnt_flags` | incoming edges from fields/collections plus flags |
| `slot` | index in the collector slot table |
| `desc` | pointer to `CuneTypeDesc` (`visit`, `drop`, `is_sendable`, `needs_gc`, `obj_size`) |

For a class instance:

- `rc` counts all strong references, including external roots and references
  stored in other objects and collections.
- `icnt` counts strong references that are stored inside tracked heap objects
  (class fields, arrays, sets and maps that can be part of the ownership graph).
- a reference from outside the object graph adds to `rc` but not to `icnt`.

A class that cannot participate in a cycle, and does not lead to one, gets
`needs_gc = false` (`FLAG_NO_GC`). Such objects are released immediately when
`rc` reaches zero. Other objects are registered in the task's collector slot
table.

## Roots and collection

The local collector runs inside one task. Its roots are:

- objects with `rc > icnt` (there is at least one reference from outside the
  tracked object graph);
- elements of collections that have an owner outside class fields.

The collector marks everything reachable from roots, then frees unreachable
objects by calling their generated `drop` function. `drop` releases collections
and decrements children's `icnt` and `rc`. Freed slab slots are reused.

This gives local pauses and per-task ownership. It does not promise a hard
real-time pause bound.

## Collections

- arrays, sets and maps are reference collections: assigning the variable or
  passing it to a function shares the same collection;
- an element stored in a tracked collection is an incoming edge for `icnt`;
- iterating a collection while mutating it is guarded by the compiler and/or
  runtime checks;
- temporary owners of a collection (`obj_cols`) are counted as roots while the
  collection is being inspected or formatted.

## Strings

Strings live in a per-thread bump arena. Temporary strings are reset around the
known pure operations (`print`, `eprint`, `assert`, `io.*`) and in loops where
the compiler has proven that strings do not escape. Otherwise a temporary
string may live until the end of the thread. Long-lived text should be kept in
a value that outlives the loop; large files should be streamed with
`fs.forEachLine`.

## Tasks and channels

Tasks own their objects. Values can cross a task boundary only when their type
is sendable: deeply immutable classes and value types. Mutable `class` values,
`File`, closures and mutable collections cannot be sent. `Channel` is the
explicit handoff mechanism between tasks.

## Invariants we check

The intended invariants are:

1. An object is not freed while `rc > 0`.
2. `icnt` counts only incoming references from tracked object/collection slots;
   unlinking a field or collection element decrements exactly once.
3. A cycle that becomes unreachable is reclaimed by a local sweep, including
   cycles that pass through arrays, sets and maps.
4. Objects with `needs_gc = false` never belong to a cycle.
5. Collection elements, temporary collection owners and class fields are
   unlinked before the owner is freed.
6. A task shutdown releases its collections and drops its task heap.

## What is verified now

Run from the repository root:

```bash
CARGO_PROFILE_RELEASE_OPT_LEVEL=1 cargo test \
  --manifest-path compiler/Cargo.toml --release -j 1
```

The test suite covers, among others:

- RC and cycle collection for class cycles;
- cycles through arrays, sets and maps;
- external children of a cycle (a cycle must not keep a reachable child alive
  forever, and must not free a live child);
- heap slot churn and `gc.live()` returning to the baseline;
- task shutdown dropping collections and cyclic objects;
- sending immutable classes across channels under TSan;
- `e2e_memory_graph_stress_asan`: 250 iterations of cyclic objects with
  `next`, `[Node]`, `{str}` and `[str: str]` fields, followed by `gc.sweep()`
  and a check that `gc.live()` returns to the baseline.

## Open gaps

- There is no formal machine-checked proof of the collector yet.
- Random/property-based fuzzing of the object graph is not a separate long-running
  target; the current test is a deterministic stress scenario.
- Pause bounds under very large cyclic heaps are not measured as a hard
  real-time contract.
