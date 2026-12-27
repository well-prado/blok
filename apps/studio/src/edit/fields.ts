import type { Definition } from "@/api/types";
import { t } from "@/lib/lang";
import { type Written, change, isRecord } from "./change";

/** What a request brings, as the start's `body` or `query` schema says it. */
export interface Field {
	name: string;
	type: string;
	needed: boolean;
	/** The choices of `Uma opção`. */
	options?: unknown[];
	/** The fields of a `Grupo`. */
	fields?: Field[];
}

const TYPES: { value: string; text: string; schema: Written }[] = [
	{ value: "text", text: t("Texto"), schema: { type: "string" } },
	{ value: "number", text: t("Número"), schema: { type: "number" } },
	{ value: "integer", text: t("Número inteiro"), schema: { type: "integer" } },
	{ value: "boolean", text: t("Sim ou não"), schema: { type: "boolean" } },
	{ value: "date", text: t("Data"), schema: { type: "string", format: "date" } },
	{ value: "email", text: t("E-mail"), schema: { type: "string", format: "email" } },
	{ value: "option", text: t("Uma opção"), schema: { type: "string", enum: [] } },
	{ value: "list", text: t("Lista"), schema: { type: "array" } },
	{ value: "group", text: t("Grupo"), schema: { type: "object", properties: {} } },
];

/** An address has no lists and no groups. */
export const typesFor = (where: Where) => (where === "query" ? TYPES.filter(({ value }) => value !== "list" && value !== "group") : TYPES);

export type Where = "body" | "query";

/** A GET says its fields in the address. */
export const whereOf = (kind: string, trigger: Written): Where => (kind === "http" && ["GET", "DELETE"].includes(String(trigger.method ?? "GET")) && !trigger.body ? "query" : "body");

function typeOf(schema: Written): string {
	if (Array.isArray(schema.enum)) return "option";
	const type = Array.isArray(schema.type) ? schema.type.find((one) => one !== "null") : schema.type;
	if (type === "string") return schema.format === "email" ? "email" : schema.format === "date" || schema.format === "date-time" ? "date" : "text";
	if (type === "array") return "list";
	if (type === "object" || schema.properties) return "group";
	return type === "number" || type === "integer" || type === "boolean" ? type : "";
}

/** The fields of a schema. A schema kept in another file, or one that is no object, has none to change here. */
export function fieldsIn(schema: unknown): Field[] | null {
	if (schema === undefined) return [];
	if (!isRecord(schema) || "$ref" in schema || !["object", undefined].includes(schema.type as string | undefined)) return null;
	const needed = Array.isArray(schema.required) ? schema.required : [];
	return Object.entries(isRecord(schema.properties) ? schema.properties : {}).map(([name, one]) => {
		const own = isRecord(one) ? one : {};
		const type = typeOf(own);
		return { name, type, needed: needed.includes(name), options: type === "option" ? (own.enum as unknown[]) : undefined, fields: type === "group" ? (fieldsIn(own) ?? undefined) : undefined };
	});
}

/** Changes the group at `path` (empty: the whole request), and forgets a schema that says nothing. */
function within(definition: Definition, kind: string, where: Where, path: string[], how: (group: Written, copy: Definition) => void): Definition {
	return change(definition, (copy) => {
		const trigger = copy.trigger[kind] as Written;
		const root = (isRecord(trigger[where]) ? trigger[where] : { type: "object", properties: {} }) as Written;
		trigger[where] = root;
		let group = root;
		for (const name of path) group = ((group.properties as Written)[name] ?? {}) as Written;
		if (!isRecord(group.properties)) group.properties = {};
		how(group, copy);
		if (Array.isArray(group.required) && !group.required.length) delete group.required;
		const said = Object.keys(root).filter((key) => key !== "type" && key !== "properties");
		if (!said.length && !Object.keys(root.properties as Written).length) delete trigger[where];
	});
}

export interface FieldEdit {
	kind: string;
	where: Where;
	/** The groups around it. */
	path: string[];
}

export function addField(definition: Definition, { kind, where, path }: FieldEdit): Definition {
	return within(definition, kind, where, path, (group) => {
		const all = group.properties as Written;
		let name: string = t("campo");
		for (let count = 2; name in all; count++) name = `${t("campo")}${count}`;
		all[name] = { type: "string" };
	});
}

