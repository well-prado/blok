import { type ErrorComponentProps, Link, type LinkProps, useRouter } from "@tanstack/react-router";
import type { ReactNode } from "react";
import { ApiError } from "@/api/client";
import { Button, Empty, type Shape } from "@/ds";

/** A part of the way to the page; one with an address goes there. */
export type Crumb = string | { text: string; link: Pick<LinkProps, "to" | "search"> };

export function Header({ path, title, middle, right }: { path?: Crumb[]; title: string; middle?: ReactNode; right?: ReactNode }) {
	return (
		<header className="page-top">
			<div className="page-side">
				<h1 className="cut">
					{path?.map((part) => {
						const text = typeof part === "string" ? part : part.text;
						return (
							<span key={text} style={{ color: "var(--t3)" }}>
								{typeof part === "string" ? text : <Link {...part.link} className="crumb">{text}</Link>} /{" "}
							</span>
						);
					})}
					{title}
				</h1>
			</div>
			{middle}
			<div className="page-side" style={{ justifyContent: "flex-end" }}>
				{right}
			</div>
		</header>
	);
}

export function Page({ children, label }: { children: ReactNode; label: string }) {
	return (
		<main className="app page dots" aria-label={label}>
			{children}
		</main>
	);
}

/** What went wrong in reading, in a few words, and one way on. */
export function Trouble({ error, retry, shape = "hbb" }: { error: unknown; retry: () => void; shape?: Shape }) {
	const known = error instanceof ApiError ? error : null;
	const missing = known?.status === 404;
	const denied = known?.status === 401 || known?.status === 403;
	const title = known?.status === 0 ? "O app não respondeu" : denied ? "Sua chave não deixa ver isto" : missing ? "Não existe mais" : (known?.message ?? "Algo quebrou nesta tela");
	return (
		<div className="page-mid">
			<Empty
				shape={shape}
				state={missing ? undefined : "fail"}
				at={1}
				title={title}
				action={
					!missing &&
					!denied && (
						<Button variant="secondary" icon="refresh" onClick={retry}>
							Tentar de novo
						</Button>
					)
				}
			/>
		</div>
	);
}

export function Broken({ error, reset }: ErrorComponentProps) {
	const router = useRouter();
	return (
		<Page label="Erro">
			<Trouble
				error={error}
				retry={() => {
					reset();
					router.invalidate();
				}}
			/>
		</Page>
	);
}

export function Nowhere() {
	const router = useRouter();
	return (
		<Page label="Página não encontrada">
			<div className="page-mid">
				<Empty
					shape="hbb"
					title="Esta página não existe"
					action={
						<Button variant="secondary" icon="map" onClick={() => router.navigate({ to: "/map" })}>
							Ver o mapa
						</Button>
					}
				/>
			</div>
		</Page>
	);
}
