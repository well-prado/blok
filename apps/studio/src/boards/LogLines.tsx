import type { LogLine } from "@/api/observe";
import { type Column, Mark, Mono, Table } from "@/ds";
import { LOCALE, t } from "@/lib/lang";
import { split, stepName } from "@/lib/names";

const COLUMNS: Column[] = [
	{ name: t("Hora"), width: "130px" },
	{ name: "", width: "14px" },
	{ name: "Workflow", width: "150px" },
	{ name: t("Bloco"), width: "120px" },
	{ name: t("Texto"), width: "minmax(260px, 1fr)" },
];

const CLOCK = new Intl.DateTimeFormat(LOCALE, { hour: "2-digit", minute: "2-digit", second: "2-digit", fractionalSecondDigits: 3 });
const DAY = new Intl.DateTimeFormat(LOCALE, { day: "2-digit", month: "2-digit", hour: "2-digit", minute: "2-digit", second: "2-digit" });

const timeOf = (line: LogLine) => (typeof line.time === "number" ? line.time : Date.parse(line.time));
const bad = (level: string) => /err|fatal|crit|panic/i.test(level);
const warned = (level: string) => /warn/i.test(level);

/** Fields a handler sent with its line; the rest say where the line came from. */
const OWN = new Set(["attempt", "node", "replica", "runtime", "source", "step", "workflow", "within", "span_id"]);
const fields = (labels: Record<string, string>) =>
	Object.entries(labels)
		.filter(([name]) => !OWN.has(name))
		.map(([name, value]) => `${name}=${value}`)
		.join(" ");

export function LogLines({ lines, label, days }: { lines: LogLine[]; label: string; days?: boolean }) {
	const seen = new Map<string, number>();
	return (
		<div className="log-lines">
			<Table
				label={label}
				columns={COLUMNS}
				minWidth={760}
				rows={lines.map((line) => {
					const at = timeOf(line);
					const base = `${at}:${line.run_id}:${line.message}`;
					const again = seen.get(base) ?? 0;
					seen.set(base, again + 1);
					const { workflow = "", step = "" } = line.labels;
					const extra = fields(line.labels);
					return {
						key: `${base}:${again}`,
						link: line.run_id ? { to: "/runs/$id", params: { id: line.run_id } } : undefined,
						cells: [
							<Mono key="at" color="t3">
								{(days ? DAY : CLOCK).format(at).replace(", ", " ")}
							</Mono>,
							<span key="mark" role="img" aria-label={line.level}>
								<Mark color={bad(line.level) ? "red" : warned(line.level) ? "amber" : "port"} />
							</span>,
							<span key="workflow" title={workflow}>
								{workflow ? split(workflow).name : line.app}
							</span>,
							<span key="step" style={{ color: "var(--t2)" }}>
								{stepName(step)}
							</span>,
							<span key="text" title={extra ? `${line.message}\n${extra}` : line.message}>
								<Mono color={bad(line.level) ? "rtxt" : "t1"}>{line.message}</Mono>
								{extra && <Mono color="t3"> {extra}</Mono>}
							</span>,
						],
					};
				})}
			/>
		</div>
	);
}
