export default async function execute({ order, broken }, ctx) {
	if (broken) throw Object.assign(new Error("The bank keeps the money."), { code: "refund_refused" });
	const step = ctx.stepKey ?? order;
	await ctx.sql("INSERT INTO bank (step, order_id, did) VALUES ($1, $2, 'refunded') ON CONFLICT DO NOTHING", [step, order]);
	return { refunded: order };
}
