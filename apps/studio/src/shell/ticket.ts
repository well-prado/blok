import { v1 } from "@/api/client";

/** What the page and the panel around it say to each other (docs/guides/studio.md). */
const TICKET = "blok-studio:ticket";
/** The panel may have to wake up first. */
const PATIENCE = 30_000;

/** Nobody around to ask. */
export class NoPanel extends Error {}

/** A ticket of the panel this page is in a frame of. It works once, for a minute, and is in no address. */
export function askTicket(panel: string, here: Window = window): Promise<string> {
	return new Promise((give, fail) => {
		const around = here.parent;
		if (around === here) return fail(new NoPanel());
		const done = () => {
			clearTimeout(clock);
			here.removeEventListener("message", hear);
		};
		const hear = ({ source, origin, data }: MessageEvent) => {
			if (source !== around || origin !== panel || data?.type !== TICKET || typeof data.ticket !== "string") return;
			done();
			give(data.ticket);
		};
		const clock = setTimeout(() => {
			done();
			fail(new NoPanel());
		}, PATIENCE);
		here.addEventListener("message", hear);
		// Only the panel reads it: another page that framed this one is not told that it asked.
		around.postMessage({ type: TICKET }, panel);
	});
}

export async function enter(panel: string): Promise<void> {
	await v1("/session", { method: "POST", body: { ticket: await askTicket(panel) } });
}
