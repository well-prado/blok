import { useMutation, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { type ApiError, v1 } from "@/api/client";
import type { About } from "@/api/types";
import { Button, Input, Logo } from "@/ds";
import { t } from "@/lib/lang";

export function useSignOut() {
	const cache = useQueryClient();
	return () => {
		v1("/session", { method: "DELETE" }).finally(() => cache.resetQueries());
	};
}

export function SignIn({ about }: { about: About }) {
	const [key, setKey] = useState("");
	const cache = useQueryClient();
	const enter = useMutation<unknown, ApiError>({
		mutationFn: () => v1("/session", { method: "POST", body: { key: key.trim() } }),
		onSuccess: () => cache.resetQueries(),
	});
	const refused = enter.error && (enter.error.status === 0 || enter.error.status >= 500 ? t("O app não respondeu") : enter.error.status === 429 ? t("Muitas tentativas. Espere um pouco") : t("Chave recusada"));
	return (
		<main className="app dots sign-in">
			<form
				onSubmit={(event) => {
					event.preventDefault();
					if (key.trim()) enter.mutate();
				}}
			>
				<Logo width={90} />
				<h1>{about.app ?? "Studio"}</h1>
				<Input label={t("Chave do Studio")} type="password" placeholder="blok_studio_…" value={key} onChange={setKey} error={refused || undefined} autoFocus />
				<Button submit variant="primary" disabled={enter.isPending}>
					{t("Entrar")}
				</Button>
			</form>
		</main>
	);
}
