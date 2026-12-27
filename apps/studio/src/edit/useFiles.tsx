import { type QueryClient, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import { type ReactNode, useState } from "react";
import { ApiError } from "@/api/client";
import type { WorkflowInfo } from "@/api/types";
import { Button, Dialog, Input, Mark, Select } from "@/ds";
import { title } from "@/lib/format";
import { t } from "@/lib/lang";
import { split } from "@/lib/names";
import { useStored } from "@/lib/stored";
import { useSay } from "@/shell/Toasts";
import { type FileChange, changeFiles, dropDraft, edits, fileOf, idOf, keepDraft } from "./api";
import { blank, folderOf, freeId, idFor, nameOf, slug } from "./names";
import { readText, textOf } from "./useDraft";

type Asking =
	| { what: "new"; folder: string }
	| { what: "folder" }
	| { what: "rename"; workflow: WorkflowInfo }
	| { what: "renameFolder"; folder: string }
	| { what: "delete"; workflow: WorkflowInfo }
	| { what: "deleteFolder"; folder: string; total: number };

export interface Files {
	folders: string[];
	ask: (what: Asking) => void;
	move: (workflow: WorkflowInfo, folder: string) => void;
	copy: (workflow: WorkflowInfo) => void;
	dialog: ReactNode;
}

const dirOf = (folder: string) => `workflows/v1/${folder}`;

/** Every folder on the way to a workflow, with the ones made here that hold nothing yet. */
export function foldersOf(all: WorkflowInfo[], made: string[]): string[] {
	const found = new Set(made);
	for (const { id } of all) {
		const { folders } = split(id);
		folders.forEach((_, index) => found.add(folders.slice(0, index + 1).join("/")));
	}
	return [...found].sort((a, b) => a.localeCompare(b));
}

/** Reads again what a change of the files changes. */
function readAgain(cache: QueryClient) {
	cache.invalidateQueries({ queryKey: ["edit"] });
	cache.invalidateQueries({ queryKey: ["publish"] });
	// `blokctl dev` reads the project again a moment after a file changed.
	for (const wait of [0, 700, 2000]) setTimeout(() => ["workflows", "workflow", "map"].forEach((key) => cache.invalidateQueries({ queryKey: [key] })), wait);
}

function useFail() {
	const say = useSay();
	return (error: unknown) => {
		const code = error instanceof ApiError ? error.code : "";
		say({ text: code === "file_exists" || code === "already_exists" ? t("Já existe um com esse nome") : error instanceof Error ? error.message : t("Não deu certo"), color: "red" });
	};
}

/** Makes a workflow, a draft until somebody saves it. */
export function useNew(onDone: (id: string) => void) {
	const cache = useQueryClient();
	const fail = useFail();
	return useMutation({
		mutationFn: async (id: string) => {
			await keepDraft(fileOf(id), textOf(blank(id)), null, null);
			await cache.invalidateQueries({ queryKey: ["edit", "drafts"] });
		},
		onSuccess: (_, id) => {
			onDone(id);
			readAgain(cache);
		},
		onError: fail,
	});
}

/** Creating, moving, copying and deleting workflows, which are files of the project. */
export function useFiles(all: WorkflowInfo[], chosen: string | undefined): Files {
	const cache = useQueryClient();
	const go = useNavigate();
	const say = useSay();
	const [asking, setAsking] = useState<Asking | null>(null);
	const [stars, setStars] = useStored<string[]>("stars", []);
	const [made, setMade] = useStored<string[]>("new-folders", []);
	const folders = foldersOf(all, made);
	const taken = new Set(all.map((one) => one.id));
	const open = (id: string) => go({ to: "/w/$", params: { _splat: id }, search: {} });

	const fail = useFail();
	const making = useNew((id) => {
		setAsking(null);
		open(id);
	});
	/** Who had the old name follows the new one: favourites, and the page that is open. */
	const follow = (from: string, to: string) => {
		if (stars.includes(from)) setStars(stars.map((one) => (one === from ? to : one)));
		if (chosen === from) open(to);
	};

	const work = useMutation({
		mutationFn: async (run: () => Promise<void>) => run(),
		onSuccess: () => {
			setAsking(null);
			readAgain(cache);
		},
		onError: fail,
	});

	/** A workflow nobody saved is only a draft: it moves by being written again under the other name. */
	const moveDraft = async (from: string, to: string, keep: boolean) => {
		const read = await cache.fetchQuery({ ...edits.file(fileOf(from)), staleTime: 0 });
		const definition = readText(read.draft?.text);
		if (!definition || !read.draft) return;
		await keepDraft(fileOf(to), textOf({ ...definition, ...pick(blank(to)) }), null, null);
		if (!keep) await dropDraft(fileOf(from), read.draft.hash);
	};
	/** What was not saved of a file goes with it: the new name keeps the draft, on top of the moved file. */
	const carryDrafts = async (inside: WorkflowInfo[], to: (id: string) => string) => {
		const drafts = await cache.fetchQuery({ ...edits.drafts(), staleTime: 0 });
		for (const { id, file } of inside.filter((one) => !one.draft)) {
			if (!drafts.some((draft) => draft.file === (file ?? fileOf(id)))) continue;
			const old = await cache.fetchQuery({ ...edits.file(fileOf(id)), staleTime: 0 });
			const definition = readText(old.draft?.text);
			if (!old.draft || !definition) continue;
			const moved = await cache.fetchQuery({ ...edits.file(fileOf(to(id))), staleTime: 0 });
			await keepDraft(fileOf(to(id)), textOf({ ...definition, ...pick(blank(to(id))) }), moved.hash, null);
			await dropDraft(fileOf(id), old.draft.hash);
		}
	};
	const dropDrafts = async (inside: WorkflowInfo[]) => {
		const drafts = await cache.fetchQuery({ ...edits.drafts(), staleTime: 0 });
		const files = new Set(inside.map((one) => one.file ?? fileOf(one.id)));
		for (const draft of drafts) if (files.has(draft.file)) await dropDraft(draft.file, draft.hash);
	};
	const transfer = (workflow: WorkflowInfo, to: string, action: "move" | "copy") =>
		work.mutate(async () => {
			if (workflow.draft) await moveDraft(workflow.id, to, action === "copy");
			else {
				const file = workflow.file ?? fileOf(workflow.id);
				await changeFiles({ action, file, to: file.endsWith(".json") ? fileOf(to) : swapName(file, fileOf(to)) });
				if (action === "move") await carryDrafts([workflow], () => to);
			}
			if (action === "move") follow(workflow.id, to);
			else open(to);
			say({ text: action === "move" ? t("Agora é {name}", { name: nameOf(to) }) : t("Duplicado") });
		});
	const remove = (workflow: WorkflowInfo) =>
		work.mutate(async () => {
			if (!workflow.draft) await changeFiles({ action: "delete", file: workflow.file ?? fileOf(workflow.id), force: true });
			await dropDrafts([workflow]);
			setStars(stars.filter((one) => one !== workflow.id));
			if (chosen === workflow.id) go({ to: "/map" });
			say({ text: t("Apagado") });
		});
	const renameFolder = (from: string, to: string) =>
		work.mutate(async () => {
			const inside = all.filter((one) => folderOf(one.id) === from || folderOf(one.id).startsWith(`${from}/`));
			const moved = (id: string) => id.replace(`workflows/${from}/`, `workflows/${to}/`);
			if (inside.some((one) => !one.draft)) await changeFiles({ action: "move", file: dirOf(from), to: dirOf(to) });
			await carryDrafts(inside, moved);
			for (const one of inside) if (one.draft) await moveDraft(one.id, moved(one.id), false);
			setMade(made.map((one) => (one === from ? to : one.startsWith(`${from}/`) ? to + one.slice(from.length) : one)));
			const ids = new Set(inside.map((one) => one.id));
			setStars(stars.map((one) => (ids.has(one) ? moved(one) : one)));
			if (chosen && ids.has(chosen)) open(moved(chosen));
		});
	const removeFolder = (folder: string) =>
		work.mutate(async () => {
			const inside = all.filter((one) => folderOf(one.id) === folder || folderOf(one.id).startsWith(`${folder}/`));
			if (inside.some((one) => !one.draft)) await changeFiles({ action: "delete", file: dirOf(folder), force: true });
			await dropDrafts(inside);
			setMade(made.filter((one) => one !== folder && !one.startsWith(`${folder}/`)));
			if (chosen && inside.some((one) => one.id === chosen)) go({ to: "/map" });
		});

	const close = () => setAsking(null);
	const busy = work.isPending || making.isPending;
	const shared = { busy, onClose: close };
	let dialog: ReactNode = null;
	if (asking?.what === "new") dialog = <NewDialog {...shared} folder={asking.folder} folders={folders} taken={taken} onDone={making.mutate} />;
	if (asking?.what === "folder") {
		dialog = (
			<NameDialog
				{...shared}
				title={t("Nova pasta")}
				action={t("Criar")}
				taken={(name) => folders.includes(name)}
				onDone={(name) => {
					setMade([...made, name]);
					close();
				}}
			/>
		);
	}
	if (asking?.what === "rename") {
		const { workflow } = asking;
		const folder = folderOf(workflow.id);
		const version = workflow.id.split("@")[1];
		const to = (name: string) => (name.includes("/") ? idFor("", name, version) : idFor(folder, name, version));
		dialog = <NameDialog {...shared} title={t("Mudar o nome")} action={t("Mudar")} value={nameOf(workflow.id).split("/").pop()} taken={(name) => taken.has(to(name))} onDone={(name) => transfer(workflow, to(name), "move")} />;
	}
	if (asking?.what === "renameFolder") {
		const { folder } = asking;
		const parent = folder.split("/").slice(0, -1).join("/");
		const to = (name: string) => (parent && !name.includes("/") ? `${parent}/${name}` : name);
		dialog = <NameDialog {...shared} title={t("Mudar o nome")} action={t("Mudar")} value={folder.split("/").pop()} taken={(name) => folders.includes(to(name))} onDone={(name) => renameFolder(folder, to(name))} />;
	}
	if (asking?.what === "delete") {
		const { workflow } = asking;
		dialog = <DeleteDialog {...shared} name={split(workflow.id).name} change={workflow.draft ? null : { action: "delete", file: workflow.file ?? fileOf(workflow.id) }} onDone={() => remove(workflow)} />;
	}
	if (asking?.what === "deleteFolder") {
		const { folder, total } = asking;
		const real = all.some((one) => !one.draft && (folderOf(one.id) === folder || folderOf(one.id).startsWith(`${folder}/`)));
		dialog = <DeleteDialog {...shared} name={folder.split("/").pop() ?? folder} total={total} change={real ? { action: "delete", file: dirOf(folder) } : null} onDone={() => removeFolder(folder)} />;
	}

	return {
		folders,
		ask: setAsking,
		move: (workflow, folder) => {
			if (folderOf(workflow.id) === folder) return;
			const to = idFor(folder, nameOf(workflow.id).split("/").pop() ?? "", workflow.id.split("@")[1]);
			if (taken.has(to)) return say({ text: t("Já existe um com esse nome lá"), color: "red" });
			transfer(workflow, to, "move");
		},
		copy: (workflow) => {
			const [path, version] = workflow.id.split("@");
			transfer(workflow, freeId(t("{path}-copia@{version}", { path, version }), taken), "copy");
		},
		dialog,
	};
}

const pick = ({ $schema, name }: { $schema?: unknown; name: string }) => ({ $schema, name });

/** A workflow in code keeps its ending: `criar.ts` goes to `novo.ts`. */
const swapName = (file: string, to: string) => to.replace(/\.json$/, `.${file.split(".").pop()}`);

interface Shared {
	busy: boolean;
	onClose: () => void;
}

const Actions = ({ busy, text, disabled, onClose }: Shared & { text: string; disabled?: boolean }) => (
	<>
		<Button onClick={onClose}>{t("Cancelar")}</Button>
		<Button submit variant="primary" disabled={busy || disabled}>
			{text}
		</Button>
	</>
);

export function NewDialog({ title: heading, action, folder, folders, taken, onDone, ...shared }: Shared & { title?: string; action?: string; folder: string; folders: string[]; taken: Set<string>; onDone: (id: string) => void }) {
	const [name, setName] = useState("");
	const [where, setWhere] = useState(folder);
	const [tried, setTried] = useState(false);
	const id = idFor(where, name);
	const error = !slug(name) ? t("Escreva um nome") : taken.has(id) ? t("Já existe um com esse nome") : undefined;
	return (
		<Dialog title={heading ?? t("Novo workflow")} onClose={shared.onClose} onSubmit={() => (error ? setTried(true) : onDone(id))} actions={<Actions {...shared} text={action ?? t("Criar")} />}>
			<div style={{ display: "grid", gap: 14 }}>
				<Input label={t("Nome")} value={name} onChange={setName} placeholder={t("pagar-com-pix")} error={tried || taken.has(id) ? error : undefined} autoFocus />
				{folders.length > 0 && (
					<Select label={t("Pasta")} value={where} onChange={setWhere} options={[{ value: "", text: t("Nenhuma") }, ...folders.map((one) => ({ value: one, text: one.split("/").map(title).join(" / ") }))]} />
				)}
			</div>
		</Dialog>
	);
}

function NameDialog(p: Shared & { title: string; action: string; value?: string; taken: (name: string) => boolean; onDone: (name: string) => void }) {
	const [name, setName] = useState(p.value ?? "");
	const same = slug(name) === p.value;
	const error = !slug(name) ? t("Escreva um nome") : !same && p.taken(slug(name)) ? t("Já existe um com esse nome") : undefined;
	return (
		<Dialog title={p.title} onClose={p.onClose} onSubmit={() => (same ? p.onClose() : !error && p.onDone(slug(name)))} actions={<Actions busy={p.busy} onClose={p.onClose} text={p.action} disabled={!!error} />}>
			<Input label={t("Nome")} value={name} onChange={setName} error={name ? error : undefined} autoFocus />
		</Dialog>
	);
}

function DeleteDialog({ name, total, change, onDone, ...shared }: Shared & { name: string; total?: number; change: FileChange | null; onDone: () => void }) {
	const [typed, setTyped] = useState("");
	const plan = useQuery({ queryKey: ["edit", "delete", change?.file], enabled: !!change, retry: false, staleTime: 0, queryFn: () => changeFiles({ ...(change as FileChange), dryRun: true }) });
	const callers = plan.data?.byHand ?? [];
	return (
		<Dialog
			title={t("Apagar {name}", { name })}
			onClose={shared.onClose}
			onSubmit={() => typed === name && onDone()}
			actions={
				<>
					<Button onClick={shared.onClose}>{t("Cancelar")}</Button>
					<Button submit variant="danger" icon="trash" disabled={shared.busy || typed !== name}>
						{t("Apagar")}
					</Button>
				</>
			}
		>
			<div style={{ display: "grid", gap: 10 }}>
				{!!total && (
					<Warn>{total === 1 ? t("1 workflow sai junto") : t("{total} workflows saem juntos", { total })}</Warn>
				)}
				{callers.slice(0, 5).map((file) => (
					<Warn key={file}>{t("{name} chama este", { name: split(idOf(file)).name || file })}</Warn>
				))}
				{callers.length > 5 && <Warn>{t("e mais {count}", { count: callers.length - 5 })}</Warn>}
				<Input label={t("Nome")} value={typed} onChange={setTyped} placeholder={name} autoFocus />
			</div>
		</Dialog>
	);
}

const Warn = ({ children }: { children: string }) => (
	<div style={{ display: "flex", alignItems: "center", gap: 10, fontSize: 14 }}>
		<Mark color="red" />
		<span className="cut">{children}</span>
	</div>
);