export function removeField(definition: Definition, { kind, where, path }: FieldEdit, name: string): Definition {
	return within(definition, kind, where, path, (group) => {
		delete (group.properties as Written)[name];
		if (Array.isArray(group.required)) group.required = group.required.filter((one) => one !== name);
	});
}

/** Another name, told to the blocks that read it. */
export function renameField(definition: Definition, { kind, where, path }: FieldEdit, old: string, name: string): Definition {
	return within(definition, kind, where, path, (group, copy) => {
		const all = group.properties as Written;
		if (!name || name === old || name in all) return;
		group.properties = Object.fromEntries(Object.entries(all).map(([key, value]) => [key === old ? name : key, value]));
		if (Array.isArray(group.required)) group.required = group.required.map((one) => (one === old ? name : one));
		if (!/^\w+$/.test(name)) return;
		const parts = ["request", where, ...path];
		const read = new RegExp(`(\\$\\{\\s*${parts.map(plain).join("\\.")}\\.)${plain(old)}(?![\\w-])`, "g");
		const told = (value: unknown): unknown => {
			if (typeof value === "string") return value.replace(read, `$1${name}`);
			if (Array.isArray(value)) return value.map(told);
			return isRecord(value) ? Object.fromEntries(Object.entries(value).map(([key, one]) => [key, told(one)])) : value;
		};
		const { trigger, ...rest } = copy as Definition & Written;
		Object.assign(copy, told(rest), { trigger });
	});
}

const plain = (text: string) => text.replace(/[.*+?^$()|[\]\\{}]/g, "\\$&");

export function needField(definition: Definition, { kind, where, path }: FieldEdit, name: string, needed: boolean): Definition {
	return within(definition, kind, where, path, (group) => {
		const others = (Array.isArray(group.required) ? group.required : []).filter((one) => one !== name);
		group.required = needed ? [...others, name] : others;
	});
}

/** Another type. What the old one said of its values goes; its words stay. */
export function typeField(definition: Definition, { kind, where, path }: FieldEdit, name: string, type: string): Definition {
	const to = TYPES.find(({ value }) => value === type)?.schema;
	if (!to) return definition;
	return within(definition, kind, where, path, (group) => {
		const all = group.properties as Written;
		const { title, description } = (isRecord(all[name]) ? all[name] : {}) as Written;
		all[name] = { ...structuredClone(to), ...(title === undefined ? {} : { title }), ...(description === undefined ? {} : { description }) };
	});
}

export function optionsField(definition: Definition, { kind, where, path }: FieldEdit, name: string, text: string): Definition {
	return within(definition, kind, where, path, (group) => {
		const own = (group.properties as Written)[name] as Written;
		const words = text.split(",").map((one) => one.trim()).filter(Boolean);
		const numbers = own.type === "integer" || own.type === "number";
		own.enum = numbers && words.every((one) => Number.isFinite(Number(one))) ? words.map(Number) : words;
		if (numbers && typeof (own.enum as unknown[])[0] === "string") own.type = "string";
	});
}

/** The schema of a value that came: every field it brought is asked for. */
export function schemaOf(value: unknown): Written {
	if (Array.isArray(value)) return value.length ? { type: "array", items: schemaOf(value[0]) } : { type: "array" };
	if (isRecord(value)) {
		const names = Object.keys(value).filter((name) => value[name] !== null);
		return { type: "object", ...(names.length ? { required: names } : {}), properties: Object.fromEntries(Object.entries(value).map(([name, one]) => [name, schemaOf(one)])) };
	}
	if (typeof value === "number") return { type: Number.isInteger(value) ? "integer" : "number" };
	if (typeof value === "boolean") return { type: "boolean" };
	if (typeof value !== "string") return {};
	if (/^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(value)) return { type: "string", format: "email" };
	return /^\d{4}-\d\d-\d\d$/.test(value) ? { type: "string", format: "date" } : { type: "string" };
}

/** Adds what a call brought. The fields already here stay as they are. */
export function bringFields(definition: Definition, { kind, where }: Pick<FieldEdit, "kind" | "where">, value: Written): Definition {
	return within(definition, kind, where, [], (root) => {
		const here = root.properties as Written;
		const { required = [], properties } = schemaOf(value) as { required?: string[]; properties: Written };
		const fresh = Object.keys(properties).filter((name) => !(name in here));
		for (const name of fresh) here[name] = properties[name];
		root.required = [...((root.required as string[]) ?? []), ...required.filter((name) => fresh.includes(name))];
	});
}
