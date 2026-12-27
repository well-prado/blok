import { ApiError } from "@/api/client";
import type { IconName, RunLook, Tone } from "@/ds";
import { count } from "@/lib/format";
import { t } from "@/lib/lang";
import type { Asked, Connection, ConnectionState, Service } from "./api";

export const STATES: Record<ConnectionState, { word: string; port: Tone; look: RunLook }> = {
	ok: { word: t("Funcionando"), port: "green", look: "ok" },
	missing: { word: t("Falta preencher"), port: "red", look: "fail" },
	refused: { word: t("Chave recusada"), port: "red", look: "fail" },
	unreadable: { word: t("Não abre"), port: "red", look: "fail" },
	not_connected: { word: t("Falta entrar"), port: "red", look: "fail" },
	reconnect: { word: t("Acesso retirado"), port: "red", look: "fail" },
	expired: { word: t("Acesso venceu"), port: "red", look: "fail" },
	failing: { word: t("Não renovou"), port: "amber", look: "undone" },
	expiring: { word: t("Vence em breve"), port: "amber", look: "undone" },
};

/** An app newer than this page may know one more state. */
export const stateOf = (state: string) => STATES[state as ConnectionState] ?? { word: state, port: "port", look: "off" };

export const workflows = (many: number) => (many === 1 ? "1 workflow" : t("{count} workflows", { count: count(many) }));

/** What a card says below the name: the trouble, whose account it is, or how much it is used. */
export function subOf(connection: Connection): string {
	if (connection.state !== "ok") return stateOf(connection.state).word.toLowerCase();
	return connection.account ?? (connection.usedBy.length ? workflows(connection.usedBy.length) : t("sem uso"));
}

const ICONS: [RegExp, IconName][] = [
	[/asaas|stripe|paypal|pix|pagar|pagseguro|mercado|payment|finance|billing|coin|cakto|fiscal/, "coin"],
	[/gmail|resend|sendgrid|mail|smtp|outlook|postmark|\bses\b|marketing/, "mail"],
	[/slack|telegram|discord|teams|whatsapp|chat|communication|support/, "chat"],
	[/openai|anthropic|gemini|mistral|\bai\b|llm|language/, "pen"],
	[/sheet|planilha|airtable|excel|notion|productivity/, "sheet"],
	[/postgres|mysql|mongo|redis|sql|snowflake|supabase|\bdb\b|data|search/, "db"],
	[/twilio|zenvia|sms|phone|messaging|\biot\b/, "phone"],
	[/fraud|auth|identity|security|jwt|oidc|clerk/, "shield"],
	[/hubspot|crm|salesforce|pipedrive|social/, "user"],
	[/google/, "globe"],
	[/s3|storage|drive|documents|esign|cms/, "file"],
	[/github|gitlab|\bdev\b|cloud/, "code"],
];

/** Of the first word that says something: the connection's own name, its service, then its kind. */
export function iconOf(...words: (string | null | undefined)[]): IconName {
	for (const word of words) {
		const found = word && ICONS.find(([pattern]) => pattern.test(word.toLowerCase()));
		if (found) return found[1];
	}
	return "plug";
}

const CATEGORY: Record<string, string> = {
	ai: t("IA"),
	cloud: t("nuvem"),
	cms: t("conteúdo"),
	commerce: t("loja"),
	communication: t("comunicação"),
	crm: t("clientes"),
	data: t("dados"),
	dev: t("código"),
	documents: t("documentos"),
	esign: t("assinatura"),
	finance: t("finanças"),
	fiscal: t("notas fiscais"),
	flags: t("recursos"),
	geo: t("mapas"),
	identity: t("identidade"),
	iot: t("aparelhos"),
	language: t("idiomas"),
	marketing: "marketing",
	media: t("mídia"),
	messaging: t("mensagens"),
	observability: t("observação"),
	payments: t("pagamentos"),
	productivity: t("produtividade"),
	scraping: t("coleta"),
	search: t("busca"),
	security: t("segurança"),
	shipping: t("entregas"),
	social: t("redes sociais"),
	storage: t("arquivos"),
	support: t("atendimento"),
};

