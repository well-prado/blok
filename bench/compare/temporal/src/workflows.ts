import { proxyActivities } from "@temporalio/workflow";
import type * as activities from "./activities.js";

const { reserve, charge, settle } = proxyActivities<typeof activities>({ startToCloseTimeout: "30s", retry: { maximumAttempts: 5 } });

export async function checkout(order: activities.Order): Promise<void> {
  await reserve(order);
  let chargeId: string;
  try {
    chargeId = await charge(order);
  } catch (error) {
    await settle(order.id, "released", null);
    throw error;
  }
  await settle(order.id, "paid", chargeId);
}
