import { t } from "@/lib/lang";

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
	"POST /session": t("Entrou|session"),
	"DELETE /session": t("Saiu|session"),
	"POST /keys": t("Criou uma chave"),
	"DELETE /keys/:id": t("Cancelou a chave"),
	"POST /runs/rerun": t("Rodou várias de novo"),
	"POST /runs/delete": t("Apagou execuções"),
	"POST /runs/:id/rerun": t("Rodou de novo"),
	"POST /runs/:id/replay": t("Rodou de novo"),
	"POST /runs/:id/resume": t("Continuou"),
	"POST /runs/:id/cancel": t("Parou"),
	"POST /runs/:id/abandon": t("Desistiu"),
	"POST /runs/:id/signals/:name": t("Respondeu"),
	"POST /keys/:key/signals/:name": t("Respondeu"),
	"POST /keys/:key/cancel": t("Parou"),
	"POST /tables/:table/rows": t("Leu a tabela"),
	"POST /tables/:table/row": t("Abriu uma linha"),
	"POST /try": t("Testou um bloco"),
	"PUT /ai/key": t("Guardou a chave da IA"),
	"DELETE /ai/key": t("Esqueceu a chave da IA"),
	"POST /ask": t("Pediu em palavras"),
	"PUT /connections/:name": t("Guardou a conexão"),
	"DELETE /connections/:name": t("Apagou a conexão"),
	"POST /connections/:name/connect": t("Ligou a conta"),
	"POST /connections/:name/disconnect": t("Desligou a conta"),
	"POST /connections/:name/test": t("Testou a conexão"),
	"PUT /files/*file": t("Mudou"),
	"PUT /drafts/*file": t("Guardou o rascunho"),
	"DELETE /drafts/*file": t("Apagou o rascunho"),
	"POST /changes": t("Mudou o projeto"),
	"PUT /layout/*file": t("Arrumou o desenho"),
	"PUT /pauses/*workflow": t("Pausou"),
	"DELETE /pauses/*workflow": t("Ligou de novo"),
	"POST /queues/:queue/retry": t("Devolveu mortos"),
	"POST /streams/:stream/groups/:group/move": t("Moveu o grupo"),
	"POST /tests": t("Rodou os testes"),
	"POST /tests/cases": t("Guardou um teste"),
	"DELETE /tests/runs/:id": t("Parou os testes"),
	"POST /plans": t("Preparou uma mudança"),
	"DELETE /plans/:id": t("Descartou a mudança"),
	"PUT /plans/:id/files/*file": t("Escolheu a versão"),
	"POST /plans/:id/apply": t("Mudou o projeto"),
	"POST /plans/:id/undo": t("Desfez a mudança"),
	"POST /publish": t("Publicou"),
	"DELETE /publish": t("Descartou o que esperava"),
	"POST /alerts/silences": t("Silenciou um alerta"),
	"DELETE /alerts/silences/:id": t("Tirou o silêncio"),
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
	const typed = action === "studio keys add" ? t("Criou uma chave") : action === "studio keys rm" ? t("Cancelou a chave") : undefined;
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
	if (by) about.push(t("por {by}", { by: by.replaceAll(",", ", ") }));
	const text = WORDS[`${method} ${names.join("/")}`];
	const run = names[1] === "runs" && names[2] === ":id" ? plain(said[2] ?? "") : undefined;
	return text ? { text, about: about.join(" · "), run } : { text: action.replace(/ \/__blok(?:\/api)?/, " "), about: "", run };
}

export type Permission = "see" | "seeValues" | "seeTables" | "operate" | "edit";
export const PERMISSIONS: { value: Permission; text: string }[] = [
	{ value: "see", text: t("Ver") },
	{ value: "seeValues", text: t("Ver os dados") },
	{ value: "seeTables", text: t("Ver as linhas das tabelas") },
	{ value: "operate", text: t("Operar") },
	{ value: "edit", text: t("Editar") },
];

/** `Tudo`, or what the key opens one by one. */
export const canOf = (can: string[]) =>
	PERMISSIONS.every((one) => can.includes(one.value))
		? t("Tudo")
		: PERMISSIONS.filter((one) => can.includes(one.value))
				.map((one, index) => (index ? one.text.toLowerCase() : one.text))
				.join(", ");
