/** What a line of the record says. `action` names the route, `target` the address that was asked. */
export interface Act {
	id: string;
	atMs: number;
	who: string;
	keyId: string | null;
	action: string;
	target: string;
	/** Null when the server stopped halfway: nobody knows whether it was done. */
	status: number | null;
}

const WORDS: Record<string, string> = {
	"POST /session": "Entrou",
	"DELETE /session": "Saiu",
	"POST /keys": "Criou uma chave",
	"DELETE /keys/:id": "Cancelou a chave",
	"POST /runs/rerun": "Rodou várias de novo",
	"POST /runs/delete": "Apagou execuções",
	"POST /runs/:id/rerun": "Rodou de novo",
	"POST /runs/:id/replay": "Rodou de novo",
	"POST /runs/:id/resume": "Continuou",
	"POST /runs/:id/cancel": "Parou",
	"POST /runs/:id/abandon": "Desistiu",
	"POST /runs/:id/signals/:name": "Respondeu",
	"POST /keys/:key/signals/:name": "Respondeu",
	"POST /keys/:key/cancel": "Parou",
	"POST /tables/:table/rows": "Leu a tabela",
	"POST /tables/:table/row": "Abriu uma linha",
	"POST /try": "Testou um bloco",
	"PUT /ai/key": "Guardou a chave da IA",
	"DELETE /ai/key": "Esqueceu a chave da IA",
	"POST /ask": "Pediu em palavras",
	"PUT /connections/:name": "Guardou a conexão",
	"DELETE /connections/:name": "Apagou a conexão",
	"POST /connections/:name/connect": "Ligou a conta",
	"POST /connections/:name/disconnect": "Desligou a conta",
	"POST /connections/:name/test": "Testou a conexão",
	"PUT /files/*file": "Mudou",
	"PUT /drafts/*file": "Guardou o rascunho",
	"DELETE /drafts/*file": "Apagou o rascunho",
	"POST /changes": "Mudou o projeto",
	"PUT /layout/*file": "Arrumou o desenho",
	"PUT /pauses/*workflow": "Pausou",
	"DELETE /pauses/*workflow": "Ligou de novo",
	"POST /queues/:queue/retry": "Devolveu mortos",
	"POST /streams/:stream/groups/:group/move": "Moveu o grupo",
	"POST /tests": "Rodou os testes",
	"POST /tests/cases": "Guardou um teste",
	"DELETE /tests/runs/:id": "Parou os testes",
	"POST /plans": "Preparou uma mudança",
	"DELETE /plans/:id": "Descartou a mudança",
	"PUT /plans/:id/files/*file": "Escolheu a versão",
	"POST /plans/:id/apply": "Mudou o projeto",
	"POST /plans/:id/undo": "Desfez a mudança",
	"POST /publish": "Publicou",
	"DELETE /publish": "Descartou o que esperava",
	"POST /alerts/silences": "Silenciou um alerta",
	"DELETE /alerts/silences/:id": "Tirou o silêncio",
};

const PREFIX = /^\/__blok(?:\/api)?(?:\/v1)?(?=\/)/;
/** Their names are made by the machine: they would only fill the line. */
const NOBODY_KNOWS = ["plans", "tests", "silences"];

function plain(text: string): string {
	try {
		return decodeURIComponent(text);
	} catch {
		return text;
	}
}

/** What an act was, in words, and what it was about. `run` is the run it can be read at. */
export function actOf({ action, target }: Pick<Act, "action" | "target">): { text: string; about: string; run?: string } {
	const typed = action === "studio keys add" ? "Criou uma chave" : action === "studio keys rm" ? "Cancelou a chave" : undefined;
	if (typed) return { text: typed, about: target };
	const [method = "", route = ""] = action.split(" ", 2);
	const names = route.replace(PREFIX, "").split("/");
	const [address = "", asked] = target.replace(PREFIX, "").split("?", 2);
	const said = address.split("/");
	const about: string[] = [];
	for (const [index, name] of names.entries()) {
		if (name.startsWith("*")) about.push(plain(said.slice(index).join("/")));
		else if (name.startsWith(":") && !NOBODY_KNOWS.includes(names[index - 1] ?? "")) about.push(plain(said[index] ?? ""));
	}
	// The columns somebody looked by; what they looked for is not recorded.
	const by = new URLSearchParams(asked).get("by");
	if (by) about.push(`por ${by.replaceAll(",", ", ")}`);
	const text = WORDS[`${method} ${names.join("/")}`];
	const run = names[1] === "runs" && names[2] === ":id" ? plain(said[2] ?? "") : undefined;
	return text ? { text, about: about.join(" · "), run } : { text: action.replace(/ \/__blok(?:\/api)?/, " "), about: "", run };
}

export type Permission = "see" | "seeValues" | "seeTables" | "operate" | "edit";
export const PERMISSIONS: { value: Permission; text: string }[] = [
	{ value: "see", text: "Ver" },
	{ value: "seeValues", text: "Ver os dados" },
	{ value: "seeTables", text: "Ver as linhas das tabelas" },
	{ value: "operate", text: "Operar" },
	{ value: "edit", text: "Editar" },
];

/** `Tudo`, or what the key opens one by one. */
export const canOf = (can: string[]) =>
	PERMISSIONS.every((one) => can.includes(one.value))
		? "Tudo"
		: PERMISSIONS.filter((one) => can.includes(one.value))
				.map((one, index) => (index ? one.text.toLowerCase() : one.text))
				.join(", ");
