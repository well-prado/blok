import type { NodeRow, Schema } from "@/api/types";
import { title } from "@/lib/format";
import { nodeName } from "./names";

const TYPES: Record<string, string> = {
	string: "texto",
	integer: "número",
	number: "número",
	boolean: "sim ou não",
	object: "objeto",
	null: "vazio",
};

const PLURAL: Record<string, string> = { texto: "textos", número: "números", objeto: "objetos", data: "datas", endereço: "endereços", "e-mail": "e-mails", id: "ids" };

const FORMATS: Record<string, string> = {
	date: "data",
	"date-time": "data e hora",
	time: "hora",
	email: "e-mail",
	uri: "endereço",
	url: "endereço",
	uuid: "id",
};

/** A field's type in a word or two. */
export function typeWord(schema: Schema | undefined): string {
	if (!schema) return "qualquer valor";
	if (schema.enum) return schema.enum.length === 1 ? String(schema.enum[0]) : `${schema.enum.length} opções`;
	if (schema.const !== undefined) return String(schema.const);
	const some = (schema.anyOf ?? schema.oneOf)?.filter((one) => one.type !== "null");
	if (some?.length === 1) return typeWord(some[0]);
	if (some?.length) return [...new Set(some.map(typeWord))].slice(0, 2).join(" ou ");
	if (schema.format && FORMATS[schema.format]) return FORMATS[schema.format] ?? "";
	const types = (Array.isArray(schema.type) ? schema.type : [schema.type ?? (schema.properties || schema.$ref ? "object" : "")]).filter((one) => one !== "null");
	if (types.length === 1 && types[0] === "array") {
		const inside = schema.items && typeWord(schema.items);
		return inside && PLURAL[inside] ? `lista de ${PLURAL[inside]}` : "lista";
	}
	const words = types.map((one) => TYPES[one] ?? (one === "array" ? "lista" : "")).filter(Boolean);
	return [...new Set(words)].slice(0, 2).join(" ou ") || "qualquer valor";
}

export interface Port {
	name: string;
	type: string;
	required: boolean;
	about?: string;
}

/** The fields of what goes in or comes out, the ones that must be there first. */
export function ports(schema: Schema | undefined): Port[] {
	const required = new Set(schema?.required);
	const all = Object.entries(schema?.properties ?? {}).map(([name, of]) => ({ name, type: typeWord(of), required: required.has(name), about: of.description }));
	return [...all.filter((one) => one.required), ...all.filter((one) => !one.required)];
}

const EFFECTS: Record<string, string> = {
	db: "grava no banco",
	"db.read": "lê o banco",
	"db.touch": "marca no banco",
	kv: "guarda um valor",
	"kv.read": "lê um valor",
	email: "manda e-mail",
	sms: "manda SMS",
	payment: "mexe com dinheiro",
	money: "mexe com dinheiro",
	network: "chama a internet",
	"network.read": "lê da internet",
	"http.read": "lê da internet",
	http: "chama a internet",
	queue: "põe na fila",
	files: "grava arquivos",
};

export const effectWord = (effect: string) => EFFECTS[effect] ?? effect;

const CONNECTOR: Record<string, string> = { ai: "IA", api: "API", apns: "APNs", aws: "AWS", iam: "IAM", kms: "KMS", imap: "IMAP", mysql: "MySQL", sftp: "SFTP", smtp: "SMTP", mongodb: "MongoDB", github: "GitHub", gitlab: "GitLab", openai: "OpenAI", hubspot: "HubSpot", whatsapp: "WhatsApp", mqtt: "MQTT", sql: "SQL", rss: "RSS", ssh: "SSH", pdf: "PDF", crm: "CRM", clickhouse: "ClickHouse", postgresql: "PostgreSQL", linkedin: "LinkedIn", youtube: "YouTube", paypal: "PayPal", sendgrid: "SendGrid", clickup: "ClickUp" };

/** `google-sheets` as `Google Sheets`, `@blok/auth` as `Auth`. */
export const connectorName = (name: string) =>
	// A node brought by itself is known by its own id.
	(name.startsWith("@") ? name.replace(/^@[^/]+\//, "") : (name.split("/")[0] ?? name))
		.split(/[-_]/)
		.map((word) => CONNECTOR[word] ?? title(word))
		.join(" ");

/** Letters without their accents, small. */
export const flat = (text: string) => text.normalize("NFD").replace(/\p{M}/gu, "").toLowerCase();

/** The nodes in which every word is found, the ones with it in their name first. */
export function find(nodes: NodeRow[], words: string): NodeRow[] {
	const wanted = flat(words).split(/\s+/).filter(Boolean);
	if (!wanted.length) return nodes;
	return nodes
		.flatMap((node) => {
			const name = flat(`${node.id} ${node.title} ${nodeName(node)} ${connectorName(node.source.name ?? "")}`);
			const rest = flat(`${node.description} ${node.category ?? ""}`);
			let score = 0;
			for (const word of wanted) {
				if (name.includes(word)) score += 2;
				else if (rest.includes(word)) score += 1;
				else return [];
			}
			return [{ node, score }];
		})
		.sort((a, b) => b.score - a.score)
		.map((one) => one.node);
}

export interface Connector {
	name: string;
	title: string;
	/** One of BLOK's own blocks, with its tables and routes. */
	own: boolean;
	nodes: NodeRow[];
}

/** The catalog as people look for it: by service, BLOK's own blocks first, then by name. */
export function connectors(nodes: NodeRow[]): Connector[] {
	const all = new Map<string, Connector>();
	for (const node of nodes) {
		const name = node.source.name ?? node.family;
		const one = all.get(name) ?? { name, title: connectorName(name), own: node.source.kind === "block", nodes: [] };
		one.nodes.push(node);
		all.set(name, one);
	}
	return [...all.values()].sort((a, b) => Number(b.own) - Number(a.own) || a.title.localeCompare(b.title));
}
