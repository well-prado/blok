// Plays, on this machine, what the sample's connections sign in to: Asaas and the sheets' OAuth.
//   node servicos.mjs     (traffic.sh starts it)
import { createServer } from "node:http";

createServer((request, response) => {
	const url = new URL(request.url, "http://localhost:3999");
	const send = (status, body) => response.writeHead(status, { "content-type": "application/json" }).end(JSON.stringify(body));
	if (url.pathname === "/entrar") {
		const back = new URL(url.searchParams.get("redirect_uri"));
		back.searchParams.set("code", "ok");
		back.searchParams.set("state", url.searchParams.get("state"));
		return response.writeHead(302, { location: back.href }).end();
	}
	if (url.pathname === "/token") return send(200, { access_token: "amostra", refresh_token: "amostra", expires_in: 3600 });
	if (request.headers.access_token !== "boa") return send(401, { errors: [{ code: "invalid_access_token", description: "A chave de API é inválida." }] });
	send(404, { errors: [{ code: "not_found", description: "Cobrança não encontrada." }] });
}).listen(3999, "127.0.0.1");
