const wait = (ms) => new Promise((done) => setTimeout(done, ms));
const refuse = (code, text) => Object.assign(new Error(text), { code });

export default async function execute({ pedido, total }, ctx) {
	ctx.log.info("cobrando", { pedido, total });
	await wait(700);
	if (total === 1700) ctx.log.warn("o banco não respondeu");
	if (total === 1300) throw refuse("recusado", "O banco recusou a cobrança.");
	if (total === 1700 && ctx.attempt < 4) throw refuse("indisponivel", "O banco está fora do ar.");
	return { id: `pay_${8000 + pedido}`, valor: (total / 100).toLocaleString("pt-BR", { style: "currency", currency: "BRL" }) };
}
