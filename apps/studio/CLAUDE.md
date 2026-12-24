# Blok Studio

React 19 SPA for real-time workflow trace visualization. Built with Vite.

## Tech Stack

- React 19, TanStack Router, TanStack Query, TanStack Table
- @xyflow/react — workflow graph visualization
- Zustand — state management
- Tailwind CSS 4 — styling
- Recharts — metrics charts
- Lucide React — icons
- dagre — graph layout

## Commands

```bash
pnpm dev          # Vite dev server
pnpm build        # TypeScript check + Vite production build
pnpm test         # Vitest (Testing Library + jsdom)
pnpm test:dev     # Watch mode
```

## Data Flow

Studio connects to `/__blok/*` endpoints served natively by the Rust `blok-server`
(`blokctl dev --studio-dir apps/studio/dist`) or the legacy TypeScript runner:

```
blok-server (Rust Axum) → /__blok/health          → Studio health & engine metadata
                        → /__blok/workflows       → Workflow catalog + /__blok/workflows/:name
                        → /__blok/nodes           → Loaded NodeContract catalog
                        → /__blok/runs            → useRuns() hook (persisted via TraceStore / SQLite / Postgres)
                        → /__blok/runs/:id        → useRunDetail(id) + /__blok/runs/:id/spans + /replay
                                                    (/spans also returns `trace`: the run's whole W3C trace,
                                                     other BLOK runs and outside OTLP spans; lib/spanTree buildTraceTree)
                        → /__blok/metrics         → Aggregated run metrics
                        → /__blok/runtimes        → Pluggable host runtime readiness
                        → /__blok/api/edge        → Edge panel: routes, upstream health, certificates (blok.json "edge")
                        → /__blok/api/queues      → Queues page: depth, in flight, rate (traces), dead letters + retry (DispatchStore)
                        → /__blok/{saved-filters,webhooks,dashboards} → StudioMetadataStore CRUD
                        → /__blok/api/dashboards[/:name] → the app's dashboards/*.json (routes/dashboards_.$name.tsx, docs/guides/studio-dashboards.md)
                        → /__blok/api/metrics/query[_range], /__blok/api/logs/{search,count} → dashboard panels (lib/dashboard/api.ts)
```
                 → /__blok/runs/:id/stream → useGlobalStream() (SSE)
                 → /__blok/workflows    → useWorkflows() hook
                 → /__blok/metrics      → useMetrics() hook
```

## Key Types

```typescript
RunTrace { id, workflowName, status, startTime, endTime, nodes: NodeTrace[] }
NodeTrace { id, nodeName, nodeType, runtimeKind, status, inputs, outputs, error, depth, stepIndex }
```

`depth: 0` = top-level step, `depth: 1+` = nested inside flow node (if-else, loop)

## Testing

Uses `@testing-library/react` with jsdom. Test files alongside source as `*.test.ts` or `*.test.tsx`.
