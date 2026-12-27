export default async function execute({ produto }) {
	if (produto === "boné") throw Object.assign(new Error("O antifraude não respondeu."), { code: "sem_resposta" });
	return { robo: false };
}
