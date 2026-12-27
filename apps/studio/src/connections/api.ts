import { useAbout } from "@/api/hooks";
import { HOME } from "@/lib/here";
import { hasPlace } from "@/shell/areas";
import { queryOptions, useMutation, useQueries, useQuery, useQueryClient } from "@tanstack/react-query";
import { useMemo } from "react";
import { type ApiError, idPath, v1 } from "@/api/client";

export type ConnectionState = "ok" | "missing" | "refused" | "unreadable" | "not_connected" | "reconnect" | "failing" | "expiring" | "expired";

/** A field a connection asks for. It never says what the field holds. */
export interface Asked {
	name: string;
	about: string | null;
	optional: boolean;
	secret: boolean;
	/** Null when this Studio cannot know. */
	given: boolean | null;
}

export interface Connection {
	name: string;
	kind: "fields" | "account";
	source: "env" | "db" | "cloud" | null;
	state: ConnectionState;
	stateSinceAtMs: number | null;
	provider: string | null;
	asks: Asked[];
	usedBy: string[];
	refused: { sinceAtMs: number; code: string; stopped: { workflow: string; step: string; runId: string | null }[] } | null;
	budget: { limit: number; perMs: number; used: number; resetAtMs: number } | null;
	canTest: boolean;
	/** Of an account: whose it is, and what went wrong with it. */
	account?: string | null;
	error?: string | null;
	expiresAtMs?: number | null;
	renewsItself?: boolean;
	missingScopes?: string[];
}

export interface Connections {
	connections: Connection[];
	store: "env" | "db" | "cloud";
	can: { write: boolean; connect: boolean };
}

export interface Tested {
	ok: boolean;
	tookMs: number;
	error: { code: string; message: string } | null;
}

export interface TestAsk {
	inputs?: Record<string, string>;
	confirm?: boolean;
}

export interface Written {
	fields: Record<string, string>;
	keep: string[];
}

const connections = () => queryOptions({ queryKey: ["connections"], queryFn: () => v1<Connections>("/connections"), refetchInterval: 10_000 });
export const useConnections = () => useQuery(connections());
/** The connections that keep a workflow from running, for the sidebar. */
export const useBroken = () => {
	const about = useAbout().data;
	const enabled = !!about && hasPlace(about, "/connections");
	const all = useQuery({ ...connections(), refetchInterval: 30_000, enabled }).data?.connections ?? [];
	return all.filter((one) => one.usedBy.length > 0 && !["ok", "failing", "expiring"].includes(one.state)).length;
};

const at = (name: string) => `/connections/${encodeURIComponent(name)}`;
export const connectionAt = at;
/** Where the person lands after signing in at the service. */
export const backTo = (name: string) => `${HOME}/connections?open=${encodeURIComponent(name)}`;

function useChange<Given, Answer>(ask: (given: Given) => Promise<Answer>) {
	const cache = useQueryClient();
	return useMutation<Answer, ApiError, Given>({ mutationFn: ask, onSettled: () => cache.invalidateQueries({ queryKey: ["connections"] }) });
}

export const useWrite = () => useChange(({ name, ...value }: Written & { name: string }) => v1(at(name), { method: "PUT", body: value }));
export const useTest = (name: string) => useChange((ask: TestAsk) => v1<Tested>(`${at(name)}/test`, { method: "POST", body: ask }));
/** The person was told which workflows stop, so this does not ask again. */
export const useRemove = (name: string) => useChange(() => v1(at(name), { method: "DELETE", query: { force: true } }));
export const useDisconnect = (name: string) => useChange(() => v1(`${at(name)}/disconnect`, { method: "POST" }));
/** `url` is where the person signs in; none when the service needs nobody. */
export const useConnect = (name: string) => useChange((returnTo: string) => v1<{ url: string | null }>(`${at(name)}/connect`, { method: "POST", body: { returnTo } }));

interface Found {
	nodes: { id: string; category?: string; source: { kind: string; name?: string }; connections: { provider: string }[] }[];
	catalog: "loading" | "ready" | "unreachable" | "off";
}

/** Something a node of the catalog or of the project signs in to. */
export interface Service {
	name: string;
	provider: string;
	category?: string;
	/** A node that takes its connection: it says which fields that has. */
	node: string;
}

