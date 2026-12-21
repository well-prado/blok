import { Button } from "@/components/primitives/Buttons";
import { Callout } from "@/components/primitives/Callout";
import {
	Dialog,
	DialogBody,
	DialogContent,
	DialogDescription,
	DialogFooter,
	DialogHeader,
	DialogTitle,
} from "@/components/primitives/Dialog";
import { EmptyState } from "@/components/shared/EmptyState";
import { JsonViewer } from "@/components/shared/JsonViewer";
import {
	ApiError,
	type DeadLetter,
	type QueueSummary,
	fetchDeadLetters,
	fetchQueues,
	retryDeadLetters,
} from "@/lib/api";
import { formatDuration, formatRelativeTime, truncate } from "@/lib/formatters";
import { formatRate, payloadPreview } from "@/lib/queues";
import { cn } from "@/lib/utils";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link, createFileRoute, useNavigate } from "@tanstack/react-router";
import { Activity, ChevronDown, ChevronRight, Inbox, Loader2, RotateCcw, Skull } from "lucide-react";
import { useState } from "react";

/**
 * Queues (CLOUD-6): each queue's depth, in-flight count and rate, and its dead
 * letters with retry. Reads `/__blok/api/queues*`, the same store `blokctl queue
 * ls|dead|retry` reads (queue model 2, ADR 0051). Payloads and errors arrive
 * redacted by the host (ADR 0030).
 */
interface QueuesSearch {
	queue?: string;
}

export const Route = createFileRoute("/queues")({
	validateSearch: (search: Record<string, unknown>): QueuesSearch => ({
		queue: typeof search.queue === "string" ? search.queue : undefined,
	}),
	component: QueuesPage,
});

function QueuesPage() {
	const { queue: selected } = Route.useSearch();
	const { data, isLoading, error } = useQuery({
		queryKey: ["queues"],
		queryFn: fetchQueues,
		refetchInterval: 5000,
	});

	if (isLoading) {
		return (
			<div className="flex items-center justify-center h-full">
				<Loader2 className="w-6 h-6 text-zinc-500 animate-spin" />
			</div>
		);
	}

	if (error) {
		const noStore = error instanceof ApiError && error.status === 501;
		return (
			<div className="p-8">
				<EmptyState
					icon={<Activity className="w-10 h-10" />}
					title={noStore ? "No queue store" : "Couldn't load queues"}
					description={
						noStore
							? "This server runs without a database, so it has no queues. Run `blokctl dev` or `blokctl serve --db ...`."
							: `The /__blok/api/queues endpoint answered: ${error.message}`
					}
				/>
			</div>
		);
	}

	const queues = data?.queues ?? [];
	const windowMin = Math.round((data?.rateWindowMs ?? 300_000) / 60_000);

	if (queues.length === 0) {
		return (
			<div className="p-8">
				<EmptyState
					icon={<Inbox className="w-10 h-10" />}
					title="No queues yet"
					description="No workflow has a queue trigger and no job has been queued. A queue shows up here once a workflow consumes it or `queue/enqueue@1` puts a job on it."
				/>
			</div>
		);
	}

	const current = queues.find((q) => q.queue === selected);

	return (
		<div className="p-6 max-w-6xl mx-auto space-y-5">
			<div>
				<h1 className="text-2xl font-medium font-display italic tracking-tight text-zinc-100">Queues</h1>
				<p className="text-sm text-zinc-500 mt-1">
					{queues.length} {queues.length === 1 ? "queue" : "queues"}. Rate is runs of the consuming workflows per
					minute over the last {windowMin} min. Select a queue to see its dead letters.
				</p>
			</div>

			<div className="rounded-lg border border-zinc-800 bg-overlay overflow-hidden">
				<table className="w-full text-sm">
					<thead className="bg-canvas/60">
						<tr>
							<Th>Queue</Th>
							<Th className="text-right">Ready</Th>
							<Th className="text-right">Delayed</Th>
							<Th className="text-right">In flight</Th>
							<Th className="text-right">Dead</Th>
							<Th className="text-right">Rate</Th>
							<Th className="text-right">Oldest ready</Th>
						</tr>
					</thead>
					<tbody>
						{queues.map((q) => (
							<QueueRow key={q.queue} queue={q} selected={q.queue === selected} />
						))}
					</tbody>
				</table>
			</div>

			{selected && <DeadLetters queue={selected} summary={current} />}
		</div>
	);
}

