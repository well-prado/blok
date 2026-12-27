import type { Definition } from "@/api/types";
import { t } from "@/lib/lang";
import type { Problem } from "./api";
import { type Written, change, get } from "./change";

const quoted = (text: string) => text.matchAll(/"([^"]+)"/g);
const last = (text: string) => [...quoted(text)].at(-1)?.[1];

/** Why a workflow could not be read at all. */
function ofFile(message: string): string {
	if (message.includes("names no access rule")) return t("falta a regra de acesso");
	const [, how, name] = /(missing|unknown) field `([^`]+)`/.exec(message) ?? [];
	if (name) return how === "missing" ? t("falta {name}", { name }) : t("não existe o campo {name}", { name });
	return t("o arquivo não se entende");
}

/** What is wrong with the query a block names, or with what it is given. */
function ofQuery(message: string): string {
	const none = /there is no queries\/(.+)\.sql/.exec(message)?.[1];
	if (none) return t("a consulta {name} não existe", { name: none });
	if (message.includes('"query" must name')) return t("falta escolher a consulta");
	const [, missing, unknown] = /missing \[(.*?)\], unknown \[(.*?)\]/.exec(message) ?? [];
	const first = (list: string | undefined) => list?.split(",")[0]?.replaceAll('"', "").trim();
	if (first(missing)) return t("falta {name}", { name: first(missing) });
	if (first(unknown)) return t("a consulta não usa {name}", { name: first(unknown) });
	return t("a consulta tem um erro");
}

/** What is wrong, in few words, under the block it is about. The whole message is one press away. */
export function say(problem: Problem): string {
	const field = problem.field?.replace(/^inputs\./, "").replace(/^params\./, "");
	const data = /\$\{([^}]*)\}/.exec(problem.message)?.[1];
	switch (problem.code) {
		case "unreadable-file":
			return ofFile(problem.message);
		case "unknown-reference":
			return data ? t("{data} não existe", { data }) : t("lê um dado que não existe");
		case "unknown-node":
			return t("{value} não existe", { value: /uses "([^"]+)"/.exec(problem.message)?.[1] ?? t("esse bloco") });
		case "unknown-field":
			return field ? t("não tem o campo {field}", { field }) : t("campo que não existe");
		case "missing-field":
			return field ? t("falta {field}", { field }) : t("falta {value}", { value: last(problem.message) ?? t("um campo") });
		case "missing-connection":
			return t("falta a conexão");
		case "wrong-type":
			return field ? t("{field} é de outro tipo", { field }) : t("o tipo não serve");
		case "no-undo":
			return t("sem jeito de desfazer");
		case "wait-forever":
			return t("espera sem prazo");
		case "may-be-null":
			return data ? t("{data} pode vir vazio", { data }) : t("o dado pode vir vazio");
		case "may-not-have-run":
			return data ? t("{data} pode não ter rodado", { data }) : t("lê um passo que pode não ter rodado");
		case "duplicate-name":
			return t("outro bloco tem esse nome");
		case "missing-status":
			return t("o erro {value} não tem resposta", { value: last(problem.message.split(",")[0] ?? "") ?? "" }).replace("  ", " ");
		case "no-steps":
			return t("nenhum bloco ainda");
		case "no-result":
			return t("falta a resposta");
		case "bad-expression":
			return t("a regra não se entende");
		case "bad-time":
		case "bad-wait":
			return t("o prazo não se entende");
		case "bad-trigger":
			return t("o início não está certo");
		case "in-transaction":
			return t("não pode ficar numa transação");
		case "money-guard":
			return t("cobrança sem proteção contra repetir");
		case "unreachable":
			return t("nunca roda");
		case "auth-not-required":
			return t("lê quem chama, sem pedir para entrar");
		case "already-taken":
			return t("outro workflow já usa");
		case "calls-in-circle":
			return t("um chama o outro sem fim");
		case "step-off":
			return t("lê um passo desligado");
		case "bad-query":
			return ofQuery(problem.message);
		case "bad-sql":
			return t("consulta com erro");
		case "bad-template":
			return t("o modelo não serve");
		case "unfit-node":
			return t("esse bloco não serve aqui");
		case "not-allowed":
			return field ? t("{field} não aceita esse valor", { field }) : t("valor que não se aceita");
		case "bad-connection":
			return t("a conexão não serve");
		case "bad-name":
			return t("o nome não serve");
		case "bad-catch":
			return t("trata um erro que não acontece");
		case "bad-stream":
			return t("não pode responder aos poucos");
		case "bad-response":
			return t("a resposta não está certa");
		case "bad-auth":
			return t("quem pode chamar não está certo");
		case "request-not-given":
			return data ? t("{data} não vem com esse início", { data }) : t("lê o que esse início não traz");
		case "calls-too-deep":
			return t("um chama o outro vezes demais");
		case "kept-writes":
			return t("grava mesmo se a transação voltar");
		case "blocked-stream":
			return t("um erro segura os próximos");
		case "slow-route":
			return t("quem chama espera demais");
		case "hidden-tag":
			return t("a etiqueta lê um segredo");
		case "unchecked-schema":
			return t("uma regra que não é conferida");
		case "undeclared-effect":
			return t("faz mais do que diz");
		case "unknown-service":
			return t("esse serviço não existe");
		default:
			return problem.severity === "error" ? t("algo aqui não está certo") : t("vale conferir");
	}
}

/** What the errors every node may have say of who is at fault. */
const STATUS: Record<string, number> = { invalid_input: 400, unauthorized: 401, forbidden: 403, not_found: 404, conflict: 409, rate_limited: 429, quota_exceeded: 429, timeout: 504, upstream_unavailable: 503 };

/** Problems with only one good answer: Studio can write it. */
export function fixOf(problem: Problem, definition: Definition): { text: string; definition: Definition } | null {
	if (problem.code === "missing-status") {
		const code = /(?:fail with|error|raises?|can end with) "([^"]+)"/.exec(problem.message)?.[1] ?? [...quoted(problem.message)].map((one) => one[1]).find((one) => one && /^[a-z][a-z0-9_]*$/.test(one) && one !== problem.step && one !== "fail");
		const status = STATUS[code ?? ""] ?? (problem.message.includes('"fail"') ? 409 : 502);
		if (!code || !(get(definition, "/trigger/http") as Written | undefined)) return null;
		return {
			text: t("Responder {status}", { status }),
			definition: change(definition, (copy) => {
				const http = (copy.trigger as Record<string, Written>).http as Written;
				http.errors = { ...(http.errors as Written | undefined), [code]: status };
			}),
		};
	}
	if (problem.code === "wait-forever" && problem.at) {
		const { at } = problem;
		return {
			text: t("Esperar até 1 dia"),
			definition: change(definition, (copy) => {
				const entry = get(copy, at) as Written;
				if (typeof entry.wait === "object") entry.wait = { ...(entry.wait as Written), timeout: "1d" };
			}),
		};
	}
	return null;
}
