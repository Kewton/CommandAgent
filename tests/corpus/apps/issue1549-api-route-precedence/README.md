# Issue #1549: API route precedence

Source-only fixture from the recorded ToDo trial 01a2a4ae. The trial failed the
Next.js contract-wiring profile invariant because the API contract check picked
`src/app/api/todos/[id]/route.ts` for `POST /api/todos/reset` instead of the
static `src/app/api/todos/reset/route.ts` that Next.js serves.

Reduced from the recorded snapshot to what the route-precedence check needs:

- `src/app/api/todos/route.ts`: method exports `GET` and `POST` kept; bodies
  reduced to `Response.json({ items: [] })`.
- `src/app/api/todos/[id]/route.ts`: method exports `PATCH` and `DELETE` kept
  (no `POST`); bodies reduced to `Response.json({ items: [] })`.
- `src/app/api/todos/reset/route.ts`: method export `POST` kept; body reduced to
  `Response.json({ items: [] })`.
- `src/lib/client-store.ts`: reduced to the `"use client"` directive and the
  single `POST /api/todos/reset` call with its `Response.ok` guard that the
  check reads.
- `src/lib/types.ts`: kept verbatim from the recorded snapshot.
- `package.json`: host-authored minimal Next.js/React/TypeScript metadata
  required by the profile dependency check; no scripts or Tailwind/PostCSS
  dependencies.

Dropped from the snapshot: page, layout, CSS, Tailwind and PostCSS config,
store/server-store and the declaration file. The first version's
host-authored `tsconfig.json` is also dropped; the named invariant test passed
without it. The test in `tests/corpus_regression.rs` checks that the Next.js
invariant verifier accepts this app.
