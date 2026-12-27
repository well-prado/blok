const refuse = (code, message) => Object.assign(new Error(message), { code });

export default async function execute({ order, how }, ctx) {
	if (how === "slow") await new Promise((done) => setTimeout(done, 3000));
	if (how === "refused") throw refuse("refused", "The bank refused the card.");
	if (how === "away") throw refuse("away", "The bank does not answer.");
	const step = ctx.stepKey ?? order;
	await ctx.sql("INSERT INTO bank (step, order_id, did) VALUES ($1, $2, 'charged') ON CONFLICT DO NOTHING", [step, order]);
	return { charge: `charge:${order}` };
}
