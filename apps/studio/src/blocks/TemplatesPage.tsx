import { useQuery } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import { useDeferredValue, useState } from "react";
import { useCan } from "@/api/hooks";
import { type Shelf, planQueries } from "@/api/plans";
import { iconOf } from "@/canvas/graph";
import { Empty, Mark, Mono, Search, Skeleton, Tile } from "@/ds";
import { PlanDialog } from "@/plans/PlanDialog";
import { Header, Page, Trouble } from "@/shell/Page";
import { NoCatalog, ShelfTabs } from "./BlocksPage";
import { connectorName, flat } from "./words";

/** The recipes of BLOK's catalog, in Portuguese. One that is not here goes by its own name. */
const TITLES: Record<string, string> = {
	"ad-conversions": "Avisar vendas aos anúncios",
	"ai-agent": "Agente com memória",
	"ai-steps": "Passos prontos de IA",
	"ai-video": "Vídeo com IA nas redes",
	"approvals-slack": "Aprovar pelo Slack",
	"approvals-telegram": "Aprovar pelo Telegram",
	"approvals-whatsapp": "Aprovar pelo WhatsApp",
	"article-writer": "Artigos para o blog",
	booking: "Agendar horário",
	"chat-widget": "Chat no site",
	"contact-form": "Formulário de contato",
	"crud-api": "API de uma tabela",
	"csv-report": "Exportar em CSV",
	"error-to-ticket": "Erro vira tarefa",
	"file-upload": "Enviar arquivos",
	"gmail-triage": "Separar o Gmail",
	"instagram-comment-to-dm": "Comentário vira mensagem",
	"invoice-on-paid": "Nota fiscal ao pagar",
	"login-with-code": "Entrar com código",
	"login-with-google": "Entrar com Google",
	"news-digest": "Notícias do dia",
	"outbound-webhooks": "Webhooks para clientes",
	"pix-checkout": "Cobrar com Pix",
	"privacy-center": "Central de privacidade",
	rag: "Perguntar aos documentos",
	"receipt-reader": "Ler recibos",
	"recurring-billing": "Cobrança que repete",
	schedules: "Agendas dos usuários",
	"service-webhooks": "Registrar webhooks",
	"signed-onboarding": "Contrato assinado",
	"signup-with-team": "Cadastro com time",
	"telegram-assistant": "Assistente no Telegram",
	"typeform-to-slack": "Typeform no Slack",
	"webhook-to-slack": "Webhook no Slack",
	"whatsapp-assistant": "Assistente no WhatsApp",
};

type Recipe = Shelf["recipes"][number];

const titleOf = (recipe: Recipe) => TITLES[recipe.name] ?? recipe.title ?? connectorName(recipe.name);
const usesOf = (recipe: Recipe) => [...recipe.connectors, ...recipe.blocks];

/** The recipes in which every word is found. */
export function findRecipes(recipes: Recipe[], words: string): Recipe[] {
	const wanted = flat(words).split(/\s+/).filter(Boolean);
	return recipes.filter((recipe) => {
		const text = flat([recipe.name, titleOf(recipe), recipe.description, ...(recipe.keywords ?? []), ...usesOf(recipe).map(connectorName)].join(" "));
		return wanted.every((word) => text.includes(word));
	});
}

export function TemplatesPage({ words }: { words: string }) {
	const go = useNavigate();
	const can = useCan();
	const shelf = useQuery(planQueries.shelf());
	const [picked, setPicked] = useState<Recipe>();
	const found = findRecipes(shelf.data?.recipes ?? [], useDeferredValue(words));
	return (
		<Page label="Modelos">
			<Header title="Blocos" />
			<div className="page-body scr">
				<div className="bar">
					<ShelfTabs at="templates" q={words} />
					<span style={{ flex: 1 }} />
					<Search value={words} onChange={(q) => go({ to: "/blocks/templates", search: { q: q || undefined }, replace: true })} placeholder="Buscar modelo" />
				</div>
				{shelf.isError && !shelf.data ? (
					shelf.error.message && (shelf.error as { code?: string }).code === "read_only" ? <NoCatalog off retry={shelf.refetch} /> : <Trouble error={shelf.error} retry={shelf.refetch} />
				) : shelf.isPending || shelf.data.catalog === "loading" ? (
					<div className="models" aria-busy="true">
						{[130, 100, 150, 120, 90, 140, 110, 125].map((width) => (
							<div key={width} className="gp model">
								<Skeleton width={72} height={32} radius={9} />
								<Skeleton width={width} height={14} />
							</div>
						))}
					</div>
				) : shelf.data.catalog !== "ready" && !shelf.data.recipes.length ? (
					<NoCatalog off={shelf.data.catalog === "off"} retry={shelf.refetch} />
				) : found.length ? (
					<div className="models">
						{found.map((recipe) => (
							<button key={recipe.name} type="button" className="gp model hit" title={recipe.description} disabled={!can.build || !!recipe.has} onClick={() => setPicked(recipe)}>
								<span className="model-uses">
									{(usesOf(recipe).length ? usesOf(recipe) : ["db/"]).slice(0, 4).map((use) => (
										<Tile key={use} icon={iconOf(`${use.replace("@blok/", "")}/`)} />
									))}
								</span>
								<span className="model-name">
									{titleOf(recipe)}
									<Mono color="t3">{recipe.has ? "no app" : usesOf(recipe).map(connectorName).join(", ") || "só o banco"}</Mono>
								</span>
								{recipe.has && <Mark color="green" />}
							</button>
						))}
					</div>
				) : (
					<div className="page-mid">
						<Empty title={`Nada com “${words}”`} />
					</div>
				)}
			</div>
			{picked && (
				<PlanDialog
					title={titleOf(picked)}
					ask={{ do: "addRecipe", name: picked.name }}
					onClose={() => setPicked(undefined)}
					onDone={({ files }) => {
						const first = files.find((file) => file.change === "added" && /^workflows\/v\d+\/(.+)\/[^/]+\.json$/.test(file.file) && !file.file.endsWith(".test.json"));
						const at = first && /^workflows\/v(\d+)\/(.+)\/[^/]+\.json$/.exec(first.file);
						// The app loads the new workflow a moment later.
						if (at) setTimeout(() => go({ to: "/w/$", params: { _splat: `workflows/${at[2]}@${at[1]}` } }), 1_200);
					}}
				/>
			)}
		</Page>
	);
}
