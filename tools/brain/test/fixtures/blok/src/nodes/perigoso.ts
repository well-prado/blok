import { defineNode } from "@blokjs/runner";

// Roda texto como código: o sinal "eval" precisa aparecer.
export default defineNode({ name: "perigoso", execute: (_ctx: unknown, i: { codigo: string }) => eval(i.codigo) });
