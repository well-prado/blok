import { useMemo, useRef, useState } from "react";
import { Empty, Icon, Mark, Mono, Popover, type Place as At, Search, cx } from "@/ds";
import { brief } from "@/lib/format";
import { type Datum, isData, parsed, readsAny, shown } from "./values";

export interface DataGroup {
	name: string;
	data: Datum[];
}

const WIDTH = 300;

/** A field that takes a text, a number, or data of a block that ran before. */
export function DataInput(p: { label: string; value: unknown; type?: unknown; hint?: string; groups: DataGroup[]; onChange: (value: unknown) => void; long?: boolean; placeholder?: string; autoFocus?: boolean }) {
	const { value } = p;
	const data = isData(value);
	const written = data ? shown(value).trim().slice(2, -1) : shown(value);
	/** What the person is in the middle of writing: `12.` is not a number yet. */
	const [typing, setTyping] = useState<string | null>(null);
	const [at, setAt] = useState<At | null>(null);
	const box = useRef<HTMLInputElement & HTMLTextAreaElement>(null);
	const text = typing ?? written;
	const type = (next: string) => {
		setTyping(next);
		// The blue mark stands for `${..}`: a path typed there stays data.
		p.onChange(data && next && /^[\w-]+([.[].*)?$/.test(next) ? `\${${next}}` : parsed(next, p.type));
	};
	const choose = (path: string) => {
		const word = `\${${path}}`;
		const field = box.current;
		const around = !data && text !== "" && takesText(p.type);
		if (!around) p.onChange(word);
		else {
			const [from, to] = [field?.selectionStart ?? text.length, field?.selectionEnd ?? text.length];
			p.onChange(text.slice(0, from) + word + text.slice(to));
		}
		setTyping(null);
		setAt(null);
	};
	const shared = {
		ref: box,
		className: "in m",
		"aria-label": p.label,
		value: text,
		placeholder: p.placeholder,
		spellCheck: false,
		autoFocus: p.autoFocus,
		onBlur: () => setTyping(null),
		onChange: (event: { target: { value: string } }) => type(event.target.value),
	};
	const tall = !data && (p.long || text.length > 34 || text.includes("\n"));
	return (
		<div className={cx("data-in", data && "fd")}>
			<span className="field-name" title={p.hint}>
				{p.label}
			</span>
			<span className="hold">
				{data && (
					<span className="mk">
						<Mark color="data" size={8} />
					</span>
				)}
				{tall ? <textarea {...shared} rows={Math.min(5, 1 + Math.ceil(text.length / 30))} /> : <input {...shared} />}
				<button
					type="button"
					className="pick"
					aria-label={`Escolher um dado para ${p.label}`}
					title="Escolher um dado"
					onClick={(event) => {
						const { left, right, top } = event.currentTarget.getBoundingClientRect();
						const room = left > WIDTH + 260 ? left - WIDTH - 230 : Math.min(right + 8, innerWidth - WIDTH - 8);
						setAt({ left: room, top: Math.max(12, Math.min(top - 60, innerHeight - 440)) });
					}}
				>
					<Icon name="bolt" size={14} />
				</button>
			</span>
			{!data && readsAny(value) && typing === null && !tall && <span hidden>lê dados</span>}
			{at && (
				<Popover label="Escolher um dado" role="dialog" at={at} width={WIDTH} onClose={() => setAt(null)}>
					<DataList groups={p.groups} chosen={data ? written : undefined} onChoose={choose} />
				</Popover>
			)}
		</div>
	);
}

const takesText = (type: unknown) => type === undefined || type === "string" || (Array.isArray(type) && type.includes("string"));

function DataList({ groups, chosen, onChoose }: { groups: DataGroup[]; chosen?: string; onChoose: (path: string) => void }) {
	const [words, setWords] = useState("");
	const found = useMemo(() => {
		const low = words.toLowerCase();
		return groups.map((group) => ({ ...group, data: group.data.filter((one) => one.path.toLowerCase().includes(low) || brief(one.sample).toLowerCase().includes(low)) })).filter((group) => group.data.length);
	}, [groups, words]);
	return (
		<>
			<Search value={words} onChange={setWords} placeholder="Buscar dado" width="100%" autoFocus />
			{!found.length && <Empty shape="hb" scale={0.9} title={groups.length ? "Nada com esse nome" : "Nada roda antes deste"} />}
			{found.map((group) => (
				<div key={group.name}>
					<div className="sl">
						<span>{group.name}</span>
					</div>
					{group.data.map((one) => (
						<button key={one.path} type="button" role="menuitem" className={cx("it", one.path === chosen && "on")} onClick={() => onChoose(one.path)}>
							<span className="m cut" style={{ flex: 1, minWidth: 0, fontSize: 13 }}>
								{one.path.slice(one.path.indexOf(".") + 1) || one.path}
							</span>
							<span className="cut" style={{ maxWidth: 110 }}>
								<Mono color="t3" size={12}>
									{one.sample === undefined ? "" : brief(one.sample)}
								</Mono>
							</span>
						</button>
					))}
				</div>
			))}
		</>
	);
}
