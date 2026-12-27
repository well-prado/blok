import { ApiError } from "@/api/client";
import type { IconName, RunLook, Tone } from "@/ds";
import { count } from "@/lib/format";
import type { Asked, Connection, ConnectionState, Service } from "./api";

export const STATES: Record<ConnectionState, { word: string; port: Tone; look: RunLook }> = {
	ok: { word: "Funcionando", port: "green", look: "ok" },
	missing: { word: "Falta preencher", port: "red", look: "fail" },
	refused: { word: "Chave recusada", port: "red", look: "fail" },
	unreadable: { word: "Não abre", port: "red", look: "fail" },
	not_connected: { word: "Falta entrar", port: "red", look: "fail" },
	reconnect: { word: "Acesso retirado", port: "red", look: "fail" },
	expired: { word: "Acesso venceu", port: "red", look: "fail" },
	failing: { word: "Não renovou", port: "amber", look: "undone" },
	expiring: { word: "Vence em breve", port: "amber", look: "undone" },
};

/** An app newer than this page may know one more state. */
export const stateOf = (state: string) => STATES[state as ConnectionState] ?? { word: state, port: "port", look: "off" };

export const workflows = (many: number) => (many === 1 ? "1 workflow" : `${count(many)} workflows`);

/** What a card says below the name: the trouble, whose account it is, or how much it is used. */
export function subOf(connection: Connection): string {
	if (connection.state !== "ok") return stateOf(connection.state).word.toLowerCase();
	return connection.account ?? (connection.usedBy.length ? workflows(connection.usedBy.length) : "sem uso");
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
	ai: "IA",
	cloud: "nuvem",
	cms: "conteúdo",
	commerce: "loja",
	communication: "comunicação",
	crm: "clientes",
	data: "dados",
	dev: "código",
	documents: "documentos",
	esign: "assinatura",
	finance: "finanças",
	fiscal: "notas fiscais",
	flags: "recursos",
	geo: "mapas",
	identity: "identidade",
	iot: "aparelhos",
	language: "idiomas",
	marketing: "marketing",
	media: "mídia",
	messaging: "mensagens",
	observability: "observação",
	payments: "pagamentos",
	productivity: "produtividade",
	scraping: "coleta",
	search: "busca",
	security: "segurança",
	shipping: "entregas",
	social: "redes sociais",
	storage: "arquivos",
	support: "atendimento",
};

export const categoryOf = (service: Service) => (service.category && CATEGORY[service.category]) ?? service.category ?? "do app";

const BRANDS: Record<string, string> = { openai: "OpenAI", hubspot: "HubSpot", github: "GitHub", gitlab: "GitLab", paypal: "PayPal", mongodb: "MongoDB", mysql: "MySQL", whatsapp: "WhatsApp" };

/** `google-sheets` as people write it. */
export const serviceName = (name: string) => BRANDS[name] ?? name.replace(/(^|-)(\w)/g, (_, dash, letter) => (dash ? " " : "") + letter.toUpperCase());

const LABELS: Record<string, string> = {
	apiKey: "Chave",
	secretKey: "Chave secreta",
	publicKey: "Chave pública",
	accessKey: "Chave de acesso",
	accessKeyId: "ID da chave de acesso",
	secretAccessKey: "Chave de acesso secreta",
	token: "Token",
	accessToken: "Token de acesso",
	botToken: "Token do robô",
	authToken: "Token de acesso",
	refreshToken: "Token de renovação",
	webhookToken: "Token do webhook",
	webhookSecret: "Segredo do webhook",
	webhookUrl: "Endereço do webhook",
	signingSecret: "Segredo de assinatura",
	secret: "Segredo",
	clientId: "ID do cliente",
	clientSecret: "Segredo do cliente",
	accountSid: "ID da conta",
	accountId: "ID da conta",
	user: "Usuário",
	username: "Usuário",
	password: "Senha",
	email: "E-mail",
	host: "Servidor",
	port: "Porta",
	database: "Banco",
	region: "Região",
	bucket: "Bucket",
	url: "Endereço",
	baseUrl: "Endereço",
	apiBase: "Endereço da API",
	from: "Remetente",
	phoneNumber: "Telefone",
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
	unauthorized: "O serviço recusou a chave",
	forbidden: "A chave não tem permissão",
	timeout: "O serviço não respondeu",
	upstream_unavailable: "O serviço está fora do ar",
	rate_limited: "Chamadas demais. Espere um pouco",
	wrong_key: "Abra o Studio pelo terminal para mudar algo",
	no_test: "Esta conexão não tem teste",
	account_refused: "O serviço recusou a entrada",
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
