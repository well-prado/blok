import { cron, node, step, workflow } from "@blokjs/core";

export default workflow({ name: "agenda", trigger: cron("0 * * * *"), steps: [{ node: "@blokjs/relatorio" }] });