function QueueRow({ queue, selected }: { queue: QueueSummary; selected: boolean }) {
	const navigate = useNavigate({ from: "/queues" });
	const select = () => navigate({ search: { queue: selected ? undefined : queue.queue } });
	return (
		<tr
			className={cn(
				"border-t border-zinc-800 hover:bg-hover transition-colors cursor-pointer",
				selected && "bg-hover",
			)}
			onClick={select}
		>
			<td className="px-3 py-2.5">
				<button
					type="button"
					className="focus-ring text-left text-zinc-100 hover:text-blok-green-500 font-medium font-mono text-[13px]"
					onClick={(e) => {
						e.stopPropagation();
						select();
					}}
					aria-pressed={selected}
				>
					{queue.queue}
				</button>
				<div className="mt-0.5 flex flex-wrap gap-x-2 text-[11px] text-zinc-500">
					{queue.consumers.length === 0 ? (
						<span>no consumer</span>
					) : (
						queue.consumers.map((wf) => (
							<Link
								key={wf}
								to="/workflows/$name"
								params={{ name: wf }}
								className="hover:underline"
								onClick={(e) => e.stopPropagation()}
							>
								{wf}
							</Link>
						))
					)}
					{queue.deadLetter && <span className="text-zinc-400">deadLetter</span>}
					{queue.maxAttempts != null && <span>max {queue.maxAttempts} attempts</span>}
				</div>
			</td>
			<Num value={queue.ready} />
			<Num value={queue.delayed} />
			<Num value={queue.running} />
			<td
				className={cn(
					"px-3 py-2.5 font-mono text-[12px] text-right",
					queue.dead > 0 ? "text-status-failed-ink" : "text-zinc-600",
				)}
			>
				{queue.dead}
			</td>
			<td className="px-3 py-2.5 font-mono text-[12px] text-zinc-300 text-right">
				{formatRate(queue.rate)}
				{queue.rate && queue.rate.failed > 0 && (
					<div className="text-[10px] text-status-failed-ink">{queue.rate.failed} failed</div>
				)}
			</td>
			<td className="px-3 py-2.5 font-mono text-[11px] text-zinc-500 text-right">
				{queue.oldestReadyMs != null ? formatDuration(queue.oldestReadyMs) : "—"}
			</td>
		</tr>
	);
}

function Num({ value }: { value: number }) {
	return (
		<td className={cn("px-3 py-2.5 font-mono text-[12px] text-right", value > 0 ? "text-zinc-100" : "text-zinc-600")}>
			{value}
		</td>
	);
}

type RetryTarget = { ids: string[] } | { all: true };

