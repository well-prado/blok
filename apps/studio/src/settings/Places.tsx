import { useNavigate } from "@tanstack/react-router";
import type { ReactNode } from "react";
import { useAbout, useCan } from "@/api/hooks";
import { Tabs } from "@/ds";
import { t } from "@/lib/lang";
import { Header, Page } from "@/shell/Page";
import { hasPlace } from "@/shell/areas";
import "./settings.css";

const PLACES = [
	{ value: "/settings", text: t("Geral") },
	{ value: "/settings/addresses", text: t("Endereços") },
	{ value: "/settings/languages", text: t("Linguagens") },
] as const;
/** Only the Studio of a server has keys, and only who may do everything sees them. */
const KEYS = [
	{ value: "/settings/keys", text: t("Chaves") },
	{ value: "/settings/record", text: t("Registro") },
] as const;

export function Places({ at, action, children }: { at: (typeof PLACES | typeof KEYS)[number]["value"]; action?: ReactNode; children: ReactNode }) {
	const go = useNavigate();
	const about = useAbout().data;
	const keys = useCan().keys && about?.signIn;
	const places = PLACES.filter((place) => hasPlace(about, place.value));
	return (
		<Page label={t("Ajustes")}>
			<Header title={t("Ajustes")} />
			<div className="page-body scr st-body">
				<div className="bar">
					<Tabs label={t("Ajustes")} items={keys ? [...places, ...KEYS] : places} value={at} onChange={(to) => go({ to })} />
					{action}
				</div>
				{children}
			</div>
		</Page>
	);
}
