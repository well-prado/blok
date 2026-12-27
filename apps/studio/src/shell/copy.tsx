import { Button } from "@/ds";
import { t } from "@/lib/lang";
import { useSay } from "./Toasts";

export function useCopy() {
	const say = useSay();
	return (text: string, said: string) =>
		navigator.clipboard.writeText(text).then(
			() => say({ text: said }),
			() => say({ text: t("O navegador não deixou copiar"), color: "red" }),
		);
}

/** A line for the terminal, copied with a press. */
export function Command({ line }: { line: string }) {
	const copy = useCopy();
	return (
		<Button variant="secondary" icon="copy" onClick={() => copy(line, t("Comando copiado"))}>
			<span className="m" style={{ fontSize: 13, fontWeight: 400 }}>
				{line}
			</span>
		</Button>
	);
}
