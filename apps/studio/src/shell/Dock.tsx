import { Link, useRouterState } from "@tanstack/react-router";
import { useState } from "react";
import { Icon, Mark, cx } from "@/ds";
import { t } from "@/lib/lang";
import { Notices } from "@/notices/Notices";
import { useNotices } from "@/notices/api";
import { AREAS } from "./areas";

/** The areas a phone keeps at hand; the others are in the sidebar. */
const AT_HAND: string[] = ["/map", "/runs", "/queues"];

export function Dock() {
	const unread = useNotices().data?.unread ?? 0;
	const [open, setOpen] = useState(false);
	const at = useRouterState({ select: (state) => state.location });
	// A workflow belongs to the map, and one of its runs to the runs.
	const path = at.pathname.startsWith("/w/") ? ((at.search as { view?: string }).view === "runs" ? "/runs" : "/map") : at.pathname;
	return (
		<nav aria-label="App" className="pan phone-dock">
			{AREAS.filter((area) => AT_HAND.includes(area.to)).map((area) => {
				const on = [area.to, ...("also" in area ? area.also : [])].some((place) => path === place || path.startsWith(`${place}/`));
				return (
					<Link key={area.to} to={area.to} className={cx("b", on && "on")} aria-label={area.name} aria-current={on ? "page" : undefined}>
						<Icon name={area.icon} size={20} />
					</Link>
				);
			})}
			<button type="button" className="b ft-news" aria-label={unread ? t("Avisos, {unread} sem ler", { unread }) : t("Avisos|notices")} onClick={() => setOpen(true)}>
				<Icon name="bell" size={20} />
				{unread > 0 && <Mark color="red" size={7} />}
			</button>
			{open && <Notices at={{ left: 12, bottom: 84 }} onClose={() => setOpen(false)} />}
		</nav>
	);
}
