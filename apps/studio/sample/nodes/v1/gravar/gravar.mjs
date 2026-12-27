export default async function execute({ linhas }, ctx) {
	if (!ctx.connections.google.accessToken) throw Object.assign(new Error("Sem acesso à planilha."), { code: "unauthorized" });
	return { linhas: linhas.length };
}
