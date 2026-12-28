import type { ApiError } from "@/api/client";
import { t } from "@/lib/lang";

const WORDS: Record<string, string> = {
	no_ai_key: t("Falta a chave da IA"),
	ai_key_refused: t("A IA não aceitou a chave"),
	ai_model_unknown: t("Sua conta não tem esse modelo"),
	ai_limit: t("Sua conta de IA chegou ao limite"),
	ai_refused: t("A IA não aceitou o pedido"),
	ai_unavailable: t("A IA não respondeu"),
	ai_declined: t("A IA não quis responder isso"),
	ai_too_long: t("Grande demais: peça menos por vez"),
	already_asking: t("Outra janela está pedindo"),
	studio_busy: t("Muita gente pedindo agora: tente daqui a pouco"),
	offline: t("O app não respondeu"),
};

/** Why nothing came. The model's own words, when it only talked. */
export const why = ({ code, message }: Pick<ApiError, "code" | "message">) => WORDS[code] ?? message;

/** What a person mends in the settings. */
export const isOfTheAccount = (code: string) => ["no_ai_key", "ai_key_refused", "ai_model_unknown"].includes(code);

/** `invalid_ai_account`, by what the app says of it. */
export function wrongAccount(message: string): string {
	if (/too long/.test(message)) return t("Grande demais para o navegador guardar");
	if (/on the internet/.test(message)) return t("O endereço precisa ser da internet, com https://");
	if (/model/i.test(message)) return t("Escreva o nome do modelo");
	if (/address/i.test(message)) return t("O endereço começa com https://");
	if (/The key has/.test(message)) return t("A chave não pode ter espaço");
	if (/key/i.test(message)) return t("Cole a chave da sua conta");
	return message;
}
