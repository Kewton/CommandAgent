# Issue #1549: API route precedence

Source-only fixture from the recorded ToDo trial 01a2a4ae. The trial failed the
Next.js contract-wiring profile invariant because the API contract check picked
`src/app/api/todos/[id]/route.ts` for `POST /api/todos/reset` instead of the
static `src/app/api/todos/reset/route.ts` that Next.js serves.

`src/app/api/todos/reset/route.ts` exports `POST`; `src/app/api/todos/[id]/route.ts`
exports only `PATCH` and `DELETE`. The recorded snapshot is kept verbatim; the
host-authored `package.json` and `tsconfig.json` supply the project metadata the
snapshot omits.

The regression test in `tests/corpus_regression.rs` checks that the Next.js
invariant verifier now accepts this app.
