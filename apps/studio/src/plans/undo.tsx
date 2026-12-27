import { useUndo } from "@/api/plans";
import { Button } from "@/ds";
import { useSay } from "@/shell/Toasts";

/** The button that puts the files back as they were before a plan. It works after the screen that made it is gone. */
export function useTakeBack() {
	const say = useSay();
	const { mutateAsync } = useUndo();
	return (plan: string) => (
		<Button
			onClick={() =>
				mutateAsync(plan).then(
					(back) => say({ text: back.resetDatabase ? "Desfeito. A tabela fica até blokctl db reset" : "Desfeito", color: "amber" }),
					(failed: Error) => say({ text: failed.message, color: "red" }),
				)
			}
		>
			Desfazer
		</Button>
	);
}
