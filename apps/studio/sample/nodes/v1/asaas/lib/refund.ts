// What asaas/refund-charge@1 and @2 share: the refund itself.
import { asaas, type Ctx, errorText, fail, raise, toCharge } from "./client";

export type RefundInput = { chargeId?: string; id?: string; value?: number; amountCents?: number; description?: string };

// All that is left when no amount is given: the nodes decide whether that may be left unsaid.
export async function refund(input: RefundInput, ctx: Ctx) {
  const api = asaas(ctx);
  const chargeId = input.chargeId ?? input.id;
  if (!chargeId) throw fail("invalid_input", "give chargeId (or id)");
  const path = `/payments/${encodeURIComponent(chargeId)}`;
  const marker = input.description ?? ctx.stepKey ?? undefined;
  const value = input.value ?? (input.amountCents === undefined ? undefined : input.amountCents / 100);

  if ((ctx.stepStarts ?? 1) > 1) {
    const r = await api.call("GET", path);
    if (r.kind !== "ok" || !r.body?.id) raise(r, false);
    const refunds: any[] = Array.isArray(r.body.refunds) ? r.body.refunds : [];
    if (marker && refunds.some((e) => e?.description === marker && e?.status !== "CANCELLED")) return toCharge(r.body);
    throw fail("timeout", "an earlier start of this step may have refunded and Asaas shows no refund it can tell apart; nothing was sent: read the charge with asaas/get-charge");
  }
  const r = await api.call("POST", `${path}/refund`, { value, description: marker }, 60_000);
  if (r.kind === "ok" && r.body?.id) return toCharge(r.body);
  // Seen: the refund of a charge nobody paid is a business refusal, under another code than invalid_action.
  if (r.kind === "refused" && r.status === 400 && /estornar cobranças recebidas ou confirmadas/i.test(errorText(r.body)))
    throw fail("provider_rejected", errorText(r.body));
  // Seen: a card charge confirmed seconds ago refuses its refund and takes the same one about 5 s later.
  if (r.kind === "refused" && r.status === 400 && /tente novamente em alguns instantes/i.test(errorText(r.body)))
    throw Object.assign(fail("rate_limited", `${errorText(r.body)} Nothing was refunded (retry after 5 s)`), { retryAfterMs: 5000 });
  raise(r, true);
}

// What a refund node takes from @2 on: a part, or the whole rest said out loud. A template that reads nothing leaves
// its key out, and that must never turn into a refund of everything.
export function partOrFull(input: { amountCents?: number; full?: boolean }): number | undefined {
  const { amountCents, full } = input;
  if (full === true && amountCents === undefined) return undefined;
  if (full === undefined && Number.isSafeInteger(amountCents) && amountCents! >= 1) return amountCents;
  throw fail("invalid_input", "give amountCents, a positive whole number, or full: true for all that is left: one of them");
}
