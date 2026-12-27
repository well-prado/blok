import { useNavigate } from "@tanstack/react-router";
import { NewDialog, foldersOf, useNew } from "@/edit/useFiles";
import { useAll } from "@/edit/useAll";
import { t } from "@/lib/lang";
import { useStored } from "@/lib/stored";

/** A workflow made to be asked for in words: its name first, then the words. */
export function NewByWords({ words, folder, onClose }: { words?: string; folder: string; onClose: () => void }) {
	const all = useAll();
	const [made] = useStored<string[]>("new-folders", []);
	const go = useNavigate();
	const making = useNew((id) => {
		onClose();
		go({ to: "/w/$", params: { _splat: id }, search: {}, state: { asking: { words } } });
	});
	return (
		<NewDialog title={t("Pedir em palavras")} action={t("Continuar")} folder={folder} folders={foldersOf(all, made)} taken={new Set(all.map((one) => one.id))} busy={making.isPending} onClose={onClose} onDone={(id) => making.mutate(id)} />
	);
}
