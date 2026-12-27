// asaas/get-charge@1: reads a charge by id (chargeId, or id as payment/get@1 names it), or the oldest charge carrying
// exactly an externalReference (every page read: Asaas's filter is not trusted); implements payment/get@1. Only reads.
import { asaas, type Ctx, fail, raise, toCharge } from "../lib/client";

export default async function execute(input: { chargeId?: string; id?: string; externalReference?: string }, ctx: Ctx) {
  const api = asaas(ctx);
  const chargeId = input.chargeId ?? input.id;
  if (chargeId) {
    const r = await api.call("GET", `/payments/${encodeURIComponent(chargeId)}`);
    if (r.kind === "ok" && r.body?.id) return toCharge(r.body);
    raise(r, false);
  }
  if (!input.externalReference) throw fail("invalid_input", "give chargeId (or id) or externalReference");
  const found = await api.byReference("/payments", input.externalReference);
  if (!found) throw fail("not_found", "no Asaas charge carries this externalReference");
  return toCharge(found);
}
