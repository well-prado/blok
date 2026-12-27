import { useQueryClient } from "@tanstack/react-query";
import { Outlet, useRouterState } from "@tanstack/react-router";
import { useEffect, useState } from "react";
import { ApiError } from "@/api/client";
import { useAbout } from "@/api/hooks";
import { Button, Toast, cx } from "@/ds";
import { Doors } from "@/find/Doors";
import { t } from "@/lib/lang";
import { Page, Trouble } from "./Page";
import { Dock } from "./Dock";
import { Drawer, usePhone } from "./phone";
import { Sidebar } from "./Sidebar";
import { SignIn } from "./SignIn";
import { Ticket, useNextTicket } from "./TicketGate";
import { Toasts } from "./Toasts";
import { needsTicket } from "./ticket";

export function Shell() {
	const about = useAbout();
	const { data, error, refetch } = about;
	const phone = usePhone();
	const [drawer, setDrawer] = useState(false);
	const path = useRouterState({ select: (state) => state.location.href });
	// Going somewhere closes the drawer.
	const [drawerAt, setDrawerAt] = useState(path);
	if (drawerAt !== path) {
		setDrawerAt(path);
		setDrawer(false);
	}
	useEffect(() => {
		if (!drawer) return;
		const close = (event: KeyboardEvent) => event.key === "Escape" && setDrawer(false);
		addEventListener("keydown", close);
		return () => removeEventListener("keydown", close);
	}, [drawer]);
	useEffect(() => {
		if (data?.app) document.title = `${data.app} · Studio`;
	}, [data?.app]);
	useNextTicket(about.data, about.dataUpdatedAt);
	if (data?.ticketsFrom && needsTicket(data)) return <Ticket from={data.ticketsFrom} />;
	if (data?.signIn && data.signedIn === false) return <SignIn about={data} />;
	if (error && !data) {
		return (
			<Page label="Studio">
				<Trouble error={error} retry={refetch} />
			</Page>
		);
	}
	return (
		<Toasts>
			<Doors>
				<Drawer value={() => setDrawer(true)}>
					<div className={cx("app sh", phone && "phone")}>
						{!phone && <Sidebar />}
						<div className="sh-page" inert={phone && drawer}>
							<Outlet />
							<Lost />
							{phone && <Dock />}
						</div>
						{phone && drawer && (
							<div className="drawer">
								<button type="button" className="drawer-back" aria-label={t("Fechar a barra")} onClick={() => setDrawer(false)} />
								<Sidebar onClose={() => setDrawer(false)} />
							</div>
						)}
					</div>
				</Drawer>
			</Doors>
		</Toasts>
	);
}

const WAITS = [2, 4, 8, 15, 30];

/** Says that the app stopped, and tries again by itself, each time later. */
function Lost() {
	const cache = useQueryClient();
	const [lost, setLost] = useState(false);
	const [tries, setTries] = useState(0);
	const [seconds, setSeconds] = useState(0);
	useEffect(
		() =>
			cache.getQueryCache().subscribe(({ type, query }) => {
				if (type !== "updated") return;
				const { error, status } = query.state;
				if (error instanceof ApiError && error.status === 0) setLost(true);
				else if (status === "success" && query.state.fetchStatus === "idle" && Date.now() - query.state.dataUpdatedAt < 1000) {
					setLost((before) => {
						// One answer says the app is back: what failed meanwhile is read again.
						if (before) cache.refetchQueries({ type: "active", predicate: (one) => one.state.status === "error" });
						return false;
					});
					setTries(0);
				}
			}),
		[cache],
	);
	useEffect(() => {
		if (!lost) return;
		let rest = WAITS[Math.min(tries, WAITS.length - 1)] ?? 30;
		setSeconds(rest);
		const clock = setInterval(() => {
			rest--;
			setSeconds(rest);
			if (rest > 0) return;
			clearInterval(clock);
			setTries((before) => before + 1);
			cache.refetchQueries({ type: "active" });
		}, 1000);
		return () => clearInterval(clock);
	}, [lost, tries, cache]);
	if (!lost) return null;
	return (
		<div className="toast-at">
			<Toast
				color="red"
				action={
					<Button variant="secondary" compact icon="refresh" onClick={() => cache.refetchQueries({ type: "active" })}>
						{t("Tentar já")}
					</Button>
				}
			>
				{t("O app parou. Tentando em")} {seconds} s
			</Toast>
		</div>
	);
}
