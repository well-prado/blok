import { createRootRoute, createRoute, createRouter, redirect } from "@tanstack/react-router";
import { ConnectionsPage, type ConnectionsSearch } from "./connections/ConnectionsPage";
import { MapPage } from "./map/MapPage";
import { QueuePage } from "./queues/QueuePage";
import { QueuesPage } from "./queues/QueuesPage";
import { SchedulesPage } from "./queues/SchedulesPage";
import { StreamsPage } from "./queues/StreamsPage";
import { ComparePage } from "./runs/ComparePage";
import { RunsPage } from "./runs/RunsPage";
import { RunDoor, TracePage } from "./runs/TracePage";
import { readSearch } from "./runs/filters";
import { AddressesPage } from "./settings/AddressesPage";
import { KeysPage } from "./settings/KeysPage";
import { LanguagesPage } from "./settings/LanguagesPage";
import { RecordPage } from "./settings/RecordPage";
import { SettingsPage, type SettingsSearch } from "./settings/SettingsPage";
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

const connections = createRoute({
	getParentRoute: () => root,
	path: "/connections",
	validateSearch: (raw: Record<string, unknown>): ConnectionsSearch => ({ open: text(raw.open), new: raw.new === true || undefined }),
	component: () => <ConnectionsPage search={connections.useSearch()} />,
});

const settings = createRoute({
	getParentRoute: () => root,
	path: "/settings",
	validateSearch: (raw: Record<string, unknown>): SettingsSearch => ({ upgrade: raw.upgrade === true || undefined }),
	component: () => <SettingsPage search={settings.useSearch()} />,
});
const addresses = createRoute({ getParentRoute: () => root, path: "/settings/addresses", component: AddressesPage });
const languages = createRoute({ getParentRoute: () => root, path: "/settings/languages", component: LanguagesPage });
const keys = createRoute({ getParentRoute: () => root, path: "/settings/keys", component: KeysPage });
const record = createRoute({ getParentRoute: () => root, path: "/settings/record", component: RecordPage });

const queues = createRoute({ getParentRoute: () => root, path: "/queues", component: QueuesPage });
const streams = createRoute({ getParentRoute: () => root, path: "/streams", component: StreamsPage });
const schedules = createRoute({ getParentRoute: () => root, path: "/schedules", component: SchedulesPage });
const queue = createRoute({
	getParentRoute: () => root,
	path: "/queues/$name",
	validateSearch: (raw: Record<string, unknown>) => ({ letter: text(raw.letter) }),
	component: () => {
		const { name } = queue.useParams();
		return <QueuePage key={name} name={name} letter={queue.useSearch().letter} />;
	},
});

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
	routeTree: root.addChildren([home, map, runs, compare, run, trace, connections, queues, queue, streams, schedules, settings, addresses, languages, keys, record, workflow]),
	basepath: "/__blok/studio",
	defaultErrorComponent: Broken,
	defaultNotFoundComponent: Nowhere,
});

declare module "@tanstack/react-router" {
	interface Register {
		router: typeof router;
	}
}
