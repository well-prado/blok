import { http, node, step, workflow } from "@blokjs/core";

// Sem nó de guarda: a checagem rota-sem-guarda precisa acusar.
export default workflow("aberto", { trigger: http.get("/aberto") }, () => {
	step("busca", node("@blokjs/api-call"), {});
});
