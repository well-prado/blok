const wait = (ms) => new Promise((done) => setTimeout(done, ms));
const refuse = (code, text) => Object.assign(new Error(text), { code });

export default async function execute({ total }) {
	await wait(120);
	if (total === 500) throw refuse("sem_resposta", "O antifraude não respondeu.");
	return { score: total > 90000 ? 88 : 12 };
}
