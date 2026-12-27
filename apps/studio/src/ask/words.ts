import type { ApiError } from "@/api/client";

const WORDS: Record<string, string> = {
	no_ai_key: "Falta a chave da IA",
	ai_key_refused: "A IA não aceitou a chave",
	ai_model_unknown: "Sua conta não tem esse modelo",
	ai_limit: "Sua conta de IA chegou ao limite",
	ai_refused: "A IA não aceitou o pedido",
	ai_unavailable: "A IA não respondeu",
	ai_declined: "A IA não quis responder isso",
	ai_too_long: "Grande demais: peça menos por vez",
	already_asking: "Outra janela está pedindo",
	offline: "O app não respondeu",
};

/** Why nothing came. The model's own words, when it only talked. */
export const why = ({ code, message }: Pick<ApiError, "code" | "message">) => WORDS[code] ?? message;

/** What a person mends in the settings. */
export const isOfTheAccount = (code: string) => ["no_ai_key", "ai_key_refused", "ai_model_unknown"].includes(code);

/** `invalid_ai_account`, by what the app says of it. */
export function wrongAccount(message: string): string {
	if (/model/i.test(message)) return "Escreva o nome do modelo";
	if (/address/i.test(message)) return "O endereço começa com https://";
	if (/The key has/.test(message)) return "A chave não pode ter espaço";
	if (/key/i.test(message)) return "Cole a chave da sua conta";
	return message;
}
