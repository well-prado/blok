import { EN } from "./en";
import { read } from "./stored";

export type Lang = "en" | "pt";
export type LangChoice = Lang | "browser";

const KEY = "blok-studio:language";

/** The first language of the browser's list that Studio speaks, or English. */
export const spoken = (languages: readonly string[]): Lang => (languages.map((one) => one.slice(0, 2).toLowerCase()).find((one) => one === "pt" || one === "en") as Lang | undefined) ?? "en";

export const chosenLang = () => read<LangChoice>(KEY, "browser");

/** Every text was read when the page opened, so it opens again. */
export function chooseLang(next: LangChoice) {
	try {
		localStorage.setItem(KEY, JSON.stringify(next));
	} catch {
		// A browser that keeps nothing follows its own language.
	}
	location.reload();
}

const choice = chosenLang();

/** Decided once, when the page opens: another choice opens the page again. */
export const LANG: Lang = choice === "en" || choice === "pt" ? choice : spoken(navigator.languages);

/** How dates and numbers are written. */
export const LOCALE = LANG === "pt" ? "pt-BR" : (navigator.languages.find((one) => /^en\b/i.test(one)) ?? "en-US");

type Values = Record<string, string | number | null | undefined>;
export type Text = keyof typeof EN;

/** The part after `|` tells apart two uses of one word, and nobody sees it. */
const plain = (text: string) => text.replace(/\|[^|]*$/, "");

/** `text` in the language of the page, with `{name}` replaced by its value. The code holds the Portuguese, and `en.ts` the English of each one. */
export function say(lang: Lang, text: Text, values?: Values): string {
	const said = lang === "pt" ? plain(text) : EN[text];
	return values ? said.replace(/\{(\w+)\}/g, (all, name: string) => (name in values ? String(values[name] ?? "") : all)) : said;
}

export const t = (text: Text, values?: Values) => say(LANG, text, values);
