const wait = (ms) => new Promise((done) => setTimeout(done, ms));
const refuse = (code, text) => Object.assign(new Error(text), { code });

export default async function execute({ id, total }) {
	await wait(300);
	if (total === 1900) throw refuse("nao_devolveu", "O banco não devolveu.");
	return { id };
}
