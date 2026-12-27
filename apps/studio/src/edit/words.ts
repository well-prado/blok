import type { Definition } from "@/api/types";
import type { Problem } from "./api";
import { type Written, change, get } from "./change";

const quoted = (text: string) => text.matchAll(/"([^"]+)"/g);
const last = (text: string) => [...quoted(text)].at(-1)?.[1];

/** What is wrong, in few words, under the block it is about. The whole message is one press away. */
export function say(problem: Problem): string {
	const field = problem.field?.replace(/^inputs\./, "").replace(/^params\./, "");
	const data = /\$\{([^}]*)\}/.exec(problem.message)?.[1];
	switch (problem.code) {
		case "unreadable-file":
			return problem.message.includes("names no access rule") ? "falta a regra de acesso" : problem.message.replace(/^\S+\.(json|ts|rs): /, "");
		case "unknown-reference":
			return data ? `${data} não existe` : "lê um dado que não existe";
		case "unknown-node":
			return `${/uses "([^"]+)"/.exec(problem.message)?.[1] ?? "esse bloco"} não existe`;
		case "unknown-field":
			return field ? `não tem o campo ${field}` : "campo que não existe";
		case "missing-field":
			return field ? `falta ${field}` : `falta ${last(problem.message) ?? "um campo"}`;
		case "missing-connection":
			return "falta a conexão";
		case "wrong-type":
			return field ? `${field} é de outro tipo` : "o tipo não serve";
		case "no-undo":
			return "sem jeito de desfazer";
		case "wait-forever":
			return "espera sem prazo";
		case "may-be-null":
			return data ? `${data} pode vir vazio` : "o dado pode vir vazio";
		case "may-not-have-run":
			return data ? `${data} pode não ter rodado` : "lê um passo que pode não ter rodado";
		case "duplicate-name":
			return "outro bloco tem esse nome";
		case "missing-status":
			return `o erro ${last(problem.message.split(",")[0] ?? "") ?? ""} não tem resposta`.replace("  ", " ");
		case "no-steps":
			return "nenhum bloco ainda";
		case "no-result":
			return "falta a resposta";
		case "bad-expression":
			return "a regra não se entende";
		case "bad-time":
		case "bad-wait":
			return "o prazo não se entende";
		case "bad-trigger":
			return "o início não está certo";
		case "in-transaction":
			return "não pode ficar numa transação";
		case "money-guard":
			return "cobrança sem proteção contra repetir";
		case "unreachable":
			return "nunca roda";
		case "auth-not-required":
			return "lê quem chama, sem pedir para entrar";
		case "already-taken":
			return "outro workflow já usa";
		case "calls-in-circle":
			return "um chama o outro sem fim";
		case "step-off":
			return "lê um passo desligado";
		default:
			return problem.message.replace(/^(step|wait) "[^"]*"(, input "[^"]*")?: /, "");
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
			text: `Responder ${status}`,
			definition: change(definition, (copy) => {
				const http = (copy.trigger as Record<string, Written>).http as Written;
				http.errors = { ...(http.errors as Written | undefined), [code]: status };
			}),
		};
	}
	if (problem.code === "wait-forever" && problem.at) {
		const { at } = problem;
		return {
			text: "Esperar até 1 dia",
			definition: change(definition, (copy) => {
				const entry = get(copy, at) as Written;
				if (typeof entry.wait === "object") entry.wait = { ...(entry.wait as Written), timeout: "1d" };
			}),
		};
	}
	return null;
}
