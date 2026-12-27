import { useQuery } from "@tanstack/react-query";
import { useNavigate, useRouterState } from "@tanstack/react-router";
import { type KeyboardEvent, useEffect, useId, useRef, useState } from "react";
import { queries, useAbout, useCan } from "@/api/hooks";
import { LOOK, WORD, shapeOf } from "@/canvas/silhouette";
import { Divider, Icon, Keys, Mono, Silhouette, Status, cx } from "@/ds";
import { t } from "@/lib/lang";
import { hasPlace } from "@/shell/areas";
import { usePhone } from "@/shell/phone";
import { useActions, useFound } from "./api";
import { useDoor } from "./Doors";
import { type FoundRow, askRow, rowsOf } from "./rows";
import { MOD } from "./Shortcuts";
import "./find.css";

/** One box that finds anything in the app, and goes there. */
export function Finder({ onClose }: { onClose: () => void }) {
	const box = useRef<HTMLDialogElement>(null);
	const list = useId();
	const go = useNavigate();
	const [typed, setTyped] = useState("");
	const [asked, setAsked] = useState("");
	const [at, setAt] = useState(0);
	const found = useFound(asked);
	const actions = useActions().data ?? [];
	const workflows = useQuery(queries.workflows()).data ?? [];
	const about = useAbout().data;
	const can = useCan();
	const mayAsk = can.edit && can.ask;
	const door = useDoor();
	const phone = usePhone();
	const path = useRouterState({ select: (state) => state.location.pathname });
	const here = path.startsWith("/w/") ? decodeURIComponent(path.slice(3)) : undefined;
	const loaded = workflows.find((one) => one.id === here);
	// A draft nobody saved is not among the loaded ones. A phone does not edit, and code is not edited here.
	const target = phone || (loaded && loaded.language !== "json") ? undefined : here;
	const rows = rowsOf(typed, asked ? found.data : undefined, workflows, actions, (to) => hasPlace(about, to));
	if (mayAsk) rows.push(askRow(typed, target));
	const chosen = Math.min(at, rows.length - 1);
	const reading = typed.trim() !== asked || found.isFetching;

	useEffect(() => {
		if (!box.current?.open) box.current?.showModal();
	}, []);
	useEffect(() => {
		const due = setTimeout(() => setAsked(typed.trim()), 120);
		return () => clearTimeout(due);
	}, [typed]);
	useEffect(() => {
		document.getElementById(`${list}-${chosen}`)?.scrollIntoView({ block: "nearest" });
	}, [list, chosen]);

	const ask = () => {
		const words = typed.trim() || undefined;
		if (!target) return door("ask", words);
		onClose();
		go({ to: "/w/$", params: { _splat: target }, search: {}, state: { asking: { words } } });
	};
	const open = (row: FoundRow | undefined) => {
		if (!row) return;
		if (!row.link) return ask();
		onClose();
		go(row.link as Parameters<typeof go>[0]);
	};
	const press = (event: KeyboardEvent) => {
		const step = { ArrowDown: 1, ArrowUp: -1 }[event.key];
		if (step && rows.length) {
			event.preventDefault();
			setAt((chosen + step + rows.length) % rows.length);
		} else if (event.key === "Enter" && !event.nativeEvent.isComposing) {
			event.preventDefault();
			if (mayAsk && (event.metaKey || event.ctrlKey)) return ask();
			// What was typed may still be found: until then the row that asks is only the first one there.
			if (reading && !rows[chosen]?.link) return;
			open(rows[chosen]);
		}
	};
	return (
		<dialog
			ref={box}
			className="dlg app finder"
			aria-label={t("Buscar")}
			onCancel={(event) => {
				event.preventDefault();
				onClose();
			}}
			onPointerDown={(event) => {
				if (event.target === box.current) onClose();
			}}
		>
			<div className="pan finder-in">
				<label className="finder-box">
					<Icon name="search" size={18} />
					<input
						role="combobox"
						aria-label={t("Buscar")}
						aria-expanded={rows.length > 0}
						aria-controls={list}
						aria-activedescendant={rows.length ? `${list}-${chosen}` : undefined}
						autoComplete="off"
						spellCheck={false}
						placeholder={t("Buscar")}
						value={typed}
						onChange={(event) => {
							setTyped(event.target.value);
							setAt(0);
						}}
						onKeyDown={press}
					/>
					<Keys keys={["esc"]} />
				</label>
				<div id={list} role="listbox" aria-label={t("Resultados")} className="finder-list scr">
					{rows.map((row, index) => (
						<div key={row.key} role="presentation">
							{row.group !== rows[index - 1]?.group && <Divider />}
							<button
								type="button"
								role="option"
								tabIndex={-1}
								id={`${list}-${index}`}
								aria-selected={index === chosen}
								className={cx("it", index === chosen && "on")}
								onPointerMove={() => setAt(index)}
								onClick={() => open(row)}
							>
								<span className="finder-icon">
									<Icon name={row.icon} />
								</span>
								<span className="cut" style={{ flex: 1 }}>
									{row.text}
								</span>
								<End row={row} />
							</button>
						</div>
					))}
					{!rows.length && (
						<>
							<Divider />
							<p role="status" className="finder-none">
								{found.isError ? t("A busca não respondeu") : reading ? t("Buscando") : t("Nada com esse nome")}
							</p>
						</>
					)}
				</div>
			</div>
		</dialog>
	);
}

function End({ row }: { row: FoundRow }) {
	if (!row.link) {
		return (
			<>
				{row.note && <Mono color="t3">{row.note}</Mono>}
				<Keys keys={[MOD, "↵"]} />
			</>
		);
	}
	if (row.run) return <Status look={LOOK[row.run.status]}>{WORD[row.run.status]}</Status>;
	if (row.workflow) {
		return (
			<>
				{row.note && <Mono color="t3">{row.note}</Mono>}
				<Silhouette shape={shapeOf(row.workflow, undefined)} scale={0.6} />
			</>
		);
	}
	return row.note ? <Mono color="t3">{row.note}</Mono> : null;
}
