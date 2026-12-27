import { type ErrorComponentProps, Link, type LinkProps, useCanGoBack, useRouter } from "@tanstack/react-router";
import type { ReactNode } from "react";
import { ApiError } from "@/api/client";
import { Button, Empty, Logo, type Shape } from "@/ds";
import { t } from "@/lib/lang";
import { useDrawer, usePhone, useTheme } from "./phone";

/** A part of the way to the page; one with an address goes there. */
export type Crumb = string | { text: string; link: Pick<LinkProps, "to" | "search"> };

/** `keep`: what is at the right stays on a phone too, for a page that is nothing without it. */
export function Header({ path, title, middle, right, keep }: { path?: Crumb[]; title: string; middle?: ReactNode; right?: ReactNode; keep?: boolean }) {
	const phone = usePhone();
	if (phone) return <PhoneHeader inside={!!path} title={title} middle={middle} right={keep && right} />;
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

/** On a phone: the way back or the sidebar, where one is, and the theme. */
function PhoneHeader({ inside, title, middle, right }: { inside: boolean; title: string; middle?: ReactNode; right?: ReactNode }) {
	const router = useRouter();
	const back = useCanGoBack();
	const drawer = useDrawer();
	const { theme, turn } = useTheme();
	return (
		<header className="phone-top">
			<div>
				{inside ? (
					<Button icon="left" label={t("Voltar")} onClick={() => (back ? router.history.back() : router.navigate({ to: "/map" }))} />
				) : (
					<button type="button" className="phone-logo" aria-label={t("Abrir a barra")} onClick={drawer}>
						<Logo width={40} />
					</button>
				)}
				<h1 className="cut">{title}</h1>
				{right && <span className="phone-do">{right}</span>}
				<Button icon="sun" label={theme === "dark" ? t("Usar o tema claro") : t("Usar o tema escuro")} onClick={turn} />
			</div>
			{middle}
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
	const title = known?.status === 0 ? t("O app não respondeu") : denied ? t("Sua chave não deixa ver isto") : missing ? t("Não existe mais") : (known?.message ?? t("Algo quebrou nesta tela"));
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
							{t("Tentar de novo")}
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
		<Page label={t("Erro")}>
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
		<Page label={t("Página não encontrada")}>
			<div className="page-mid">
				<Empty
					shape="hbb"
					title={t("Esta página não existe")}
					action={
						<Button variant="secondary" icon="map" onClick={() => router.navigate({ to: "/map" })}>
							{t("Ver o mapa")}
						</Button>
					}
				/>
			</div>
		</Page>
	);
}
