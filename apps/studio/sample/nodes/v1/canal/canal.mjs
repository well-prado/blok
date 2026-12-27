const wait = (ms) => new Promise((done) => setTimeout(done, ms));
const refuse = (code, text) => Object.assign(new Error(text), { code });

export default async function execute({ canal }, ctx) {
	await wait(120);
	if (ctx.connections.slack.botToken === "vencida") throw refuse("unauthorized", "A chave foi trocada no Slack.");
	if (canal === "#vendas-sul") throw refuse("not_found", "O canal não existe.");
	if (canal === "#lotado") throw refuse("rate_limited", "Muitas mensagens de uma vez.");
	return { canal };
}
