import { http, node, step, workflow } from "@blokjs/core";
import gravar from "@app/gravar";

// Guardado: passa por um nó de guarda antes de gravar.
export default workflow("pedidos.criar", { trigger: http.post("/pedidos") }, () => {
	step("valida", node("@blokjs/auth-verify"), {});
	step("grava", gravar, {});
});
