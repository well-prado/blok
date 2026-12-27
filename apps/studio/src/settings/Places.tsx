import { useNavigate } from "@tanstack/react-router";
import type { ReactNode } from "react";
import { Tabs } from "@/ds";
import { Header, Page } from "@/shell/Page";
import "./settings.css";

const PLACES = [
	{ value: "/settings", text: "Geral" },
	{ value: "/settings/addresses", text: "Endereços" },
	{ value: "/settings/languages", text: "Linguagens" },
] as const;

export function Places({ at, children }: { at: (typeof PLACES)[number]["value"]; children: ReactNode }) {
	const go = useNavigate();
	return (
		<Page label="Ajustes">
			<Header title="Ajustes" />
			<div className="page-body scr st-body">
				<div className="bar">
					<Tabs label="Ajustes" items={[...PLACES]} value={at} onChange={(to) => go({ to })} />
				</div>
				{children}
			</div>
		</Page>
	);
}