function DeadLetters({ queue, summary }: { queue: string; summary?: QueueSummary }) {
	const client = useQueryClient();
	const [picked, setPicked] = useState<Set<string>>(new Set());
	const [confirm, setConfirm] = useState<RetryTarget | null>(null);
	const [outcome, setOutcome] = useState<string | null>(null);
	const { data, isLoading, error } = useQuery({
		queryKey: ["queues", queue, "dead"],
		queryFn: () => fetchDeadLetters(queue),
		refetchInterval: 5000,
	});
	const retry = useMutation({
		mutationFn: (target: RetryTarget) => retryDeadLetters(queue, target),
		onSuccess: (result) => {
			const missing = result.missing.length > 0 ? ` (${result.missing.length} already gone)` : "";
			setOutcome(`${result.retried} dead letter(s) back on ${queue}${missing}.`);
			setPicked(new Set());
			client.invalidateQueries({ queryKey: ["queues"] });
		},
		onSettled: () => setConfirm(null),
	});
	const dead = data?.dead ?? [];
	const total = summary?.dead ?? dead.length;
	const toggle = (id: string) =>
		setPicked((prev) => {
			const next = new Set(prev);
			if (next.has(id)) next.delete(id);
			else next.add(id);
			return next;
		});

	return (
		<section className="space-y-3" aria-label={`Dead letters of ${queue}`}>
			<div className="flex items-center gap-2">
				<Skull className="w-4 h-4 text-zinc-500" aria-hidden="true" />
				<h2 className="text-sm font-semibold text-zinc-100">
					Dead letters of <span className="font-mono">{queue}</span>
				</h2>
				<span className="text-xs text-zinc-500">{total} total</span>
				<div className="ml-auto flex gap-2">
					<Button
						size="sm"
						disabled={picked.size === 0}
						leadingIcon={<RotateCcw />}
						onClick={() => setConfirm({ ids: [...picked] })}
					>
						Retry selected ({picked.size})
					</Button>
					<Button
						size="sm"
						variant="primary"
						disabled={total === 0}
						leadingIcon={<RotateCcw />}
						onClick={() => setConfirm({ all: true })}
					>
						Retry all
					</Button>
				</div>
			</div>

			{outcome && (
				<Callout tone="success" onDismiss={() => setOutcome(null)}>
					{outcome}
				</Callout>
			)}
			{retry.error && <Callout tone="error">Retry failed: {retry.error.message}</Callout>}

			{isLoading ? (
				<Loader2 className="w-5 h-5 text-zinc-500 animate-spin" />
			) : error ? (
				<Callout tone="error">Couldn't load the dead letters: {error.message}</Callout>
			) : dead.length === 0 ? (
				<p className="text-sm text-zinc-500">No dead letters on this queue.</p>
			) : (
				<DeadTable dead={dead} picked={picked} onToggle={toggle} onRetry={(id) => setConfirm({ ids: [id] })} />
			)}
			{dead.length > 0 && dead.length < total && (
				<p className="text-[11px] text-zinc-600">
					Showing the newest {dead.length} of {total}. Retry all puts back every one of them.
				</p>
			)}

			<RetryDialog
				queue={queue}
				target={confirm}
				total={total}
				pending={retry.isPending}
				onCancel={() => setConfirm(null)}
				onConfirm={(target) => retry.mutate(target)}
			/>
		</section>
	);
}

function DeadTable({
	dead,
	picked,
	onToggle,
	onRetry,
}: {
	dead: DeadLetter[];
	picked: Set<string>;
	onToggle: (id: string) => void;
	onRetry: (id: string) => void;
}) {
	return (
		<div className="rounded-lg border border-zinc-800 bg-overlay overflow-hidden">
			<table className="w-full text-sm">
				<thead className="bg-canvas/60">
					<tr>
						<Th className="w-8">
							<span className="sr-only">Select</span>
						</Th>
						<Th>Message</Th>
						<Th>Error</Th>
						<Th className="text-right">Attempts</Th>
						<Th className="text-right">Died</Th>
						<Th className="w-[90px]">
							<span className="sr-only">Actions</span>
						</Th>
					</tr>
				</thead>
				<tbody>
					{dead.map((d) => (
						<DeadRow
							key={d.id}
							dead={d}
							picked={picked.has(d.id)}
							onToggle={() => onToggle(d.id)}
							onRetry={() => onRetry(d.id)}
						/>
					))}
				</tbody>
			</table>
		</div>
	);
}