/** The services of a page of nodes, each once, in the order they came. */
export function servicesOf(found: Found["nodes"]): Service[] {
	const services = new Map<string, Service>();
	for (const node of found) {
		const provider = node.connections[0]?.provider;
		if (!provider || provider === "secret") continue;
		const name = (node.source.kind === "catalog" && node.source.name) || provider;
		if (!services.has(name)) services.set(name, { name, provider, category: node.category, node: node.id });
	}
	return [...services.values()];
}

const nodes = (q: string, limit: number) =>
	queryOptions({
		queryKey: ["nodes", "services", q],
		queryFn: () => v1<Found>("/nodes", { query: { q, from: "catalog,project", limit } }),
		staleTime: 60_000,
		// The catalog is fetched the first time somebody asks for it.
		refetchInterval: ({ state }) => (state.data?.catalog === "loading" ? 1_000 : false),
	});

/** What is offered before anybody types. */
const KNOWN = ["stripe", "asaas", "slack", "hubspot", "openai", "resend", "twilio", "google-sheets"];

export function useServices(words: string): { services: Service[]; reading: boolean; catalog: boolean } {
	const typed = words.trim().toLowerCase();
	const found = useQuery({ ...nodes(typed, 200), enabled: !!typed });
	const first = useQueries({
		queries: KNOWN.map((name) => ({ ...nodes(name, 20), enabled: !typed })),
		combine: (answers) => ({
			services: answers.flatMap((answer, index) => servicesOf(answer.data?.nodes ?? []).find((service) => service.name === KNOWN[index]) ?? []),
			reading: answers.some((answer) => answer.isPending || answer.data?.catalog === "loading"),
			catalog: answers.some((answer) => answer.data?.catalog === "ready"),
		}),
	});
	const typedServices = useMemo(() => servicesOf(found.data?.nodes ?? []), [found.data]);
	if (!typed) return first;
	return { services: typedServices, reading: found.isPending || found.data?.catalog === "loading", catalog: found.data?.catalog === "ready" };
}

/** `Optional. ...` and `(secret)` are how a connector writes about a field. */
export function askedOf(fields: Record<string, string>): Asked[] {
	return Object.entries(fields).map(([name, about]) => ({ name, about, optional: about.startsWith("Optional"), secret: about.includes("(secret"), given: false }));
}

/** The fields a service asks for, by a node of it; for a provider alone, a node is looked for first. */
export function useAsked(provider: string | null, node: string | undefined, enabled: boolean): { asks: Asked[]; reading: boolean } {
	const lookFor = enabled && !node && !!provider;
	const found = useQuery({ ...nodes(provider ?? "", 50), enabled: lookFor });
	const id = node ?? servicesOf(found.data?.nodes.filter((one) => one.source.kind === "catalog") ?? []).find((service) => service.provider === provider)?.node;
	const detail = useQuery({
		queryKey: ["nodes", "one", id],
		queryFn: () => v1<{ node?: Detail } & Detail>(`/nodes/${idPath(id ?? "")}`),
		enabled: enabled && !!id,
		staleTime: 60_000,
	});
	const told = detail.data?.node ?? detail.data;
	const handle = told?.connections?.find((one) => one.provider === provider)?.handle;
	const fields = handle ? told?.fields?.[handle] : undefined;
	const reading = (lookFor && (found.isLoading || found.data?.catalog === "loading")) || detail.isLoading;
	return { asks: fields ? askedOf(fields) : [], reading };
}

interface Detail {
	connections?: { handle: string; provider: string }[];
	fields?: Record<string, Record<string, string>>;
}

/** What signing in to a connector takes: the connection with the app's own id at the service. */
export interface AccountOf {
	client: string;
	fields: { name: string; optional: boolean }[];
}

/** Whether people sign in to a connector of the catalog, or give it a key. */
export function useAccountOf(connector: string | undefined, enabled: boolean): { account: AccountOf | null; reading: boolean } {
	const shelf = useQuery({
		queryKey: ["catalog"],
		queryFn: () => v1<{ connectors: { name: string; account?: AccountOf | null }[]; catalog: Found["catalog"] }>("/catalog"),
		enabled: enabled && !!connector,
		staleTime: 60_000,
		refetchInterval: ({ state }) => (state.data?.catalog === "loading" ? 1_000 : false),
	});
	const account = shelf.data?.connectors.find((one) => one.name === connector)?.account ?? null;
	return { account, reading: shelf.isLoading || shelf.data?.catalog === "loading" };
}