export const categoryOf = (service: Service) => (service.category && CATEGORY[service.category]) ?? service.category ?? t("do app");

const BRANDS: Record<string, string> = { openai: "OpenAI", hubspot: "HubSpot", github: "GitHub", gitlab: "GitLab", paypal: "PayPal", mongodb: "MongoDB", mysql: "MySQL", whatsapp: "WhatsApp" };

/** `google-sheets` as people write it. */
export const serviceName = (name: string) => BRANDS[name] ?? name.replace(/(^|-)(\w)/g, (_, dash, letter) => (dash ? " " : "") + letter.toUpperCase());

const LABELS: Record<string, string> = {
	apiKey: t("Chave"),
	secretKey: t("Chave secreta"),
	publicKey: t("Chave pública"),
	accessKey: t("Chave de acesso"),
	accessKeyId: t("ID da chave de acesso"),
	secretAccessKey: t("Chave de acesso secreta"),
	token: "Token",
	accessToken: t("Token de acesso"),
	botToken: t("Token do robô"),
	authToken: t("Token de acesso"),
	refreshToken: t("Token de renovação"),
	webhookToken: t("Token do webhook"),
	webhookSecret: t("Segredo do webhook"),
	webhookUrl: t("Endereço do webhook"),
	signingSecret: t("Segredo de assinatura"),
	secret: t("Segredo"),
	clientId: t("ID do cliente"),
	clientSecret: t("Segredo do cliente"),
	accountSid: t("ID da conta"),
	accountId: t("ID da conta"),
	user: t("Usuário"),
	username: t("Usuário"),
	password: t("Senha"),
	email: t("E-mail"),
	host: t("Servidor"),
	port: t("Porta"),
	database: t("Banco"),
	region: t("Região"),
	bucket: "Bucket",
	url: t("Endereço"),
	baseUrl: t("Endereço"),
	apiBase: t("Endereço da API"),
	from: t("Remetente"),
	phoneNumber: t("Telefone"),
};

export const labelOf = (field: string) => LABELS[field] ?? field;

/** An example of the value, when the connector gives one: `sk_test_...`, `https://api.asaas.com/v3`. */
export function exampleOf({ about }: Asked): string | undefined {
	if (!about) return undefined;
	return /Default (https?:\/\/[^\s;,)]*[^\s;,).])/i.exec(about)?.[1] ?? /([$\w-]+[_-])(?:\.\.\.|…)/.exec(about)?.[0];
}

/** A name nobody uses yet: `slack`, then `slack-2`. */
export function freeName(wanted: string, taken: string[]): string {
	const used = new Set(taken.map((name) => name.toLowerCase()));
	let name = wanted;
	for (let next = 2; used.has(name.toLowerCase()); next++) name = `${wanted}-${next}`;
	return name;
}

export const NAME = /^[a-z][a-z0-9-]*$/;

const REFUSALS: Record<string, string> = {
	unauthorized: t("O serviço recusou a chave"),
	forbidden: t("A chave não tem permissão"),
	timeout: t("O serviço não respondeu"),
	upstream_unavailable: t("O serviço está fora do ar"),
	rate_limited: t("Chamadas demais. Espere um pouco"),
	wrong_key: t("Abra o Studio pelo terminal para mudar algo"),
	no_test: t("Esta conexão não tem teste"),
	account_refused: t("O serviço recusou a entrada"),
};

/** What went wrong, for a person: in our words when the code is known, else in the app's. */
export const troubleOf = (error: { code: string; message: string }) => REFUSALS[error.code] ?? error.message;

/** The app may need more from the person before it calls the service. */
export function askOf(error: unknown): { ask: string[] } | { cost: string } | null {
	if (!(error instanceof ApiError)) return null;
	const { ask, cost } = error.body;
	if (error.code === "needs_inputs" && Array.isArray(ask)) return { ask: ask.map(String) };
	if (error.code === "needs_confirmation") return { cost: String(cost ?? "") };
	return null;
}
