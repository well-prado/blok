import { useNavigate } from "@tanstack/react-router";
import type { ReactNode } from "react";
import { useAbout, useCan } from "@/api/hooks";
import { Tabs } from "@/ds";
import { Header, Page } from "@/shell/Page";
import "./settings.css";

const PLACES = [
	{ value: "/settings", text: "Geral" },
	{ value: "/settings/addresses", text: "Endereços" },
	{ value: "/settings/languages", text: "Linguagens" },
] as const;
/** Only the Studio of a server has keys, and only who may do everything sees them. */
const KEYS = [
	{ value: "/settings/keys", text: "Chaves" },
	{ value: "/settings/record", text: "Registro" },
] as const;

export function Places({ at, action, children }: { at: (typeof PLACES | typeof KEYS)[number]["value"]; action?: ReactNode; children: ReactNode }) {
	const go = useNavigate();
	const signIn = useAbout().data?.signIn;
	const keys = useCan().keys && signIn;
	return (
		<Page label="Ajustes">
			<Header title="Ajustes" />
			<div className="page-body scr st-body">
				<div className="bar">
					<Tabs label="Ajustes" items={keys ? [...PLACES, ...KEYS] : [...PLACES]} value={at} onChange={(to) => go({ to })} />
					{action}
				</div>
				{children}
			</div>
		</Page>
	);
}
