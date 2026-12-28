import { useMutation, useQueryClient } from "@tanstack/react-query";
import { useRouterState } from "@tanstack/react-router";
import { useEffect, useRef } from "react";
import { ApiError } from "@/api/client";
import { readAhead } from "@/api/ahead";
import type { About } from "@/api/types";
import { Button, Logo } from "@/ds";
import { t } from "@/lib/lang";
import { enter, hasEntered } from "./ticket";

/** Before the session ends, by this much, the page brings another ticket. */
const EARLY = 60_000;
const AGAIN = 10_000;

const WORDS: Record<string, string> = {
	invalid_ticket: t("O painel não abriu este projeto"),
	no_database: t("Este projeto ainda não foi publicado"),
	own_database: t("O Studio ainda não abre um projeto com banco próprio"),
	release_too_large: t("Esta publicação é grande demais para o Studio"),
	studio_app_too_old: t("Publique o projeto de novo, em um BLOK mais novo"),
	studio_not_published: t("O projeto ainda não mandou os workflows. Publique de novo"),
	database_unavailable: t("O banco do projeto não respondeu"),
	studio_busy: t("O Studio está ocupado. Tente de novo em instantes"),
	studio_full: t("O Studio está cheio. Tente de novo em um minuto"),
	rate_limited: t("Muitas tentativas. Espere um pouco"),
};

const why = (error: Error) => (error instanceof ApiError ? (WORDS[error.code] ?? t("O Studio não respondeu")) : t("Abra o Studio pelo projeto, no painel"));

/** Signs in with the panel around the page: nobody types anything. */
export function Ticket({ from }: { from: string }) {
	const cache = useQueryClient();
	const path = useRouterState({ select: (state) => state.location.pathname });
	const open = useMutation<void, Error>({
		mutationFn: () => enter(from),
		onSuccess: () => {
			cache.resetQueries();
			readAhead(cache, path);
		},
	});
	const { mutate } = open;
	const asked = useRef(false);
	useEffect(() => {
		// A ticket works once, and in development React runs this twice.
		if (asked.current) return;
		asked.current = true;
		mutate();
	}, [mutate]);
	return (
		<main className="app dots sign-in">
			<div className="sign-in-box" aria-live="polite">
				<Logo width={90} />
				<h1>{open.error ? why(open.error) : t("Abrindo")}</h1>
				{open.error && (
					<Button variant="primary" onClick={() => mutate()}>
						{t("Tentar de novo")}
					</Button>
				)}
			</div>
		</main>
	);
}

/** Keeps the session open while the page is: a new ticket before the end, and again if the panel misses one. */
export function useNextTicket(about: About | undefined, readAt: number) {
	const cache = useQueryClient();
	const from = about?.signedIn && hasEntered() ? about.ticketsFrom : null;
	const left = about?.who?.expiresInMs;
	useEffect(() => {
		if (!from || left == null) return;
		const ends = readAt + left;
		let clock: ReturnType<typeof setTimeout>;
		let gone = false;
		const next = async () => {
			const got = await enter(from).then(
				() => true,
				() => false,
			);
			if (gone) return;
			// Past the end the shell asks by itself, with its own words for what went wrong.
			if (got || Date.now() >= ends) cache.invalidateQueries({ queryKey: ["about"] });
			else clock = setTimeout(next, AGAIN);
		};
		clock = setTimeout(next, Math.max(left - EARLY, left / 2));
		return () => {
			gone = true;
			clearTimeout(clock);
		};
	}, [from, left, readAt, cache]);
}