function DeadRow({
	dead,
	picked,
	onToggle,
	onRetry,
}: {
	dead: DeadLetter;
	picked: boolean;
	onToggle: () => void;
	onRetry: () => void;
}) {
	const [open, setOpen] = useState(false);
	const Chevron = open ? ChevronDown : ChevronRight;
	return (
		<>
			<tr className="border-t border-zinc-800 align-top">
				<td className="px-3 py-2.5">
					<input
						type="checkbox"
						className="focus-ring accent-accent cursor-pointer"
						checked={picked}
						onChange={onToggle}
						aria-label={`Select ${dead.id}`}
					/>
				</td>
				<td className="px-3 py-2.5 min-w-0">
					<button
						type="button"
						className="focus-ring flex items-center gap-1 font-mono text-[12px] text-zinc-100"
						onClick={() => setOpen((v) => !v)}
						aria-expanded={open}
					>
						<Chevron className="w-3 h-3 text-zinc-500" aria-hidden="true" />
						{truncate(dead.id, 28)}
					</button>
					<div className="mt-0.5 font-mono text-[11px] text-zinc-500 break-all">{payloadPreview(dead.payload)}</div>
				</td>
				<td className="px-3 py-2.5">
					<div className="font-mono text-[12px] text-status-failed-ink">{dead.error?.code ?? dead.reason}</div>
					<div className="text-[11px] text-zinc-500">
						{dead.reason.replace("_", " ")}
						{dead.error?.message ? ` · ${truncate(dead.error.message, 80)}` : ""}
					</div>
				</td>
				<td className="px-3 py-2.5 font-mono text-[12px] text-zinc-300 text-right">
					{dead.attempts}
					{dead.maxAttempts != null ? `/${dead.maxAttempts}` : ""}
				</td>
				<td className="px-3 py-2.5 font-mono text-[11px] text-zinc-500 text-right">
					{formatRelativeTime(dead.deadAtMs)}
				</td>
				<td className="px-3 py-2.5 text-right">
					<Button size="xs" variant="minimal" leadingIcon={<RotateCcw />} onClick={onRetry}>
						Retry
					</Button>
				</td>
			</tr>
			{open && (
				<tr className="border-t border-zinc-800/60 bg-canvas/40">
					<td />
					<td colSpan={5} className="px-3 py-2.5">
						<JsonViewer data={{ payload: dead.payload, error: dead.error }} maxDepth={4} />
					</td>
				</tr>
			)}
		</>
	);
}

function RetryDialog({
	queue,
	target,
	total,
	pending,
	onCancel,
	onConfirm,
}: {
	queue: string;
	target: RetryTarget | null;
	total: number;
	pending: boolean;
	onCancel: () => void;
	onConfirm: (target: RetryTarget) => void;
}) {
	const count = target === null ? 0 : "all" in target ? total : target.ids.length;
	return (
		<Dialog open={target !== null} onOpenChange={(open) => !open && onCancel()}>
			<DialogContent>
				<DialogHeader>
					<DialogTitle>
						Retry {count} dead {count === 1 ? "letter" : "letters"}?
					</DialogTitle>
					<DialogDescription>
						{target && "all" in target ? "Every dead letter" : "Each one"} goes back on{" "}
						<span className="font-mono">{queue}</span> as a new message: attempts 0, due now. Its consumer runs it
						again, effects included.
					</DialogDescription>
				</DialogHeader>
				<DialogBody>
					<p className="text-xs text-zinc-500">
						Same as <code className="font-mono">blokctl queue retry</code>
						{target && "all" in target ? ` --all ${queue}` : ""}.
					</p>
				</DialogBody>
				<DialogFooter>
					<Button size="sm" variant="minimal" onClick={onCancel}>
						Cancel
					</Button>
					<Button
						size="sm"
						variant="primary"
						isLoading={pending}
						onClick={() => target && onConfirm(target)}
						leadingIcon={<RotateCcw />}
					>
						Retry {count}
					</Button>
				</DialogFooter>
			</DialogContent>
		</Dialog>
	);
}

function Th({ children, className }: { children: React.ReactNode; className?: string }) {
	return (
		<th
			className={cn(
				"text-left text-[10px] uppercase tracking-[0.06em] text-zinc-500 font-semibold px-3 py-2",
				className,
			)}
		>
			{children}
		</th>
	);
}
