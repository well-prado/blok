import { useUndo } from "@/api/plans";
import { Button } from "@/ds";
import { t } from "@/lib/lang";
import { useSay } from "@/shell/Toasts";

/** The button that puts the files back as they were before a plan. It works after the screen that made it is gone. */
export function useTakeBack() {
	const say = useSay();
	const { mutateAsync } = useUndo();
	return (plan: string) => (
		<Button
			onClick={() =>
				mutateAsync(plan).then(
					(back) => say({ text: back.resetDatabase ? t("Desfeito. A tabela fica até blokctl db reset") : t("Desfeito"), color: "amber" }),
					(failed: Error) => say({ text: failed.message, color: "red" }),
				)
			}
		>
			{t("Desfazer")}
		</Button>
	);
}
