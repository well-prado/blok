import { Link, type LinkProps } from "@tanstack/react-router";
import type { ReactNode } from "react";
import { Mark, Tile, type Tone } from "./basics";
import type { IconName } from "./icons";

/** A block in a list: its icon, its name, what it is, and the port it would be plugged by. */
export function Cap(p: { icon: IconName; name: string; sub: ReactNode; port?: Tone; right?: ReactNode; about?: string; link: Pick<LinkProps, "to" | "params" | "search"> }) {
	return (
		<Link {...p.link} className="fit cap-item" title={p.about}>
			<span className="bk">
				<Tile icon={p.icon} />
				<span className="cap-text">
					<span className="cut">{p.name}</span>
					<span className="m cut">{p.sub}</span>
				</span>
				{p.right}
			</span>
			<Mark color={p.port ?? "green"} size={10} />
		</Link>
	);
}

export const Caps = ({ children }: { children: ReactNode }) => <div className="caps">{children}</div>;
