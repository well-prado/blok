import { useNavigate } from "@tanstack/react-router";
import type { ReactNode } from "react";
import { Tabs } from "@/ds";
import { t } from "@/lib/lang";
import { Header, Page } from "@/shell/Page";
import "./queues.css";

const PLACES = [
	{ value: "/queues", text: t("Filas") },
	{ value: "/streams", text: "Streams" },
	{ value: "/schedules", text: t("Agenda") },
] as const;

/** The three screens of what waits its turn. */
export function Places({ at, right, children }: { at: (typeof PLACES)[number]["value"]; right?: ReactNode; children: ReactNode }) {
	const go = useNavigate();
	return (
		<Page label={PLACES.find((place) => place.value === at)?.text ?? ""}>
			<Header title={t("Filas")} />
			<div className="page-body scr">
				<div className="bar">
					<Tabs label={t("Filas")} items={[...PLACES]} value={at} onChange={(to) => go({ to })} />
					<span style={{ flex: 1 }} />
					{right}
				</div>
				{children}
			</div>
		</Page>
	);
}
