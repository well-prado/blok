import { useBlocker } from "@tanstack/react-router";
import { Button, Dialog } from "@/ds";
import { t } from "@/lib/lang";

type Place = { pathname: string; search: object };

/** Asks before what was not saved is lost. `stays` says which moves keep it. */
export function Leave({ dirty, stays }: { dirty: boolean; stays?: (next: Place) => boolean }) {
	const leaving = useBlocker({ shouldBlockFn: ({ next }) => dirty && !stays?.(next), enableBeforeUnload: () => dirty, withResolver: true });
	if (leaving.status !== "blocked") return null;
	return (
		<Dialog
			title={t("Sair sem salvar?")}
			onClose={leaving.reset}
			actions={
				<>
					<Button onClick={leaving.reset}>{t("Ficar")}</Button>
					<Button variant="danger" onClick={leaving.proceed}>
						{t("Sair")}
					</Button>
				</>
			}
		/>
	);
}
