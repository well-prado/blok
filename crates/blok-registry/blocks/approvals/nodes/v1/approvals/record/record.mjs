// Official @blok/approvals, the trail (adapter: {{ADAPTER}}).
import { event } from "../lib/lib.mjs";

export default async function execute(input, ctx) {
  const { id, kind, who, via, detail } = input;
  await ctx.sql([event(ctx, id, kind, { who, via, detail, ...(ctx.stepKey ? { id: ctx.stepKey } : {}) })]);
  return { recorded: true };
}
