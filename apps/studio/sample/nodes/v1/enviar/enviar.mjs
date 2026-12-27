const wait = (ms) => new Promise((done) => setTimeout(done, ms));
const refuse = (code, text) => Object.assign(new Error(text), { code });

export default async function execute({ para, texto }) {
	await wait(150);
	if (para.startsWith("davi")) throw refuse("sem_caixa", "A caixa de entrada não existe.");
	return { para, texto };
}
