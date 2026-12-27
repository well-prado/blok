import type { Definition } from "@/api/types";
import { Button, Icon, type IconName } from "@/ds";
import { t } from "@/lib/lang";
import { split } from "@/lib/names";

interface Start {
	icon: IconName;
	title: string;
	trigger: (name: string) => Definition["trigger"];
	more?: Partial<Definition>;
}

const last = (name: string) => split(name).name;

const STARTS: Start[] = [
	{ icon: "bolt", title: t("Pedido HTTP"), trigger: (name) => ({ http: { method: "POST", path: `/${name}`, auth: { mode: "public" } } }) },
	{ icon: "clock", title: t("Horário"), trigger: () => ({ cron: { schedule: "0 9 * * *" } }) },
	{ icon: "bars", title: t("Fila"), trigger: (name) => ({ queue: { name: last(name), deadLetter: true } }) },
	{ icon: "stream", title: "Stream", trigger: (name) => ({ stream: { name: last(name), group: "studio", maxAttempts: 5 } }) },
	{ icon: "bell", title: t("Canal"), trigger: (name) => ({ channel: { on: [last(name)] } }) },
	{ icon: "tool", title: t("Ferramenta"), trigger: () => ({ mcp: { description: "", auth: { mode: "required" } } }) },
	{ icon: "flow", title: t("Outro workflow"), trigger: () => ({}), more: { input: { type: "object", properties: {} } } },
];

export function StartChoice({ name, onChoose, onAsk }: { name: string; onChoose: (trigger: Definition["trigger"], more?: Partial<Definition>) => void; onAsk?: () => void }) {
	return (
		<div className="page-mid start-choice">
			<h2>{t("O que faz começar?")}</h2>
			<div className="start-list">
				{STARTS.map((one) => (
					<button key={one.title} type="button" onClick={() => onChoose(one.trigger(name), one.more)}>
						<span className="start-hex">
							<svg aria-hidden="true" width={104} height={116} viewBox="0 0 104 111">
								<path d="M46 3.5a12 12 0 0 1 12 0l37 21.3a12 12 0 0 1 6 10.4v40.600a12 12 0 0 1-6 10.4l-37 21.3a12 12 0 0 1-12 0L9 86.2a12 12 0 0 1-6-10.4V35.2a12 12 0 0 1 6-10.4z" />
							</svg>
							<Icon name={one.icon} size={28} />
						</span>
						{one.title}
					</button>
				))}
			</div>
			{onAsk && (
				<Button variant="secondary" icon="pen" onClick={onAsk}>
					{t("Pedir em palavras")}
				</Button>
			)}
		</div>
	);
}
