import { createRootRoute, createRoute, createRouter, redirect } from "@tanstack/react-router";
import { BlocksPage, readBlocksSearch } from "./blocks/BlocksPage";
import { NodePage } from "./blocks/NodePage";
import { EditNodePage } from "./blocks/EditNodePage";
import { NewNodePage } from "./blocks/NewNodePage";
import { TemplatesPage } from "./blocks/TemplatesPage";
import { AlertsPage } from "./boards/AlertsPage";
import { BoardsPage } from "./boards/BoardsPage";
import { LogsPage } from "./boards/LogsPage";
import { readBoardSearch, readLogSearch } from "./boards/search";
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
		view: raw.view === "runs" ? "runs" : undefined,
		run: text(raw.run),
		block: text(raw.block),
		code: raw.code === true || undefined,
	}),
	component: () => {
		const id = workflow.useParams()._splat ?? "";
		return <WorkflowPage key={id} id={id} search={workflow.useSearch()} />;
	},
});

const blocks = createRoute({
	getParentRoute: () => root,
	path: "/blocks",
	validateSearch: readBlocksSearch,
	component: () => <BlocksPage search={blocks.useSearch()} />,
});

const block = createRoute({
	getParentRoute: () => root,
	path: "/blocks/node/$",
	component: () => {
		const id = block.useParams()._splat ?? "";
		return <NodePage key={id} id={id} />;
	},
});

const panels = createRoute({ getParentRoute: () => root, path: "/panels", validateSearch: readBoardSearch, component: () => <BoardsPage search={panels.useSearch()} /> });
const logs = createRoute({ getParentRoute: () => root, path: "/panels/logs", validateSearch: readLogSearch, component: () => <LogsPage search={logs.useSearch()} /> });
const alerts = createRoute({ getParentRoute: () => root, path: "/panels/alerts", component: AlertsPage });

const templates = createRoute({
	getParentRoute: () => root,
	path: "/blocks/templates",
	validateSearch: (raw: Record<string, unknown>): { q?: string } => ({ q: text(raw.q) }),
	component: () => <TemplatesPage words={templates.useSearch().q ?? ""} />,
});
const newBlock = createRoute({ getParentRoute: () => root, path: "/blocks/new", component: NewNodePage });
const editBlock = createRoute({
	getParentRoute: () => root,
	path: "/blocks/edit/$",
	component: () => {
		const id = editBlock.useParams()._splat ?? "";
		return <EditNodePage key={id} id={id} />;
	},
});

export const router = createRouter({
	routeTree: root.addChildren([home, map, runs, compare, run, trace, workflow, blocks, block, templates, newBlock, editBlock, panels, logs, alerts]),
	basepath: "/__blok/studio",
	defaultErrorComponent: Broken,
	defaultNotFoundComponent: Nowhere,
});

declare module "@tanstack/react-router" {
	interface Register {
		router: typeof router;
	}
}
