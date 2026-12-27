import { Link, useRouterState } from "@tanstack/react-router";
import { Icon, cx } from "@/ds";
import { AREAS } from "./areas";

/** The areas a phone keeps at hand; the others are in the sidebar. */
const AT_HAND = ["/map", "/runs", "/queues", "/notices"];

export function Dock() {
	const at = useRouterState({ select: (state) => state.location });
	// A workflow belongs to the map, and one of its runs to the runs.
	const path = at.pathname.startsWith("/w/") ? ((at.search as { view?: string }).view === "runs" ? "/runs" : "/map") : at.pathname;
	return (
		<nav aria-label="App" className="pan phone-dock">
			{AREAS.filter((area) => AT_HAND.includes(area.to)).map((area) => {
				const on = path === area.to || path.startsWith(`${area.to}/`);
				return (
					<Link key={area.to} to={area.to} className={cx("b", on && "on")} aria-label={area.name} aria-current={on ? "page" : undefined}>
						<Icon name={area.icon} size={20} />
					</Link>
				);
			})}
		</nav>
	);
}
