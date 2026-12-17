// Bun TypeScript persistent worker node (`pricing/quote@1`)
const PLAN_UNIT_CENTS: Record<string, number> = {
  starter: 1900,
  pro: 4900,
  enterprise: 14900,
};

export default async function execute(input: { plan: string; seats: number }) {
  const unit = PLAN_UNIT_CENTS[input.plan];
  if (!unit) {
    const err = new Error(`Unknown plan "${input.plan}". Valid plans: starter, pro, enterprise.`);
    (err as Error & { code?: string }).code = "invalid_plan";
    throw err;
  }
  const discountPct = input.seats >= 10 ? 20 : input.seats >= 5 ? 10 : 0;
  const gross = unit * input.seats;
  const amountCents = Math.round(gross * (1 - discountPct / 100));
  return {
    amountCents,
    currency: "usd",
    discountPct,
    runtime: typeof Bun !== "undefined" ? `bun-${Bun.version}` : "nodejs",
  };
}
