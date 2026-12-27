import { createRootRoute, createRoute, createRouter, redirect } from "@tanstack/react-router";
import { MapPage } from "./map/MapPage";
import { ComparePage } from "./runs/ComparePage";
import { RunsPage } from "./runs/RunsPage";
import { RunDoor, TracePage } from "./runs/TracePage";
import { readSearch } from "./runs/filters";
import { Broken, Nowhere } from "./shell/Page";
import { Shell } from "./shell/Shell";
import { WorkflowPage, type WorkflowSearch } from "./workflow/WorkflowPage";

const root = createRootRoute({ component: Shell, notFoundComponent: Nowhere, errorComponent: Broken });

const home = createRoute({
	getParentRoute: () => root,
	path: "/",
	beforeLoad: () => {
		throw redirect({ to: "/map", replace: true });
	},
});

const map = createRoute({ getParentRoute: () => root, path: "/map", component: MapPage });

const runs = createRoute({
	getParentRoute: () => root,
	path: "/runs",
	validateSearch: readSearch,
	component: () => <RunsPage search={runs.useSearch()} />,
});

const text = (value: unknown) => (typeof value === "string" && value ? value : undefined);

const compare = createRoute({
	getParentRoute: () => root,
	path: "/runs/compare",
	validateSearch: (raw: Record<string, unknown>) => ({ a: String(raw.a ?? ""), b: String(raw.b ?? "") }),
	component: () => <ComparePage {...compare.useSearch()} />,
});

const run = createRoute({ getParentRoute: () => root, path: "/runs/$id", component: () => <RunDoor id={run.useParams().id} /> });
const trace = createRoute({ getParentRoute: () => root, path: "/runs/$id/trace", component: () => <TracePage id={trace.useParams().id} /> });

const workflow = createRoute({
	getParentRoute: () => root,
	path: "/w/$",
	validateSearch: (raw: Record<string, unknown>): WorkflowSearch => ({
		view: raw.view === "runs" || raw.view === "tests" ? raw.view : undefined,
		run: text(raw.run),
		block: text(raw.block),
		code: raw.code === true || undefined,
		case: text(raw.case),
		try: raw.try === true || undefined,
	}),
	component: () => {
		const id = workflow.useParams()._splat ?? "";
		return <WorkflowPage key={id} id={id} search={workflow.useSearch()} />;
	},
});

export const router = createRouter({
	routeTree: root.addChildren([home, map, runs, compare, run, trace, workflow]),
	basepath: "/__blok/studio",
	defaultErrorComponent: Broken,
	defaultNotFoundComponent: Nowhere,
});

declare module "@tanstack/react-router" {
	interface Register {
		router: typeof router;
	}
}
