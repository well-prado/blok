import { defineNode } from "@blokjs/runner";

export default defineNode({ name: "soma", execute: (_ctx: unknown, i: { a: number; b: number }) => i.a + i.b });
